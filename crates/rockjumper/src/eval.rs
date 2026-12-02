// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Parsing, compiling and running, in one call.

use rockjumper_syntax::ast::{Ast, Node};
use rockjumper_syntax::{Ctx, SourceKind};

use crate::compile::compile_script;
use crate::engine::{Engine, JsResult};
use crate::source::Held;
use crate::value::Value;

/// An `eval`'s text, compiled once and run again.
///
/// A direct `eval` is keyed by text, grammar, realm and place, an indirect one by its text alone.
/// One with a private name in reach is not cached.
pub(crate) struct EvalCached {
    /// The string the text was.
    pub(crate) source: crate::heap::string::StringId,
    /// The grammar it was read under.
    pub(crate) allowed: Ctx,
    /// The realm it was compiled in.
    pub(crate) realm: u32,
    /// The origin it inherited, whose host word its `import()` asks with, so code of another
    /// word never gets it ([`Engine::set_realm_origin`]).
    ///
    /// [`Engine::set_realm_origin`]: crate::Engine::set_realm_origin
    pub(crate) origin: crate::source::Origin,
    /// Where it was evalled from ([`EvalSite`]).
    pub(crate) site: EvalSite,
    /// What it compiled to.
    pub(crate) code: crate::function::CodeId,
    /// What each evaluation is handed a copy of, where `code` itself cannot be shared.
    ///
    /// So each evaluation's bodies keep feedback, compiled code and template objects of their own.
    pub(crate) template: Option<crate::compilation_cache::Template>,
    /// Whether each evaluation is handed a copy ([`EvalCached::template`], made at the first).
    pub(crate) copies: bool,
    /// Its text's length in bytes.
    pub(crate) bytes: usize,
    /// How many more minor collections trace its template, whose strings may still be young, one.
    pub(crate) fresh: u8,
    /// Whether it was handed out since the last major collection, which drops those not.
    pub(crate) used: bool,
}

/// The place a direct `eval` is written, `None` for indirect.
///
/// The body is held while an entry names it, lest its number name another body.
pub(crate) type EvalSite = Option<(crate::function::CodeId, u32)>;

/// How many programs the eval cache holds, the youngest kept, and their texts' bytes.
///
/// An unasked program goes at the next major collection anyway.
const EVAL_CACHE_ENTRIES: usize = 32;
const EVAL_CACHE_BYTES: usize = 64 << 20;

/// The largest text the eval cache files at its first compile.
///
/// Larger ones are filed at their second, `Engine::eval_seen` remembering the last thirty-two.
const EVAL_CACHE_AT_ONCE: usize = 4 << 20;

/// Where a program stopped, which only the engine can tell.
///
/// A compile failure and a thrown `SyntaxError` look alike, but a test expecting a failure in one
/// phase needs the difference.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// Parsing, or an early error the compiler found while walking the tree. Nothing ran.
    Parse,
    /// Linking a module graph, a name no module in it exports. Nothing ran.
    Resolution,
    /// Evaluation. Everything before it already happened.
    Run,
}

/// What a console's evaluation in REPL mode came to ([`Engine::eval_repl`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Repl {
    /// The script ran to its end, this being its last expression statement's value.
    Done(Value),
    /// The script waits at a top-level `await`, a promise of its last value.
    Waiting(Value),
}

/// What a script's magic comments said, as V8 reads them ([`Engine::check_script`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScriptComments {
    /// The value of the last valid `//# sourceURL=` comment.
    pub source_url: Option<String>,
    /// The value of the last valid `//# sourceMappingURL=` comment.
    pub source_mapping_url: Option<String>,
}

/// Why an evaluation gave no answer, rendered as a shell prints it.
///
/// What the script threw uncaught ([`Engine::eval_to_string`]), that its steps ran out
/// ([`crate::host::OUT_OF_STEPS`]), or that its result was not what was asked
/// ([`Engine::eval_as`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uncaught {
    rendered: String,
}

/// A Rust value a JavaScript value is taken as ([`Engine::eval_as`]).
///
/// Strict, as `serde_json::from_value` is, a number is taken as `f64` and a string is not, so a
/// result is checked rather than converted. For `f64`, the whole numbers `i32`, `u32` and `i64`
/// (a safe integer), `bool`, `String`, `()` (anything), [`Value`] itself, `Option<T>` (`undefined`
/// and `null` as `None`) and `Vec<T>` (an array's elements).
pub trait FromValue: Sized {
    /// `value` as this type.
    ///
    /// # Errors
    /// [`Uncaught`] saying what was expected and what came, or what reading an array's element
    /// threw.
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught>;
}

/// The error for a value that is not what was asked, `expected a number, got '12'`.
fn expected(engine: &mut Engine, what: &str, value: Value) -> Uncaught {
    let got = engine.render(value);
    Uncaught {
        rendered: format!("expected {what}, got {got}"),
    }
}

impl FromValue for Value {
    fn from_value(_: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        Ok(value)
    }
}

impl FromValue for () {
    fn from_value(_: &mut Engine, _: Value) -> Result<Self, Uncaught> {
        Ok(())
    }
}

impl FromValue for f64 {
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        value
            .to_number()
            .ok_or_else(|| expected(engine, "a number", value))
    }
}

impl FromValue for bool {
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        if value.is_bool() {
            return Ok(value.as_bool());
        }
        Err(expected(engine, "a boolean", value))
    }
}

impl FromValue for String {
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        if value.is_string() {
            let id = crate::heap::string::StringId::from_raw(value.as_handle());
            return Ok(engine.strings.to_rust_string(id));
        }
        Err(expected(engine, "a string", value))
    }
}

/// A whole number in `low..=high`, for the integer types.
fn whole(
    engine: &mut Engine,
    value: Value,
    what: &str,
    low: f64,
    high: f64,
) -> Result<f64, Uncaught> {
    match value.to_number() {
        Some(number) if number.fract() == 0.0 && (low..=high).contains(&number) => Ok(number),
        _ => Err(expected(engine, what, value)),
    }
}

impl FromValue for i32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "checked to be a whole number in range"
    )]
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        let range = (f64::from(i32::MIN), f64::from(i32::MAX));
        whole(engine, value, "a 32-bit integer", range.0, range.1).map(|number| number as i32)
    }
}

impl FromValue for u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in range"
    )]
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        let high = f64::from(u32::MAX);
        whole(engine, value, "an unsigned 32-bit integer", 0.0, high).map(|number| number as u32)
    }
}

impl FromValue for i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "checked to be a safe integer"
    )]
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        // `Number.MAX_SAFE_INTEGER`, past which a number no longer holds every whole one.
        const SAFE: f64 = 9_007_199_254_740_991.0;
        whole(engine, value, "a safe integer", -SAFE, SAFE).map(|number| number as i64)
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        if value.is_nullish() {
            return Ok(None);
        }
        T::from_value(engine, value).map(Some)
    }
}

impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(engine: &mut Engine, value: Value) -> Result<Self, Uncaught> {
        if !value.is_object() || !engine.is_array_object(value) {
            return Err(expected(engine, "an array", value));
        }
        let object = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let guard = engine.root(value);
        let taken = (|| {
            let length = engine
                .length_of(object)
                .map_err(|error| engine.uncaught(error))?;
            // An array as long as `length` says, holes and all, held in Rust where no collection
            // sees it, is refused where it could not fit the budget, `new Array(2 ** 32 - 1)` as
            // 32 GB of `Value`s.
            let room = engine.memory_budget() / size_of::<T>().max(1);
            if usize::try_from(length).map_or(true, |length| length > room) {
                return Err(Uncaught {
                    rendered: format!(
                        "an array of {length} elements is longer than the memory budget"
                    ),
                });
            }
            let mut items = Vec::with_capacity(usize::try_from(length.min(1 << 20)).unwrap_or(0));
            for index in 0..length {
                // Each element a step, a long array heard by the budget and the host.
                engine
                    .count_step()
                    .map_err(|error| engine.uncaught(error))?;
                let key = engine.index_key(index);
                let item = engine
                    .get(object, key)
                    .map_err(|error| engine.uncaught(error))?;
                items.push(T::from_value(engine, item)?);
            }
            Ok(items)
        })();
        engine.unroot(guard);
        taken
    }
}

impl Uncaught {
    /// The value thrown, rendered.
    #[must_use]
    pub fn rendered(&self) -> &str {
        &self.rendered
    }
}

impl std::fmt::Display for Uncaught {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.rendered)
    }
}

impl std::error::Error for Uncaught {}

impl PartialEq<&str> for Uncaught {
    fn eq(&self, other: &&str) -> bool {
        self.rendered == *other
    }
}

/// Running scripts.
impl Engine {
    /// Compiles a body left for its first call into the stub's place.
    ///
    /// The body keeps the stub's id, and takes what the stub was told since it was made.
    ///
    /// # Errors
    /// A `SyntaxError` for what the compiler refuses and a parse does not, which would have been
    /// the program's error, had every body been compiled as it was loaded.
    pub(crate) fn compile_lazy(&mut self, code: crate::function::CodeId) -> JsResult<()> {
        let _counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let stub = std::rc::Rc::clone(self.codes.get(code));
        let Some(lazy) = stub.lazy.as_ref().map(std::rc::Rc::clone) else {
            return Ok(());
        };
        // The functions a flushed body made, for the same sites to make again, unless a debugger
        // came or went since, which lays the scopes they were compiled for out differently.
        let same_layout = stub
            .relazy()
            .is_none_or(|relazy| relazy.debugging == self.debugging());
        let children: &[crate::function::CodeId] = stub
            .relazy()
            .filter(|_| same_layout)
            .map_or(&[], |relazy| &relazy.children);
        // What another realm compiled from the same text (`crate::compilation_cache`), unless
        // flushed, debugged or counted.
        let cacheable = self.config.compilation_cache
            && children.is_empty()
            && !self.debugging()
            && self.coverage.is_none();
        let copied = if cacheable {
            crate::compilation_cache::take(self, &lazy)
        } else {
            None
        };
        let from_cache = copied.is_some();
        let compiled = if let Some(copied) = copied {
            Ok(copied)
        } else {
            crate::compile::compile_deferred(self, &lazy, children, stub.inferred)
        };
        let compiled = match compiled {
            Ok(compiled) => compiled,
            Err(error) => return Err(self.compile_failure(&error)),
        };
        if let Some(checks) = lazy.program.checks.as_deref()
            && !from_cache
        {
            self.check_cached(code, &compiled, &lazy, stub.flags, checks)?;
        }
        let mut compiled = compiled;
        compiled.inferred = stub.inferred;
        compiled.shared_state.set(stub.shared_state.get());
        compiled.closures.set(stub.closures.get());
        compiled.source_text.set(stub.source_text.get());
        // What it was compiled from, so that it can be a stub again (`crate::flush`).
        let flushed = stub.relazy();
        // Not while a debugger is attached, a body flushed as it attached is compiled again with
        // its statements marked, which is another body on purpose.
        if let Some(was) = flushed
            .and_then(|flushed| flushed.flushed_as.as_deref())
            .filter(|_| same_layout && !self.debugging() && self.coverage.is_none())
        {
            let again = crate::flush::fingerprint(self, &compiled);
            assert!(
                again == *was,
                "a body flushed and compiled again came out another body, in its {}",
                crate::flush::differences(was, &again).join(", ")
            );
        }
        if flushed.is_some() {
            self.bytecode_recompiled += 1;
        }
        let relazy = crate::bytecode::Origin::Deferred(crate::bytecode::Relazy {
            from: std::rc::Rc::clone(&lazy),
            stub_flags: stub.flags,
            children: Box::default(),
            flushed_as: None,
            debugging: self.debugging(),
        });
        // In the box the compile made for where its text lies, which the stub's record says too.
        match &mut compiled.origin {
            Some(origin) => **origin = relazy,
            None => compiled.origin = Some(Box::new(relazy)),
        }
        if self.coverage.is_some() {
            self.note_covered_body(compiled.source, compiled.span);
        }
        self.note_stores_by_name(&compiled);
        *self.codes.get_mut(code) = std::rc::Rc::new(compiled);
        self.jit.codes_swapped = true;
        // Kept as the compiler made it, before anything runs it, for the next realm.
        if cacheable && !from_cache {
            crate::compilation_cache::keep(self, &lazy, code);
        }
        // What the same function lost in other realms, for whatever compile reads this body, its
        // own, or a caller's that writes it out in place.
        if self.jit.enabled {
            crate::jit::feedback::seed(self, code);
        }
        let module = stub.module.get();
        if module != u32::MAX {
            self.stamp_module(code, module);
        }
        Ok(())
    }

    /// Checks a body compiled from a code cache before it runs (`crate::host::cache`).
    ///
    /// The stub's header must be the body's, and the body and all it reaches are checked against
    /// its program's chain.
    ///
    /// # Errors
    /// A `TypeError` where a check fails, the cache was not what this engine wrote, and the body is
    /// not run.
    fn check_cached(
        &mut self,
        id: crate::function::CodeId,
        compiled: &crate::bytecode::Code,
        lazy: &crate::compile::Lazy,
        stub_flags: crate::bytecode::CodeFlags,
        checks: &crate::compile::cached::CacheChecks,
    ) -> JsResult<()> {
        use crate::bytecode::verify;
        let refused = |why: &str| {
            format!(
                "the code cache this function was read from holds what this engine does not compile: {why}"
            )
        };
        if !verify::as_its_stub_said(stub_flags, compiled.flags) {
            return self.throw_type(&refused("its stub's header is not its body's"));
        }
        let Some(chain) = checks.chain(lazy.again.span) else {
            return self.throw_type(&refused(
                "a function the check of its program never reached",
            ));
        };
        let nested = |code: &crate::bytecode::Code| {
            code.constants
                .iter()
                .filter_map(|constant| {
                    if let crate::bytecode::Constant::Function(inner) = constant {
                        Some(*inner)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut ids = vec![id];
        let mut held: Vec<std::rc::Rc<crate::bytecode::Code>> = Vec::new();
        let mut seen: rustc_hash::FxHashSet<u32> = std::iter::once(id.raw()).collect();
        let mut queue = nested(compiled);
        while let Some(inner) = queue.pop() {
            if !seen.insert(inner.raw()) {
                continue;
            }
            let body = std::rc::Rc::clone(self.codes.get(inner));
            if body.lazy.is_none() {
                queue.extend(nested(&body));
            }
            ids.push(inner);
            held.push(body);
        }
        let bodies: Vec<&crate::bytecode::Code> = std::iter::once(compiled)
            .chain(held.iter().map(|body| &**body))
            .collect();
        let program = verify::Program {
            bodies: &bodies,
            ids: &ids,
            source_bytes: checks.source_bytes,
        };
        match verify::verify_deferred(&program, &chain) {
            Ok(chains) => {
                for (body, chain) in bodies.iter().zip(chains).skip(1) {
                    let lazy = body
                        .lazy
                        .as_deref()
                        .or_else(|| body.relazy().map(|relazy| &*relazy.from));
                    if let Some(lazy) = lazy {
                        checks.file(lazy.again.span, chain);
                    }
                }
                Ok(())
            }
            Err(refusal) => self.throw_type(&refused(&refusal.to_string())),
        }
    }

    /// Whether a program is read lazily, uncalled bodies read at their first call.
    ///
    /// Not under a debugger, which reads every body's bindings, nor under
    /// `ROCKJUMPER_LAZY=0`.
    pub(crate) fn reads_lazily(&self) -> bool {
        self.lazy_compile && !self.debugging()
    }

    /// Parses a JSON document as `JSON.parse` does, with no frame for the error.
    ///
    /// # Errors
    /// A `SyntaxError` naming where the text stopped making sense.
    pub fn parse_json(&mut self, source: &str) -> JsResult {
        crate::builtins::json::parse_text(self, source)
    }

    /// Runs a script and returns whatever its last expression statement produced.
    ///
    /// # Errors
    /// A `SyntaxError` for a program that does not parse, and otherwise whatever it throws.
    pub fn eval(&mut self, source: &str) -> JsResult {
        self.eval_bytes(source.as_bytes())
    }

    /// Runs a script as a console in REPL mode (`Runtime.evaluate` with `replMode`).
    ///
    /// As [`Engine::eval`], but a top-level lexical binding an earlier REPL evaluation declared may
    /// be declared again.
    ///
    /// # Errors
    /// A `SyntaxError` for a script that does not parse, and otherwise whatever it throws.
    pub fn eval_repl(&mut self, source: &str) -> JsResult<Repl> {
        if self.poll_interrupt() {
            return Err(Value::UNDEFINED);
        }
        let code = self.compile_script_with(source.as_bytes(), Held::Nothing, true)?;
        // Anything left in the script's own instructions is a top-level one, an `await` in a
        // function belongs to that function's code, as a module's is told (`Module::has_tla`).
        if !self
            .codes
            .get(code)
            .instrs
            .contains(&crate::bytecode::Instr::Await)
        {
            return self.run_script(code).map(Repl::Done);
        }
        self.run_repl_waiting(code).map(Repl::Waiting)
    }

    /// Runs a script that may change nothing already there, for a console's preview.
    ///
    /// `Runtime.evaluate` with `throwOnSideEffect`. It may write only what it made and call only
    /// effect-free natives.
    ///
    /// # Errors
    /// A `SyntaxError` for a script that does not parse, the `EvalError` of one that was refused,
    /// and otherwise whatever it throws.
    pub fn eval_without_side_effects(&mut self, source: &str) -> JsResult {
        self.eval_watched(source, false)
    }

    /// [`Engine::eval_without_side_effects`] of a console's line in REPL mode.
    ///
    /// Read as [`Engine::eval_repl`] reads it, so a top-level `await` is a refusal.
    ///
    /// # Errors
    /// As [`Engine::eval_without_side_effects`].
    pub fn eval_repl_without_side_effects(&mut self, source: &str) -> JsResult {
        self.eval_watched(source, true)
    }

    fn eval_watched(&mut self, source: &str, repl: bool) -> JsResult {
        if self.poll_interrupt() {
            return Err(Value::UNDEFINED);
        }
        let code = self.compile_script_with(source.as_bytes(), Held::Nothing, repl)?;
        // A top-level `await` hands the rest of the script to the job queue, refused before any of
        // it runs.
        if self
            .codes
            .get(code)
            .instrs
            .contains(&crate::bytecode::Instr::Await)
        {
            return Err(self.make_error(crate::realm::NativeError::Eval, crate::effects::REFUSED));
        }
        self.watched(|engine| engine.run_script(code))
    }

    /// A console's script with a top-level `await`, run.
    ///
    /// As an async body driven to its first `await`, answering its last value's promise
    /// ([`Flags::FULFILS`]).
    ///
    /// [`Flags::FULFILS`]: crate::generator::Flags::FULFILS
    fn run_repl_waiting(&mut self, code: crate::function::CodeId) -> JsResult {
        use crate::generator::Flags;
        use crate::heap::object::ObjectId;
        let this = self.realm.global_this;
        let entry = self.frames.len();
        let args_base = self.stack_top + 2;
        self.reserve(2);
        self.stack[args_base - 2] = Value::UNDEFINED;
        self.stack[args_base - 1] = Value::UNDEFINED;
        self.stack_top = args_base;
        let generator = self.make_generator(
            code,
            this,
            ObjectId::NONE,
            crate::heap::scope::ScopeId::NONE,
            args_base,
            0,
        )?;
        let object = ObjectId::from_raw(generator.as_handle());
        if let Some((flags, _)) = self.generator(object) {
            self.set_generator_flags(object, Flags(flags.0 | Flags::FULFILS));
        }
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        let promise = self.start_async(object);
        self.running_native = running;
        crate::builtins::promise::mark_handled(self, promise);
        let held = self.root(promise);
        if !self.host_checkpoint && entry == 0 && !self.draining {
            self.run_microtasks();
        }
        self.unroot(held);
        Ok(promise)
    }

    /// [`Engine::eval`] for source text that is not valid UTF-8, holding an unpaired surrogate.
    ///
    /// # Errors
    /// As [`Engine::eval`].
    pub fn eval_bytes(&mut self, source: &[u8]) -> JsResult {
        self.eval_phase(source).1
    }

    /// [`Engine::eval_bytes`] of a text handed over, kept as the program's text without a copy.
    ///
    /// # Errors
    /// As [`Engine::eval`].
    pub fn eval_shared(&mut self, source: &std::rc::Rc<[u8]>) -> JsResult {
        self.eval_phase_held(source, Held::Bytes(std::rc::Rc::clone(source)))
            .1
    }

    /// As [`Engine::eval_bytes`], and where it stopped.
    ///
    /// # Errors
    /// As [`Engine::eval_bytes`].
    pub fn eval_phase(&mut self, source: &[u8]) -> (Phase, JsResult) {
        self.eval_phase_held(source, Held::Nothing)
    }

    fn eval_phase_held(&mut self, source: &[u8], held: Held) -> (Phase, JsResult) {
        // As `Engine::call`, a terminated engine starts nothing, the flag read afresh.
        if self.poll_interrupt() {
            return (Phase::Run, Err(Value::UNDEFINED));
        }
        match self.compile_script_held(source, held) {
            Ok(code) => (Phase::Run, self.run_script(code)),
            Err(error) => (Phase::Parse, Err(error)),
        }
    }

    /// Parses and compiles a script without running it, for [`Api::run_script`].
    ///
    /// Only the id names the body until it runs, so run it before anything may collect. See
    /// [`Engine::code_cache`].
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse or does not compile.
    ///
    /// [`Api::run_script`]: crate::Api::run_script
    pub fn compile_script(&mut self, source: &[u8]) -> JsResult<crate::function::CodeId> {
        self.compile_script_held(source, Held::Nothing)
    }

    /// [`Engine::compile_script`] of a text handed over, as [`Engine::eval_shared`] keeps it.
    ///
    /// # Errors
    /// As [`Engine::compile_script`].
    pub fn compile_script_shared(
        &mut self,
        source: &std::rc::Rc<[u8]>,
    ) -> JsResult<crate::function::CodeId> {
        self.compile_script_held(source, Held::Bytes(std::rc::Rc::clone(source)))
    }

    fn compile_script_held(
        &mut self,
        source: &[u8],
        held: Held,
    ) -> JsResult<crate::function::CodeId> {
        self.compile_script_with(source, held, false)
    }

    /// [`Engine::compile_script_held`] of a REPL-mode script where `repl` says.
    ///
    /// See [`Engine::eval_repl`].
    fn compile_script_with(
        &mut self,
        source: &[u8],
        held: Held,
        repl: bool,
    ) -> JsResult<crate::function::CodeId> {
        self.arm_stack_floor();
        // A pending step belongs to its run and is not left armed across an entry.
        if self.frames.is_empty() {
            self.clear_stepping();
        }
        self.name_this_source();
        let counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let lazy = self.reads_lazily();
        let kind = if repl {
            SourceKind::Repl
        } else {
            SourceKind::Script
        };
        let parsed = rockjumper_syntax::Parser::new(source, &mut self.interner, kind)
            .lazy(lazy)
            .parse();
        // The peak lies between these lines under `ROCKJUMPER_GC_TRACE_PEAKS`, the tree and then the
        // bytecode alive.
        if self.heap_tracing() {
            self.set_tree_parts(parsed.ast.memory_parts());
        }
        self.heap_note_tree(
            "parsed",
            source.len(),
            parsed.ast.memory(),
            parsed.ast.nodes_len(),
        );
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, held));
        }
        let compiled = if repl {
            crate::compile::compile_script_repl(self, parsed.ast, source)
        } else {
            crate::compile::compile_script_held(self, parsed.ast, source, held)
        };
        let code = match compiled {
            Ok(code) => code,
            Err(error) => return Err(self.compile_failure(&error)),
        };
        // The tree is the compiled program's now, kept while a body of it waits for its first call
        // ([`crate::compile::Retained`]), dropped here where none does.
        self.heap_note("compiled", source.len());
        drop(counted);
        Ok(code)
    }

    /// Parses and compiles a script without running it, to check it, and answers what its magic
    /// comments said, as a host's script object shows them.
    ///
    /// Compiled as well as parsed, since a duplicate binding parses but does not compile.
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse or does not compile.
    pub fn check_script(&mut self, source: &[u8]) -> JsResult<ScriptComments> {
        let _counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        self.name_this_source();
        let lazy = self.reads_lazily();
        let parsed = rockjumper_syntax::Parser::new(source, &mut self.interner, SourceKind::Script)
            .lazy(lazy)
            .parse();
        // The peak lies between these lines under `ROCKJUMPER_GC_TRACE_PEAKS`, the tree and then the
        // bytecode alive.
        if self.heap_tracing() {
            self.set_tree_parts(parsed.ast.memory_parts());
        }
        self.heap_note_tree(
            "parsed",
            source.len(),
            parsed.ast.memory(),
            parsed.ast.nodes_len(),
        );
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, Held::Nothing));
        }
        let comments = ScriptComments {
            source_url: parsed.ast.source_url().map(str::to_string),
            source_mapping_url: parsed.ast.source_mapping_url().map(str::to_string),
        };
        match compile_script(self, parsed.ast, source) {
            Ok(_) => Ok(comments),
            Err(error) => Err(self.compile_failure(&error)),
        }
    }

    /// A direct `eval` call, running in its caller's frame, however its arguments were written.
    ///
    /// The name written makes one, so `eval(...args)` is one too. Where the name no longer means
    /// the built-in, it is an ordinary call.
    ///
    /// # Errors
    /// A `SyntaxError` for text that does not parse, and whatever the text itself throws.
    pub(crate) fn direct_eval(
        &mut self,
        callee: Value,
        receiver: Value,
        code: &std::rc::Rc<crate::bytecode::Code>,
        pc: usize,
        strict_here: bool,
        args: &[Value],
    ) -> JsResult {
        // Not the built-in after all, so it is a call like any other, and the receiver is the one
        // the reference gives, which is the object a `with` opened when the name came from there.
        if callee != self.realm.eval_function {
            return self.call(callee, receiver, args);
        }
        let mut source = args.first().copied().unwrap_or(Value::UNDEFINED);
        let vouched = !source.is_string();
        if vouched {
            // `HostGetCodeForEval`, an object may stand for text, where the host says so.
            match self.code_for_eval(source) {
                Some(text) => source = text,
                None => return Ok(source),
            }
        }
        let id = crate::heap::string::StringId::from_raw(source.as_handle());
        let mut allowed = Self::eval_permissions(code, pc);
        if strict_here {
            allowed = allowed.with(Ctx::STRICT);
        }
        let site = self.frames.last().map(|frame| (frame.code, pc as u32));
        // The text compiled at this place before, run again ([`EvalCached`]), asked first, the
        // host's say is all that still has to be heard.
        if let Some(program) = self.eval_cache_hit(id, allowed, site) {
            if let Some(error) = self
                .code_generation_refused()
                .or_else(|| self.eval_text_refused(id, vouched))
            {
                return Err(error);
            }
            return self.run_direct_eval(program);
        }
        self.with_eval_text(id, |engine, text, held| {
            engine.eval_direct(text, allowed, held, site, vouched)
        })
    }

    /// The host's refusal of an `eval`'s text ([`CodeGenerationHook`]).
    ///
    /// [`CodeGenerationHook`]: crate::host::script::CodeGenerationHook
    pub(crate) fn eval_text_refused(
        &mut self,
        id: crate::heap::string::StringId,
        vouched: bool,
    ) -> Option<Value> {
        self.code_generation_hook.as_ref()?;
        let text = self.strings.to_wtf8(id);
        self.code_generation_check_text(crate::host::script::CodeKind::Eval, &text, vouched)
    }

    /// Runs `run` on an `eval` string's WTF-8 and what the program can keep of it.
    ///
    /// See [`Held`]. One-byte ASCII is read in place, any other string's WTF-8 made once and kept
    /// as the source's bytes, so its spans count bytes as every other source's do.
    pub(crate) fn with_eval_text(
        &mut self,
        id: crate::heap::string::StringId,
        run: impl FnOnce(&mut Self, &[u8], Held) -> JsResult,
    ) -> JsResult {
        enum Text {
            Ascii(*const u8, usize),
            Encoded(std::rc::Rc<[u8]>),
        }
        // A string of two bytes a unit is read as it is, a rope's leaves where they are, nothing
        // keeps it, so laying it out would be a copy for nothing.
        if !self.strings.is_narrow(id) {
            let bytes = self.strings.to_wtf8_shared(id);
            return run(self, &bytes, Held::Encoded(id, std::rc::Rc::clone(&bytes)));
        }
        let text = match self.strings.flatten(id) {
            rockjumper_syntax::TextRef::Latin1(bytes) if bytes.is_ascii() => {
                Text::Ascii(bytes.as_ptr(), bytes.len())
            }
            rockjumper_syntax::TextRef::Latin1(_) | rockjumper_syntax::TextRef::Utf16(_) => {
                Text::Encoded(self.strings.to_wtf8_shared(id))
            }
        };
        match &text {
            // SAFETY: the string is the argument of the call being made, which keeps its cell alive
            // until the call returns and past it (the program compiled from it holds it). A cell
            // never moves and a flat string's units are never written again. So the bytes stay
            // where they are for as long as the engine, borrowed again by `run`, reads them.
            Text::Ascii(at, len) => run(
                self,
                unsafe { std::slice::from_raw_parts(*at, *len) },
                Held::String(id),
            ),
            Text::Encoded(bytes) => run(self, bytes, Held::Encoded(id, std::rc::Rc::clone(bytes))),
        }
    }

    /// A direct `eval` of `source`. `vouched` as [`CodeGenerationHook`] says.
    ///
    /// [`CodeGenerationHook`]: crate::host::script::CodeGenerationHook
    pub(crate) fn eval_direct(
        &mut self,
        source: &[u8],
        allowed: Ctx,
        held: Held,
        site: EvalSite,
        vouched: bool,
    ) -> JsResult {
        self.as_evalled(|engine| engine.eval_direct_named(source, allowed, held, site, vouched))
    }

    /// Compiles and runs what an `eval` or `Function` was handed, as code named `<anonymous>`.
    ///
    /// Its origin is the running script's, as `PerformEval` says, and where it ran is remembered
    /// for its frames. Both are restored after.
    pub(crate) fn as_evalled(&mut self, run: impl FnOnce(&mut Self) -> JsResult) -> JsResult {
        let named = std::mem::replace(&mut self.source_name, crate::source::ANONYMOUS.to_string());
        let inherited = self.inherited_origin();
        let origin = std::mem::replace(&mut self.source_origin, inherited);
        let here = self.eval_origin_here();
        let evalled = self.source_eval_origin.replace(here);
        let answer = run(self);
        self.source_name = named;
        self.source_origin = origin;
        self.source_eval_origin = evalled;
        answer
    }

    /// [`Engine::eval_direct`], with the source already named.
    ///
    /// # Errors
    /// As [`Engine::eval_direct`].
    fn eval_direct_named(
        &mut self,
        source: &[u8],
        allowed: Ctx,
        held: Held,
        site: EvalSite,
        vouched: bool,
    ) -> JsResult {
        // The same gate the indirect form has, a host that forbade code generation forbade both
        // forms of it, which is the only answer that means anything.
        if let Some(error) = self.code_generation_refused() {
            return Err(error);
        }
        if let Some(error) =
            self.code_generation_check_text(crate::host::script::CodeKind::Eval, source, vouched)
        {
            return Err(error);
        }
        // A direct `eval` inside a class body inherits its private names.
        let privates = self.visible_private_names();
        let outer_lexical = self.lexical_names_around_eval();
        self.arm_stack_floor();
        // Filed for the next time ([`EvalCached`]), a string handed over as one or as its WTF-8,
        // where no private name could make the same text mean something else.
        let cached = match held {
            Held::String(id) | Held::Encoded(id, _) if privates.is_empty() => Some(id),
            _ => None,
        };
        let counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let lazy = self.reads_lazily();
        let parsed = rockjumper_syntax::parse_direct_eval(
            source,
            &mut self.interner,
            allowed,
            &privates,
            lazy,
        );
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, held));
        }
        let code = match crate::compile::compile_direct_eval(
            self,
            parsed.ast,
            source,
            allowed,
            held,
            outer_lexical,
        ) {
            Ok(code) => code,
            Err(error) => return Err(self.compile_failure(&error)),
        };
        self.note_compiled(code, false);
        drop(counted);
        if let Some(id) = cached {
            self.eval_cache_keep(id, allowed, site, code, source);
        }
        self.run_direct_eval(code)
    }

    /// Files a program the eval cache may hand out again.
    fn eval_cache_keep(
        &mut self,
        id: crate::heap::string::StringId,
        allowed: Ctx,
        site: EvalSite,
        code: crate::function::CodeId,
        source: &[u8],
    ) {
        let body = self.codes.get(code);
        // A body whose block functions depend on where it was evaluated is that place's alone.
        if body
            .flags
            .contains(crate::bytecode::CodeFlags::BLOCK_FUNCTIONS)
        {
            return;
        }
        // Handed out as a copy where sharing would be wrong, for template literals and compiled
        // bodies ([`Engine::template_object`]).
        let makes_functions = body
            .constants
            .iter()
            .any(|constant| matches!(constant, crate::bytecode::Constant::Function(_)));
        let copies = source.contains(&b'`') || self.jit.enabled && makes_functions;
        if source.len() > EVAL_CACHE_AT_ONCE {
            let seen = (self.text_hash(id), source.len());
            if !self.eval_seen.contains(&seen) {
                self.eval_seen.rotate_right(1);
                self.eval_seen[0] = seen;
                return;
            }
        }
        let held: usize = self.eval_cache.iter().map(|entry| entry.bytes).sum();
        let mut over = held + source.len();
        while !self.eval_cache.is_empty()
            && (self.eval_cache.len() >= EVAL_CACHE_ENTRIES || over > EVAL_CACHE_BYTES)
        {
            over -= self.eval_cache.remove(0).bytes;
        }
        let bytes = source.len();
        // Filed from inside `as_evalled`, where the origin the text inherited is the one in force.
        let origin = self.source_origin;
        self.eval_cache.push(EvalCached {
            source: id,
            allowed,
            realm: self.realm_index,
            origin,
            site,
            code,
            template: None,
            copies,
            bytes,
            fresh: 0,
            used: true,
        });
    }

    /// The program an `eval` of this string compiled before here, moved to the young end.
    ///
    /// Or a copy of it ([`EvalCached::template`]). Keyed by text.
    pub(crate) fn eval_cache_hit(
        &mut self,
        source: crate::heap::string::StringId,
        allowed: Ctx,
        site: EvalSite,
    ) -> Option<crate::function::CodeId> {
        let realm = self.realm_index;
        // A direct eval's place names the code that calls it, and so its origin, only an indirect
        // one's has to be looked for.
        let origin = site.is_none().then(|| self.inherited_origin());
        let length = self.strings.len_of(source);
        let candidates: Vec<usize> = (0..self.eval_cache.len())
            .filter(|&at| {
                let entry = &self.eval_cache[at];
                entry.site == site
                    && entry.allowed == allowed
                    && entry.realm == realm
                    && origin.is_none_or(|origin| entry.origin == origin)
                    && (entry.source == source || self.strings.len_of(entry.source) == length)
            })
            .collect();
        // Two texts of one length differ, nearly always, within their first words.
        let at = candidates.into_iter().find(|&at| {
            let held = self.eval_cache[at].source;
            held == source || self.same_text(held, source)
        })?;
        let mut entry = self.eval_cache.remove(at);
        entry.used = true;
        // The template made at the first evaluation handed out again, a text evaluated once,
        // octane-code-load makes every one unique, never pays for it.
        if entry.copies && entry.template.is_none() {
            entry.template = Some(crate::compilation_cache::Template::of(self, entry.code));
            entry.fresh = 1;
        }
        let code = match &entry.template {
            Some(template) => crate::compilation_cache::copy(self, template, entry.source),
            None => entry.code,
        };
        self.eval_cache.push(entry);
        Some(code)
    }

    /// A hash of a string's units, by which the eval cache files texts.
    pub(crate) fn text_hash(&mut self, id: crate::heap::string::StringId) -> u64 {
        self.strings.flatten(id);
        match self.strings.flat_of(id) {
            Some(rockjumper_syntax::TextRef::Latin1(bytes)) => {
                crate::compilation_cache::hash(bytes)
            }
            Some(rockjumper_syntax::TextRef::Utf16(units)) => {
                let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
                crate::compilation_cache::hash(&bytes) ^ 1
            }
            None => 0,
        }
    }

    /// Whether two strings of one length hold the same units, laid out flat first.
    fn same_text(
        &mut self,
        one: crate::heap::string::StringId,
        other: crate::heap::string::StringId,
    ) -> bool {
        self.strings.flatten(one);
        self.strings.flatten(other);
        match (self.strings.flat_of(one), self.strings.flat_of(other)) {
            (
                Some(rockjumper_syntax::TextRef::Latin1(a)),
                Some(rockjumper_syntax::TextRef::Latin1(b)),
            ) => a == b,
            (
                Some(rockjumper_syntax::TextRef::Utf16(a)),
                Some(rockjumper_syntax::TextRef::Utf16(b)),
            ) => a == b,
            // A text of one width and one of the other differ wherever either has a unit only it
            // can hold, and are compared unit by unit where neither does.
            (
                Some(rockjumper_syntax::TextRef::Latin1(a)),
                Some(rockjumper_syntax::TextRef::Utf16(b)),
            )
            | (
                Some(rockjumper_syntax::TextRef::Utf16(b)),
                Some(rockjumper_syntax::TextRef::Latin1(a)),
            ) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(&x, &y)| u16::from(x) == y),
            _ => false,
        }
    }

    /// `eval(source)` and a body built from text, held as `held`, compiled in the global scope.
    ///
    /// Right for indirect eval, `new Function` and `setTimeout("…")`. A direct `eval` is
    /// [`Engine::eval_direct`].
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse, and otherwise whatever the code throws.
    pub(crate) fn eval_source_held(&mut self, source: &[u8], strict: bool, held: Held) -> JsResult {
        self.arm_stack_floor();
        let counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let lazy = self.reads_lazily();
        let parsed = rockjumper_syntax::Parser::new(source, &mut self.interner, SourceKind::Script)
            .lazy(lazy)
            .parse();
        // The peak lies between these lines under `ROCKJUMPER_GC_TRACE_PEAKS`, the tree and then the
        // bytecode alive.
        if self.heap_tracing() {
            self.set_tree_parts(parsed.ast.memory_parts());
        }
        self.heap_note_tree(
            "parsed",
            source.len(),
            parsed.ast.memory(),
            parsed.ast.nodes_len(),
        );
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, held));
        }
        // Strict eval gets a scope of its own for its `var`s, which is the whole of what "strict
        // eval does not leak" means, a strict script body declares nothing on the global object.
        let cached = match held {
            Held::String(id) | Held::Encoded(id, _) => Some(id),
            _ => None,
        };
        let code =
            match crate::compile::compile_indirect_eval(self, parsed.ast, source, strict, held) {
                Ok(code) => code,
                Err(error) => return Err(self.compile_failure(&error)),
            };
        self.note_compiled(code, false);
        drop(counted);
        if let Some(id) = cached {
            self.eval_cache_keep(id, Self::indirect_eval_ctx(strict), None, code, source);
        }
        self.run_script(code)
    }

    /// The grammar an indirect `eval` reads its text under, as the eval cache files it.
    pub(crate) fn indirect_eval_ctx(strict: bool) -> Ctx {
        Ctx::empty().set(Ctx::STRICT, strict)
    }

    /// The body `new Function` assembled, run as an expression.
    ///
    /// An indirect `eval` in all but one thing, the function it evaluates to does not bind its own
    /// name. See [`compile::compile_dynamic_function`].
    ///
    /// # Errors
    /// A `SyntaxError` for a body or a parameter list that does not parse.
    ///
    /// [`compile::compile_dynamic_function`]: crate::compile::compile_dynamic_function
    pub(crate) fn eval_dynamic_function(
        &mut self,
        source: &[u8],
        params_end: u32,
        held: Held,
    ) -> JsResult {
        // As `eval_direct`, `CreateDynamicFunction` gives the function the active ScriptOrModule.
        self.as_evalled(|engine| {
            engine.eval_dynamic_function_named(source, params_end, u32::MAX, held)
        })
    }

    /// [`Engine::eval_dynamic_function`], keeping whatever the source is currently called.
    ///
    /// For [`Engine::compile_function`], whose host named the file. `params_end` is just past the
    /// parameter list's `)` ([`rockjumper_syntax::Parser::dynamic_function`]), and `body_close`
    /// where a host's body ends, `u32::MAX` for text read as `new Function` reads it
    /// ([`rockjumper_syntax::Parser::wrapped_body`]).
    ///
    /// # Errors
    /// As [`Engine::eval_dynamic_function`].
    pub(crate) fn eval_dynamic_function_named(
        &mut self,
        source: &[u8],
        params_end: u32,
        body_close: u32,
        held: Held,
    ) -> JsResult {
        let code = self.compile_dynamic_function(source, params_end, body_close, held)?;
        let answer = self.run_script(code);
        // The function's own body is compiled as the program makes it.
        self.note_compiled(code, true);
        answer
    }

    /// The `Function` constructors' [`Engine::eval_dynamic_function`], the program compiled before
    /// for the same text, realm and active script's origin run again.
    ///
    /// Not with the compilation cache off, under a debugger, which is told of each compile, or
    /// while coverage is counted. Nor for a text with a template literal, whose object belongs to
    /// the literal each parse makes.
    ///
    /// # Errors
    /// As [`Engine::eval_dynamic_function`].
    pub(crate) fn dynamic_function_of(
        &mut self,
        text: &std::rc::Rc<[u8]>,
        params_end: u32,
    ) -> JsResult {
        if !self.config.compilation_cache || self.debugging() || self.coverage.is_some() {
            return self.eval_dynamic_function(
                text,
                params_end,
                Held::Bytes(std::rc::Rc::clone(text)),
            );
        }
        let key = crate::compilation_cache::DynamicKey {
            realm: self.realm_index,
            origin: self.inherited_origin(),
            params_end,
            hash: crate::compilation_cache::hash(text),
        };
        if let Some(code) = self.dynamic_functions.find(&key, text) {
            return self.run_script(code);
        }
        self.as_evalled(|engine| {
            let (code, tagged) = engine.compile_dynamic_function_tagged(
                text,
                params_end,
                u32::MAX,
                Held::Bytes(std::rc::Rc::clone(text)),
            )?;
            // A tagged template's object is each parse's own.
            if !tagged {
                engine
                    .dynamic_functions
                    .keep(key, std::rc::Rc::clone(text), code);
            }
            let answer = engine.run_script(code);
            engine.note_compiled(code, true);
            answer
        })
    }

    /// A dynamic function's text parsed and compiled to the program that makes the function.
    ///
    /// # Errors
    /// As [`Engine::eval_dynamic_function`].
    pub(crate) fn compile_dynamic_function(
        &mut self,
        source: &[u8],
        params_end: u32,
        body_close: u32,
        held: Held,
    ) -> JsResult<crate::function::CodeId> {
        self.compile_dynamic_function_tagged(source, params_end, body_close, held)
            .map(|(code, _)| code)
    }

    /// [`Engine::compile_dynamic_function`], and whether the text has a tagged template.
    ///
    /// # Errors
    /// As [`Engine::eval_dynamic_function`].
    pub(crate) fn compile_dynamic_function_tagged(
        &mut self,
        source: &[u8],
        params_end: u32,
        body_close: u32,
        held: Held,
    ) -> JsResult<(crate::function::CodeId, bool)> {
        self.arm_stack_floor();
        let counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let lazy = self.reads_lazily();
        // The parameter list has to end where it was put, just before the `)` past it, which the
        // parser asks as it reads the list.
        let parsed = rockjumper_syntax::Parser::new(source, &mut self.interner, SourceKind::Script)
            .lazy(lazy)
            .dynamic_function(params_end - 1)
            .wrapped_body(body_close)
            .parse();
        // The peak lies between these lines under `ROCKJUMPER_GC_TRACE_PEAKS`, the tree and then the
        // bytecode alive.
        if self.heap_tracing() {
            self.set_tree_parts(parsed.ast.memory_parts());
        }
        self.heap_note_tree(
            "parsed",
            source.len(),
            parsed.ast.memory(),
            parsed.ast.nodes_len(),
        );
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, held));
        }
        // And the text has to be the one function it was assembled to be, asked once it is read and
        // said at the last token. See [`single_function`].
        if !single_function(&parsed.ast) {
            let mut errors = rockjumper_syntax::Errors::new();
            let end = source.len() as u32;
            errors.push(
                rockjumper_syntax::Span::new(end - 1, end),
                rockjumper_syntax::Message::SingleFunctionLiteral,
            );
            return Err(self.parse_failure(&errors, source, held));
        }
        // A host's body, one read alone, is a script's program (`compile_dynamic_function`).
        let host_body = body_close != u32::MAX;
        let tagged = parsed.ast.has_tagged_template();
        let code = match crate::compile::compile_dynamic_function(
            self, parsed.ast, source, held, host_body,
        ) {
            Ok(code) => code,
            Err(error) => return Err(self.compile_failure(&error)),
        };
        drop(counted);
        Ok((code, tagged))
    }

    /// What a text that did not parse throws, as a `SyntaxError`.
    ///
    /// Its place is kept on the error ([`error::keep_place`]), not in its message,
    /// from [`rockjumper_syntax::Errors::reported`].
    ///
    /// [`error::keep_place`]: crate::builtins::error::keep_place
    pub(crate) fn compile_failure(&mut self, error: &crate::compile::CompileError) -> Value {
        if error.exhausted {
            return self.heap_limit_error();
        }
        if error.overflow {
            self.stack_overflow()
        } else {
            self.syntax_error(&error.message)
        }
    }

    pub(crate) fn parse_failure(
        &mut self,
        errors: &rockjumper_syntax::Errors,
        source: &[u8],
        held: Held,
    ) -> Value {
        if errors.was_exhausted() {
            return self.heap_limit_error();
        }
        if errors.overflowed() {
            return self.stack_overflow();
        }
        let Some(error) = errors.reported() else {
            return self.syntax_error("");
        };
        let (start, end) = (error.span.start, error.span.end);
        let value = self.syntax_error(&error.message);
        let guard = self.root(value);
        let (text, _) = self.keep_source(source, held);
        crate::builtins::error::keep_place(
            self,
            crate::heap::object::ObjectId::from_raw(value.as_handle()),
            text,
            start,
            end,
        );
        self.unroot(guard);
        value
    }

    /// Runs a script and takes its result as `T`, strictly ([`FromValue`]).
    ///
    /// ```
    /// let mut engine = rockjumper::Engine::new();
    /// let answer: f64 = engine.eval_as("[1, 2, 3].map(x => x * 2).reduce((a, b) => a + b)")?;
    /// assert_eq!(answer, 12.0);
    /// let words: Vec<String> = engine.eval_as("'a b'.split(' ')")?;
    /// assert_eq!(words, ["a", "b"]);
    /// # Ok::<(), rockjumper::Uncaught>(())
    /// ```
    ///
    /// # Errors
    /// [`Uncaught`], what the script threw, that its steps ran out, or that its result is no `T`.
    pub fn eval_as<T: FromValue>(&mut self, source: &str) -> Result<T, Uncaught> {
        let value = match self.eval(source) {
            Ok(value) => value,
            Err(error) => return Err(self.uncaught(error)),
        };
        let guard = self.root(value);
        let taken = T::from_value(self, value);
        self.unroot(guard);
        taken
    }

    /// Runs a script and renders the result as node's `util.inspect` writes it, on one line.
    ///
    /// `[ 2, 4, 6 ]`, `{ a: 1 }`, `Map(1) { 'k' => 1 }`, a string in quotes. It runs nothing of the
    /// program to do so, no getter and no `toString`.
    ///
    /// # Errors
    /// [`Uncaught`], the value the script threw, rendered the same way, or that its steps ran out
    /// ([`Engine::set_step_budget`]).
    pub fn eval_to_string(&mut self, source: &str) -> Result<String, Uncaught> {
        match self.eval(source) {
            Ok(value) => Ok(self.inspect(value)),
            Err(error) => Err(self.uncaught(error)),
        }
    }

    /// What a host is told of an evaluation that ended with `error`.
    pub(crate) fn uncaught(&mut self, error: Value) -> Uncaught {
        let rendered = if self.out_of_steps {
            crate::host::OUT_OF_STEPS.to_string()
        } else {
            self.inspect(error)
        };
        Uncaught { rendered }
    }

    /// The unchecked half of [`Api::inspect`](crate::Api::inspect), for the engine's own callers.
    pub(crate) fn inspect(&mut self, value: Value) -> String {
        self.render(value)
    }
}

/// Whether a parsed program is just the one function its text was assembled to be.
///
/// `new Function` checks its parameters and body parse on their own too, so no text escapes the
/// brackets.
fn single_function(ast: &Ast) -> bool {
    let Some(Node::Program(list)) = ast.get(ast.root()) else {
        return false;
    };
    let items = ast.list(list);
    let [only] = items else { return false };
    let Some(Node::ExprStatement(expression)) = ast.get(*only) else {
        return false;
    };
    matches!(ast.get(expression), Some(Node::Function(_)))
}
