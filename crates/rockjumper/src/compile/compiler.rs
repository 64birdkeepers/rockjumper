// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compiler's state, and a program, a function and a body compiled.

use super::{cached, fuse};
use rustc_hash::{FxHashMap, FxHashSet};

use rockjumper_syntax::ast::{Ast, FuncFlags, FuncId, ImportPhase};
use rockjumper_syntax::{Atom, Ctx, Span};

use crate::bytecode::{Code, CodeFlags, Constant, Instr, Pc};
use crate::engine::Engine;
use crate::function::CodeId;
use crate::message::Message;

use super::func::Lazy;

/// What went wrong while compiling.
///
/// Only the errors a parse cannot catch reach here, a `const` assigned to, a `super` with no home.
/// Everything else the parser has already refused.
#[derive(Debug)]
pub(crate) struct CompileError {
    /// What is wrong.
    pub message: String,
    /// Whether the tree's depth failed, not a `SyntaxError`.
    pub overflow: bool,
    /// Whether the compile outgrew the host's budget, not a `SyntaxError` either.
    pub exhausted: bool,
}

/// Compiles a whole script.
///
/// # Errors
/// The first thing the compiler could not make sense of.
pub(crate) fn compile_script(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
) -> Result<CodeId, CompileError> {
    compile_program(engine, ast, source, Program::default()).map(|(code, _)| code)
}

/// [`compile_script`] of a text held as its caller has it ([`Held`]).
///
/// # Errors
/// As [`compile_script`].
///
/// [`Held`]: crate::source::Held
pub(crate) fn compile_script_held(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
    held: crate::source::Held,
) -> Result<CodeId, CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            held,
            ..Program::default()
        },
    )
    .map(|(code, _)| code)
}

/// [`compile_script`] of a script a console evaluates in REPL mode ([`Program::repl`]).
///
/// Its redeclarations are read off the realm now, so it runs straight after.
///
/// # Errors
/// As [`compile_script`].
pub(crate) fn compile_script_repl(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
) -> Result<CodeId, CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            repl: true,
            ..Program::default()
        },
    )
    .map(|(code, _)| code)
}

/// The same, with every function compiled now rather than at its first call.
///
/// For a host that keeps the bytecode, and for printing it.
///
/// # Errors
/// As [`compile_script`].
pub(crate) fn compile_script_whole(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
) -> Result<CodeId, CompileError> {
    debug_assert!(
        (0..ast.func_count() as u32).all(|at| !ast.func(FuncId::from_index(at)).is_dropped()),
        "a program compiled whole was read lazily"
    );
    compile_program(engine, ast, source, Program::default()).map(|(code, _)| code)
}

/// Compiles a module, and reports what it imports and exports.
///
/// Linking needs every imported and exported name, with each export's slot, before any code runs.
///
/// # Errors
/// The first thing the compiler could not make sense of.
pub(crate) fn compile_module(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
) -> Result<(CodeId, ModuleMeta), CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            module: true,
            strict: true,
            ..Program::default()
        },
    )
}

/// One `from "…"`, with whatever `with { … }` said about it.
///
/// The attributes are part of what identifies the module, `import "d.json" with {type: "json"}` and
/// `import "d.json"` ask for two different things, and only one of them is JSON.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) struct Request {
    /// The text between the quotes.
    pub specifier: String,
    /// What `with { type: … }` said, or empty when it said nothing.
    pub kind: String,
    /// Every key and value `with { … }` said, by key as V8 keeps them, `type` among them.
    pub attributes: Vec<(String, String)>,
    /// How far the ask goes.
    ///
    /// Part of what identifies the request, not a note about it, a module both deferred and
    /// ordinarily imported is asked for twice, and it is the ordinary ask that evaluates it.
    pub phase: ImportPhase,
}

/// What a module asks for and what it offers.
#[derive(Clone, Default, Debug)]
pub(crate) struct ModuleMeta {
    /// Every specifier the module names, deduplicated, in the order they were first written.
    pub requests: Vec<Request>,
    /// One `import` binding.
    pub imports: Vec<ImportEntry>,
    /// An export whose value is a binding of this module.
    pub(crate) local_exports: Vec<LocalExport>,
    /// An export that is really another module's, named here.
    pub(crate) indirect_exports: Vec<IndirectExport>,
    /// `export * from "m"`, every name `m` offers, except `default`.
    pub(crate) star_exports: Vec<StarExport>,
    /// Where each name is first among [`ModuleMeta::local_exports`] and
    /// [`ModuleMeta::indirect_exports`], made at the first ask, once the lists are complete.
    exported: std::cell::OnceCell<ExportPlaces>,
}

/// Where an exported name is first among a module's local and its indirect exports.
type ExportPlaces = FxHashMap<String, (Option<u32>, Option<u32>)>;

impl ModuleMeta {
    /// The local export of `name`, the first written.
    pub(crate) fn local_export(&self, name: &str) -> Option<&LocalExport> {
        let (at, _) = self.exported().get(name)?;
        self.local_exports.get((*at)? as usize)
    }

    /// The indirect export of `name`, the first written.
    pub(crate) fn indirect_export(&self, name: &str) -> Option<&IndirectExport> {
        let (_, at) = self.exported().get(name)?;
        self.indirect_exports.get((*at)? as usize)
    }

    fn exported(&self) -> &ExportPlaces {
        self.exported.get_or_init(|| {
            let mut places = ExportPlaces::default();
            for (at, entry) in self.local_exports.iter().enumerate() {
                places
                    .entry(entry.name.clone())
                    .or_default()
                    .0
                    .get_or_insert(at as u32);
            }
            for (at, entry) in self.indirect_exports.iter().enumerate() {
                places
                    .entry(entry.name.clone())
                    .or_default()
                    .1
                    .get_or_insert(at as u32);
            }
            places
        })
    }
}

/// One part of the name inferred for an anonymous function.
#[derive(Clone, Copy, Debug)]
pub(super) enum Inferred {
    /// A declaration's or an assignment's target.
    Target(rockjumper_syntax::ast::NodeId),
    /// The key of an object literal's property the value is written under.
    Key(Atom),
    /// What a call or `new` calls, whose arguments are compiled.
    Callee(rockjumper_syntax::ast::NodeId),
    /// Where a call's arguments begin, a function written right there named by nothing.
    Arguments,
}

/// What kind of name the inferrer was given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NameKind {
    Variable,
    Literal,
    Enclosing,
}

/// `export * from "m"`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StarExport {
    /// Which of [`ModuleMeta::requests`].
    pub request: u32,
    /// Where the `*` is written, where an error points for a name ambiguous through it.
    pub at: (u32, u32),
}

/// `import { a as b } from "m"`, and its two cousins.
#[derive(Clone, Debug)]
pub(crate) struct ImportEntry {
    /// Which of [`ModuleMeta::requests`].
    pub request: u32,
    /// The name asked for, or `None` for `import * as ns`.
    pub name: Option<String>,
    /// The scope slot the binding lands in here.
    pub slot: u32,
    /// The name it is bound to here, for error messages.
    pub local: String,
    /// Where the name asked for is written, for the not-found error.
    pub at: (u32, u32),
}

/// `export let x`, `export { x }`, `export default …`.
#[derive(Clone, Debug)]
pub(crate) struct LocalExport {
    /// The name other modules ask for.
    pub name: String,
    /// The scope slot it lives in.
    pub slot: u32,
    /// The local name, which decides whether it re-exports an import.
    pub local: String,
}

/// `export { x } from "m"`, and `export * as ns from "m"`.
#[derive(Clone, Debug)]
pub(crate) struct IndirectExport {
    /// The name other modules ask for.
    pub name: String,
    /// Which of [`ModuleMeta::requests`].
    pub request: u32,
    /// The name asked of it, or `None` for `export * as ns`.
    pub import: Option<String>,
    /// How far the ask went, as `export { x }` of an `import source x`.
    pub phase: ImportPhase,
    /// Where the specifier is written, for the error that says the name is not there.
    pub at: (u32, u32),
}

/// The same, for an indirect `eval`'s body, whose global declarations can be deleted.
///
/// # Errors
/// The first thing the compiler could not make sense of.
pub(crate) fn compile_indirect_eval(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
    strict: bool,
    held: crate::source::Held,
) -> Result<CodeId, CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            strict,
            eval_code: true,
            held,
            ..Program::default()
        },
    )
    .map(|(code, _)| code)
}

/// The same, for the `(function anonymous(…) { … })` that `new Function` assembles.
///
/// The function it builds does not bind its own name. A host's function (`host_body`) is a
/// script's program rather than an `eval`'s, as `CreateDynamicFunction` does not reach it, which
/// declares nothing either way, so a code cache may hold it.
///
/// # Errors
/// The first thing the compiler could not make sense of.
pub(crate) fn compile_dynamic_function(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
    held: crate::source::Held,
    host_body: bool,
) -> Result<CodeId, CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            eval_code: !host_body,
            dynamic_function: true,
            held,
            ..Program::default()
        },
    )
    .map(|(code, _)| code)
}

/// The same, for a direct `eval`'s body.
///
/// Unresolved names become by-name instructions, and the body runs in its caller's scopes.
///
/// # Errors
/// The first thing the compiler could not make sense of.
pub(crate) fn compile_direct_eval(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
    allowed: Ctx,
    held: crate::source::Held,
    outer_lexical: Vec<String>,
) -> Result<CodeId, CompileError> {
    compile_program(
        engine,
        ast,
        source,
        Program {
            dynamic: true,
            strict: allowed.has(Ctx::STRICT),
            eval_code: true,
            in_parameters: allowed.has(Ctx::IN_PARAMETERS),
            in_function: allowed.has(Ctx::FUNCTION),
            module: false,
            // Kept, so that an `eval` written inside this body is granted exactly what this one
            // was. See [`crate::bytecode::Code::eval_ctx`].
            direct_ctx: Some(allowed),
            dynamic_function: false,
            held,
            outer_lexical,
            repl: false,
        },
    )
    .map(|(code, _)| code)
}

/// What kind of top-level code is being compiled.
#[derive(Clone, Debug, Default)]
pub(super) struct Program {
    /// The body of a *direct* `eval`, which resolves its names at run time.
    pub(super) dynamic: bool,
    /// Strict, whether or not the text says so.
    pub(super) strict: bool,
    /// An `eval` of either kind, whose global declarations are configurable.
    pub(super) eval_code: bool,
    /// A direct `eval` written in a parameter's default value, where `arguments` is spoken for.
    pub(super) in_parameters: bool,
    /// A direct `eval` inside a function, where `arguments` means the caller's.
    pub(super) in_function: bool,
    /// Module code, strict, `import` and `export` allowed, and no `var` on the global object.
    pub(super) module: bool,
    /// For a direct `eval`, the grammar parameters its text was parsed under.
    pub(super) direct_ctx: Option<Ctx>,
    /// The body `new Function` built, whose outermost function binds no name of its own.
    pub(super) dynamic_function: bool,
    /// The text as a string the program holds, which bodies name.
    pub(super) held: crate::source::Held,
    /// For a direct `eval`, the lexical names up to its var scope (Annex B.3.2.3).
    pub(super) outer_lexical: Vec<String>,
    /// A REPL-mode script, whose repeated top-level lexicals reuse earlier bindings.
    pub(super) repl: bool,
}

/// What a program's uncompiled bodies share, without the tree.
pub(crate) struct ProgramSource {
    /// The records of the functions skipped as the program was read.
    pub(crate) skips: rockjumper_syntax::ast::Skips,
    /// The handle every body names its text by ([`Engine::keep_source`]).
    pub(crate) source: crate::heap::string::StringId,
    /// The text as WTF-8, where the engine keeps bytes, which span offsets index. `None` for an
    /// ASCII string kept as it is ([`Engine::keep_source`]), whose units are its bytes.
    pub(crate) bytes: Option<crate::source::SourceBytes>,
    /// Whether the whole program is the body of a direct `eval`.
    pub(crate) eval_body_program: bool,
    /// Whether it is module code.
    pub(crate) module: bool,
    /// The checks a code cache's stubs are held to before they run (`crate::host::cache`).
    pub(crate) checks: Option<Box<cached::CacheChecks>>,
    /// Every name the program writes, sorted ([`rockjumper_syntax::ast::Ast::assigned`]).
    pub(crate) assigned: Box<[Atom]>,
    /// The program the compilation cache matched with this one's text.
    pub(crate) canonical: std::cell::Cell<u32>,
}

pub(super) fn compile_program(
    engine: &mut Engine,
    ast: Ast,
    source: &[u8],
    program: Program,
) -> Result<(CodeId, ModuleMeta), CompileError> {
    // A host's bytes may hold more units than a string may, and a literal in them would be longer
    // than any string, so the whole text is refused, as no string could hold it either.
    let most = crate::heap::string::MAX_LENGTH as usize;
    if source.len() > most && rockjumper_syntax::wtf8_measure(source).0 > most {
        return Err(CompileError {
            message: "this program is longer than a string may be".to_string(),
            overflow: false,
            exhausted: false,
        });
    }
    let Program {
        dynamic,
        strict,
        eval_code,
        in_parameters,
        in_function,
        module,
        direct_ctx,
        dynamic_function,
        held,
        outer_lexical,
        repl,
    } = program;
    let outer_lexical: Vec<Atom> = outer_lexical
        .iter()
        .map(|name| engine.interner.intern(name))
        .collect();
    let clock = rockjumper_syntax::stats::start();
    // Where a direct `eval` can reach is settled per function by the parser.
    let top = ast.top();
    // An earlier script may supply a name, but never shadow a binding this program resolved.
    let top_eval = top.flags.contains(FuncFlags::USES_DIRECT_EVAL);
    let eval_dynamic = dynamic || top_eval;
    // Not `|| realm_lexicals`, which would make every unbound name resolve at run time.
    let dynamic_names = eval_dynamic;
    let debugging = engine.debugging();
    // A debugger can evaluate anywhere, so every binding goes where a name can reach.
    let assume_captured = dynamic || debugging || top.flags.contains(FuncFlags::ENCLOSES_EVAL);
    let name = engine.string("");
    // The text as the engine keeps it, under the name a stack trace made from any body compiled
    // out of it gives. One entry per file, not per body. See `crate::source`.
    let (source_id, bytes) = engine.keep_source(source, held);
    // What a `//# sourceURL=` comment called the text, which its frames print.
    // Making the name allocates, and the text is in nothing but a local yet.
    if let Some(url) = ast.source_url() {
        let guard = engine.root(crate::value::Value::string(source_id.raw()));
        let url = engine.string(url);
        engine.unroot(guard);
        engine.sources.set_source_url(source_id, url);
    }
    // And what a `//# sourceMappingURL=` comment said, which a code cache of it keeps.
    if let Some(url) = ast.source_mapping_url() {
        let guard = engine.root(crate::value::Value::string(source_id.raw()));
        let url = engine.string(url);
        engine.unroot(guard);
        engine.sources.set_source_mapping_url(source_id, url);
    }
    let mut ast = ast;
    let program = std::rc::Rc::new(ProgramSource {
        skips: ast.take_skips(),
        source: source_id,
        bytes,
        eval_body_program: dynamic,
        module,
        checks: None,
        assigned: ast.assigned().into(),
        canonical: std::cell::Cell::new(crate::compilation_cache::NOT_LOOKED),
    });
    let mut compiler = Compiler {
        debugging,
        mark_statements: debugging && !dynamic_function,
        engine,
        ast: &ast,
        program: &program,
        infer: Vec::new(),
        members_infer: Vec::new(),
        enclosing: Atom::EMPTY,
        error: None,
        source: source_id,
        switch_depth: 0,
        class_depth: 0,
        outer_lexical,
        current_captures: None,
        scopes: Vec::new(),
        depth: 0,
        _armed: rockjumper_syntax::ArmedFloor::when_unset(),
        floor: rockjumper_syntax::StackFloor::now(),
        limit: rockjumper_syntax::nesting_limit_here(),
        // A function holding an `eval` or `with` puts every binding where names reach.
        assume_captured,
        mapping_wanted: false,
        dynamic_names,
        eval_dynamic,
        eval_within: top_eval,
        own_eval: top_eval,
        eval_body_program: dynamic,
        // Only the body of a direct `eval` declares into somebody else's variable environment.
        eval_body: dynamic,
        script_top: !eval_code && !module,
        with_scopes: Vec::new(),
        forbid_arguments: in_parameters,
        eval_in_function: in_function,
        in_function_context: in_function,
        class_field_context: false,
        home_context: direct_ctx.is_some_and(|allowed| allowed.has(Ctx::SUPER_PROPERTY)),
        super_call_context: direct_ctx.is_some_and(|allowed| allowed.has(Ctx::SUPER_CALL)),
        checking_globals: false,
        class_strict: false,
        class_naming: ClassNaming::Known,
        anonymous_function: dynamic_function,
        class_span: None,
        closing: rockjumper_syntax::ast::NodeId::NONE,
        replaced: rockjumper_syntax::ast::NodeId::NONE,
        named_by: None,
        initializer_pending: false,
        derived_pending: false,
        shells: None,
        module,
        meta: ModuleMeta::default(),
        requested: FxHashMap::default(),
        pending_exports: Vec::new(),
        reuse: FxHashMap::default(),
        repl,
        repl_redeclared: FxHashSet::default(),
    };
    let mut flags = CodeFlags::SCRIPT;
    if repl {
        flags.insert(CodeFlags::REPL);
    }
    // The engine's own script, as `twins.js`, is privileged at its top level too, as each of its
    // functions is (`function_code`), so no coverage, profile or stack shows it.
    if rockjumper_syntax::privileged_now() {
        flags.insert(CodeFlags::PRIVILEGED);
    }
    // A direct `eval` inherits its caller's strictness, which Annex B depends on.
    if strict || compiler.ast.is_strict() {
        flags.insert(CodeFlags::STRICT);
    }
    if eval_code {
        flags.insert(CodeFlags::EVAL);
    }
    // A module is strict whether or not it says so, and it is top-level code that nonetheless
    // declares into an environment of its own rather than onto the global object.
    if module {
        flags.insert(CodeFlags::MODULE);
        flags.insert(CodeFlags::STRICT);
    }
    if compiler.home_context {
        flags.insert(CodeFlags::HOME);
    }
    if compiler.super_call_context {
        flags.insert(CodeFlags::SUPER_CALL);
    }
    let mut top = FunctionCtx::new(name, source_id, flags);
    // A program that can `eval` gets a scope object for the eval's `let`, not its `var`.
    compiler
        .scopes
        .push(CompScope::new(compiler.assume_captured).with_eval(top_eval));
    let scope_placeholder = top.emit(Instr::Nop, Span::default());
    // Slot zero holds the completion value, so it has to be claimed before anything else.
    top.completion = Some(top.locals);
    top.locals += 1;
    // A module's `this` is `undefined`, and an arrow or an `eval` written in it reads it as the
    // binding it is (a script's is the global object, [`Instr::GetGlobalThis`]).
    if module {
        compiler.declare(&mut top, Atom::THIS, true, false, true);
        top.emit(Instr::PushUndefined, Span::default());
        compiler.emit_init(&mut top, Atom::THIS, Span::default());
    }
    compiler.compile_script_body(&mut top);
    if compiler.scopes[0].runtime {
        let own = std::mem::replace(&mut compiler.scopes[0], CompScope::function(false));
        let kind = if eval_code {
            crate::host::ScopeKind::Eval
        } else if module {
            crate::host::ScopeKind::Module
        } else {
            crate::host::ScopeKind::Script
        };
        let index = compiler.register_scope_names(&mut top, &own, kind);
        compiler.scopes[0] = own;
        // A module's environment is built by the linker rather than by the code, because the
        // imported bindings have to be in it before anything runs.
        if module {
            top.code.module_scope = index;
        } else {
            top.code.instrs[scope_placeholder as usize] = Instr::PushScope(index);
        }
    }
    // `export { f }` may be written above the declaration it names, so the slots of anything left
    // over are looked up now that every name is in.
    let pending = std::mem::take(&mut compiler.pending_exports);
    for (exported, local) in pending {
        let Some((info, _)) = compiler.resolve(&top, local) else {
            let message = format!(
                "`{}` is exported but never declared",
                compiler.name_text(local)
            );
            compiler.fail(message);
            continue;
        };
        let (name, local) = (compiler.name_text(exported), compiler.name_text(local));
        compiler.meta.local_exports.push(LocalExport {
            name,
            slot: info.slot,
            local,
        });
    }
    compiler.refuse_full(&top);
    if let Some(error) = compiler.error {
        return Err(error);
    }
    let meta = std::mem::take(&mut compiler.meta);
    let mut code = top.finish(engine.tiering());
    code.eval_ctx = direct_ctx;
    let code = engine.alloc_code(code);
    rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::COMPILE, clock);
    Ok((code, meta))
}

/// A function's body, compiled at its first call from what its stub kept.
///
/// Its text is read again.
///
/// # Errors
/// The first thing the compiler could not make sense of, which a parse did not catch.
pub(crate) fn compile_deferred(
    engine: &mut Engine,
    lazy: &Lazy,
    children: &[CodeId],
    inferred: crate::heap::string::StringId,
) -> Result<Code, CompileError> {
    let mut reuse: FxHashMap<(u32, u32), std::collections::VecDeque<CodeId>> = FxHashMap::default();
    for &child in children {
        reuse
            .entry(engine.codes.get(child).span)
            .or_default()
            .push_back(child);
    }
    let clock = rockjumper_syntax::stats::start();
    let program = &lazy.program;
    let snapshot = &lazy.snapshot;
    let text = program.text_of(engine, lazy.again.span);
    rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::TEXT, clock);
    let clock = rockjumper_syntax::stats::start();
    let parsed = rockjumper_syntax::parse_function_again(
        &text,
        &lazy.again,
        program.module,
        &program.skips,
        &mut engine.interner,
    );
    // A host's budget may give the second reading up where the first had more room.
    if parsed.errors.was_exhausted() {
        return Err(CompileError {
            message: "the compile outgrew the heap's budget".into(),
            overflow: false,
            exhausted: true,
        });
    }
    // A code cache can say where the text is and how it reads wrongly, which is refused here.
    if program.checks.is_some() && !parsed.errors.is_empty() {
        return Err(CompileError {
            message: "the code cache this function was read from does not match its text".into(),
            overflow: false,
            exhausted: false,
        });
    }
    // The text was read whole once already and found clean. Reading it again under the same grammar
    // parameters finds nothing new.
    debug_assert!(
        parsed.errors.is_empty(),
        "a function read again found {:?}",
        parsed.errors.reported()
    );
    let Some(rockjumper_syntax::ast::Node::Function(func)) = parsed.ast.get(parsed.ast.root())
    else {
        return Err(CompileError {
            message: "a function's text did not read as one again".into(),
            overflow: false,
            exhausted: false,
        });
    };
    rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::PARSE, clock);
    let clock = rockjumper_syntax::stats::start();
    let debugging = engine.debugging();
    let mut compiler = Compiler {
        debugging,
        mark_statements: debugging,
        engine,
        ast: &parsed.ast,
        program,
        infer: Vec::new(),
        members_infer: Vec::new(),
        enclosing: Atom::EMPTY,
        error: None,
        source: program.source,
        switch_depth: snapshot.switch_depth,
        class_depth: 0,
        outer_lexical: Vec::new(),
        current_captures: None,
        scopes: snapshot.scopes.iter().map(CompScope::copy).collect(),
        depth: snapshot.depth,
        _armed: rockjumper_syntax::ArmedFloor::when_unset(),
        floor: rockjumper_syntax::StackFloor::now(),
        limit: rockjumper_syntax::nesting_limit_here(),
        // Each of these is set again for the function from its record as it is entered.
        assume_captured: debugging,
        mapping_wanted: false,
        dynamic_names: program.eval_body_program,
        eval_dynamic: program.eval_body_program,
        eval_within: snapshot.eval_within,
        own_eval: false,
        eval_body_program: program.eval_body_program,
        eval_body: program.eval_body_program,
        // Top-level facts, which no function's body asks.
        script_top: false,
        eval_in_function: false,
        with_scopes: snapshot.with_scopes.to_vec(),
        forbid_arguments: snapshot.forbid_arguments,
        in_function_context: snapshot.in_function_context,
        class_field_context: snapshot.class_field_context,
        home_context: snapshot.home_context,
        super_call_context: snapshot.super_call_context,
        checking_globals: false,
        class_strict: snapshot.class_strict,
        class_naming: ClassNaming::Known,
        anonymous_function: snapshot.anonymous_function,
        class_span: snapshot.class_span,
        closing: rockjumper_syntax::ast::NodeId::NONE,
        replaced: rockjumper_syntax::ast::NodeId::NONE,
        named_by: None,
        initializer_pending: snapshot.initializer_pending,
        derived_pending: snapshot.derived_pending,
        shells: None,
        module: program.module,
        meta: ModuleMeta::default(),
        requested: FxHashMap::default(),
        pending_exports: Vec::new(),
        reuse,
        repl: false,
        repl_redeclared: FxHashSet::default(),
    };
    let code = compiler.function_code(func, inferred);
    rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::LAZY, clock);
    match compiler.error {
        Some(error) => Err(error),
        None => Ok(code),
    }
}

impl ProgramSource {
    /// The whole program's text, what the compilation cache compares programs by.
    pub(crate) fn whole_text<'p>(&'p self, engine: &mut Engine) -> std::borrow::Cow<'p, [u8]> {
        if let Some(bytes) = &self.bytes {
            return std::borrow::Cow::Borrowed(bytes);
        }
        // An ASCII string, kept as it is ([`Engine::keep_source`]).
        let (at, len) = engine
            .strings
            .narrow_bytes(self.source)
            .expect("a text kept as a string is narrow");
        // SAFETY: as `text_of`, the string is the program's text, which the program holds, and a
        // flat string's cell never moves nor is written again.
        std::borrow::Cow::Borrowed(unsafe { std::slice::from_raw_parts(at, len) })
    }

    /// The bytes of one piece of the program, never copied.
    pub(super) fn text_of<'p>(
        &'p self,
        engine: &mut Engine,
        span: Span,
    ) -> std::borrow::Cow<'p, [u8]> {
        let range = span.start as usize..span.end as usize;
        if let Some(bytes) = &self.bytes {
            return std::borrow::Cow::Borrowed(&bytes[range]);
        }
        // An ASCII string, kept as it is ([`Engine::keep_source`]), whose units are its bytes.
        let (at, len) = engine
            .strings
            .narrow_bytes(self.source)
            .expect("a text kept as a string is narrow");
        // SAFETY: the string is the program's text, which every body of the program holds, the one
        // being compiled among them, alive for as long as this is read, and a cell never moves, nor
        // is a flat string's text written again.
        let whole = unsafe { std::slice::from_raw_parts(at, len) };
        std::borrow::Cow::Borrowed(&whole[range])
    }
}

/// The bytecode of a script and every function in it, as `--print-bytecode` lists it.
///
/// Text a script cannot be is read as a module, which is what it is where it says `export`.
#[must_use]
pub fn listing(source: &str) -> String {
    let mut engine = Engine::new();
    let parsed = rockjumper_syntax::parse_script(source.as_bytes(), &mut engine.interner);
    if parsed.errors.reported().is_some() {
        return module_listing_in(&mut engine, source);
    }
    let compiled = compile_script_whole(&mut engine, parsed.ast, source.as_bytes());
    listed(&mut engine, compiled.ok(), String::new())
}

/// The bytecode of a script and every function in it, or why the text is no script.
#[must_use]
pub fn script_listing(source: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mut engine = Engine::new();
    let parsed = rockjumper_syntax::parse_script(source.as_bytes(), &mut engine.interner);
    if let Some(error) = parsed.errors.reported() {
        writeln!(out, "syntax error: {}", error.display(source.as_bytes()))
            .expect("a String takes every write");
        return out;
    }
    let compiled = compile_script_whole(&mut engine, parsed.ast, source.as_bytes());
    listed(&mut engine, compiled.ok(), out)
}

/// The bytecode of a module and every function in it.
#[must_use]
pub fn module_listing(source: &str) -> String {
    module_listing_in(&mut Engine::new(), source)
}

fn module_listing_in(engine: &mut Engine, source: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let module = rockjumper_syntax::parse_module(source.as_bytes(), &mut engine.interner);
    if let Some(error) = module.errors.reported() {
        writeln!(out, "syntax error: {}", error.display(source.as_bytes()))
            .expect("a String takes every write");
    }
    let compiled = compile_module(engine, module.ast, source.as_bytes()).map(|(code, _)| code);
    listed(engine, compiled.ok(), out)
}

fn listed(engine: &mut Engine, compiled: Option<CodeId>, mut out: String) -> String {
    use std::fmt::Write as _;
    let Some(code) = compiled else {
        out.push_str("this program did not compile\n");
        return out;
    };
    let mut seen = Vec::new();
    let mut queue = vec![code];
    while let Some(id) = queue.pop() {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let body = std::rc::Rc::clone(engine.codes.get(id));
        let name = engine.strings.to_rust_string(body.name);
        let name = if name.is_empty() {
            "<anonymous>".to_string()
        } else {
            name
        };
        writeln!(
            out,
            "--- {name}  ({} locals, {} deep)",
            body.locals, body.max_stack
        )
        .expect("a String takes every write");
        writeln!(
            out,
            "  entry {}, parameters to {}, hoisting to {}",
            body.entry, body.params_end, body.hoist_end
        )
        .expect("a String takes every write");
        for (at, instr) in body.instrs.iter().enumerate() {
            writeln!(
                out,
                "  {at:4}  {instr:?}  @{}",
                body.spans.get(at).unwrap_or(0)
            )
            .expect("a String takes every write");
        }
        for handler in &body.handlers {
            writeln!(out, "  handler {handler:?}").expect("a String takes every write");
        }
        for table in &body.switches {
            writeln!(out, "  switch {table:?}").expect("a String takes every write");
        }
        for constant in &body.constants {
            if let Constant::Function(nested) = constant {
                queue.push(*nested);
            }
        }
    }
    out
}

/// One function being compiled.
pub(super) struct FunctionCtx {
    pub(super) code: Code,
    /// Whether a closure must retain the scope it was created in.
    ///
    /// Parsed functions start optimiztic, and outer references or dynamic lookups clear it.
    pub(super) parent_scope_needed: std::cell::Cell<bool>,
    /// Where this function's scopes begin in the shared scope stack.
    pub(super) scope_base: usize,
    /// The innermost scope a `var` belongs in, above an expression parameter list's own.
    pub(super) var_scope: usize,
    /// How many frame slots have been handed out.
    pub(super) locals: u32,
    /// The current operand stack depth, for `max_stack` and unwinding.
    pub(super) depth: u32,
    /// The deepest it has been.
    pub(super) max_depth: u32,
    /// The loops and switches a `break` or `continue` could leave.
    pub(super) targets: Vec<Target>,
    /// The labels waiting for the loop they name.
    ///
    /// `outer: for (…)` must give the *loop's* target the label, not a target wrapped round it,
    /// otherwise `continue outer` would jump past the loop rather than round it.
    pub(super) pending_labels: Vec<Atom>,
    /// The `finally` blocks a jump out of here must run first, innermost last.
    ///
    /// Each exit gets its own copy of the block.
    pub(super) finalizers: Vec<Finalizer>,
    /// The disposal capabilities open here, innermost last, what a `using` declaration adds to.
    pub(super) resource_slots: Vec<u32>,
    /// Where a `finally` copy was emitted, and the outermost `try` it belongs to.
    ///
    /// A `try` does not guard its own `finally` copies.
    pub(super) finally_copies: Vec<(usize, Pc, Pc)>,
    /// Where a script keeps its completion value, its last expression statement's.
    pub(super) completion: Option<u32>,
    /// Where the code relies on a tracked depth, checked when the body ends.
    pub(super) relied: Vec<(Pc, u32)>,
    /// Where every jump is, for the fusion pass.
    pub(super) jumps: Vec<Pc>,
    /// Where the statement begun last starts, until its first instruction is emitted.
    ///
    /// V8 records a statement's position for the first bytecode the statement emits, and
    /// a name's own position only where something was emitted before, so a missing name a
    /// `return` loads first is reported at the `return`, as [`FunctionCtx::emit`] places it.
    pub(super) statement_at: Option<u32>,
    /// The last position anything asked for ([`FunctionCtx::here`]).
    pub(super) landed: std::cell::Cell<Pc>,
    /// Whether the body hit [`FunctionCtx::MAX_INSTRUCTIONS`], refused when finished.
    pub(super) full: bool,
    /// Whether instructions are folded as they are emitted, not under `ROCKJUMPER_BYTECODE_FUSION=0`.
    pub(super) fold: bool,
    /// Whether a `Call(2)` or a `Call(3)` followed a `GetArguments`, for the pass
    /// ([`fuse::fuse`]).
    pub(super) arguments_call: bool,
    /// Where a declaration's pattern value was written, where its iteration is placed.
    pub(super) initializer_at: Option<u32>,
    /// The parameter names, which annex B's block-level function declaration must not shadow.
    ///
    /// Empty for a script and for the body of an `eval`, which have no parameters, and where a
    /// caller's parameter of the same name is deliberately *not* a reason to skip.
    pub(super) param_names: Vec<Atom>,
    /// The same names as a set past a handful, asked by each declaration of the body, a search of
    /// a long list being the product of the two counts ([`FunctionCtx::has_param`]).
    pub(super) param_set: FxHashSet<Atom>,
    /// The block functions that also write to a same-named `var`, Annex B.3.3, by node.
    pub(super) annex_b: FxHashSet<rockjumper_syntax::ast::NodeId>,
    /// Whether its function declarations may be fixed ([`BindingInfo::fixed`]).
    pub(super) fixable: bool,
    /// Whether its parameters are mapped onto its `arguments` and the program writes none of them
    /// by name, so the caller's words are the object's elements until something makes it.
    pub(super) mapped_unwritten: bool,
    /// The reads of fixed bindings it made, by position (`Code::fixed_reads`).
    pub(super) fixed_reads: Vec<(Pc, u16, u32)>,
    /// The reads of settled parameters it made, by position (`Code::settled_reads`).
    pub(super) settled_reads: Vec<(Pc, u16, u32)>,
}

impl FunctionCtx {
    /// Whether its frame can stop and outlive the turn, a generator's or an async function's.
    pub(super) fn suspends(&self) -> bool {
        self.code.flags.contains(CodeFlags::GENERATOR) || self.code.flags.contains(CodeFlags::ASYNC)
    }
}

/// A scope, as the compiler sees it.
pub(super) struct CompScope {
    /// The names it declares.
    pub(super) bindings: FxHashMap<Atom, BindingInfo>,
    /// Whether it needs a scope object at run time, because something in it is captured.
    pub(super) runtime: bool,
    /// How many slots that scope object needs.
    pub(super) runtime_size: u32,
    /// Whether it is a function's or a script's own scope rather than a block's.
    pub(super) variable_environment: bool,
    /// Where the `PushScope` opening it was emitted, so its size is written at the end.
    pub(super) opened_at: Option<Pc>,
    /// Whether a direct `eval` can declare into this scope ([`Compiler::shadowable`]).
    pub(super) eval_here: bool,
    /// Whether it is a `catch` clause's, as a debugger names it.
    pub(super) catch: bool,
    /// How many scopes below it need a scope object, kept once asked
    /// ([`Compiler::runtime_scope_depth`]).
    pub(super) below: std::cell::Cell<Option<u32>>,
}

impl CompScope {
    pub(super) fn new(runtime: bool) -> Self {
        Self {
            bindings: FxHashMap::default(),
            runtime,
            runtime_size: 0,
            variable_environment: false,
            opened_at: None,
            eval_here: false,
            catch: false,
            below: std::cell::Cell::new(None),
        }
    }

    /// A function's outermost scope.
    ///
    /// Which scopes those are is recorded by each [`FunctionCtx`]'s `scope_base` rather than by a
    /// flag here, because the resolver needs the *index* to know when it has crossed one.
    pub(super) fn function(runtime: bool) -> Self {
        Self {
            variable_environment: true,
            ..Self::new(runtime)
        }
    }

    /// A copy, for a compile that starts from a snapshot.
    pub(super) fn copy(&self) -> Self {
        Self {
            bindings: self.bindings.clone(),
            ..self.shell()
        }
    }

    /// Whether two scopes are the same shell, everything but bindings.
    pub(super) fn same_shell(&self, other: &Self) -> bool {
        self.runtime == other.runtime
            && self.runtime_size == other.runtime_size
            && self.variable_environment == other.variable_environment
            && self.opened_at == other.opened_at
            && self.eval_here == other.eval_here
            && self.catch == other.catch
    }

    /// The same kind of scope with no bindings.
    pub(super) fn shell(&self) -> Self {
        Self {
            bindings: FxHashMap::default(),
            runtime: self.runtime,
            runtime_size: self.runtime_size,
            variable_environment: self.variable_environment,
            opened_at: self.opened_at,
            eval_here: self.eval_here,
            catch: self.catch,
            below: std::cell::Cell::new(None),
        }
    }

    /// The same scope, as an `eval`-holding function's variable environment.
    pub(super) fn with_eval(mut self, eval: bool) -> Self {
        self.eval_here = eval;
        self
    }
}

/// An open disposal region, from where it began to where it is closed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Disposal {
    /// The frame slot holding the capability.
    pub(super) slot: u32,
    /// Which handler covers the guarded body.
    pub(super) guard: u32,
    /// Where that body begins.
    pub(super) start: Pc,
    /// How deep the operand stack was when it opened.
    pub(super) stack_depth: u32,
}

/// Something a jump out of a block must run on its way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Finalizer {
    pub(super) kind: Finally,
    /// How many compile-time scopes were open where it was written.
    pub(super) scopes: usize,
    /// How deep the operand stack was where it was written.
    pub(super) depth: u32,
}

/// What a [`Finalizer`] runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Finally {
    /// A `finally` block, by the node that holds it, and the range coverage counts its runs in.
    Block(rockjumper_syntax::ast::NodeId, Span),
    /// The disposal of a block's `using` declarations, by the slot holding the capability.
    Dispose {
        /// The frame slot the capability is in.
        slot: u32,
        /// Whether the block had an `await using` in it, so the disposal waits.
        waiting: bool,
        /// How many runtime scopes were open where the region began.
        scope_depth: u32,
    },
}

/// Where one name lives, and what may be done to it.
#[derive(Clone, Copy, Debug)]
pub(super) struct BindingInfo {
    /// A frame slot, or an index into the scope object.
    pub(super) slot: u32,
    /// Whether it is in the scope object rather than a frame slot.
    pub(super) captured: bool,
    /// Whether assigning to it is an error.
    pub(super) constant: bool,
    /// Whether reading it before its declaration has run is an error.
    pub(super) dead_zone: bool,
    /// Whether the declaration ending this dead zone has already been emitted.
    ///
    /// Set by [`Compiler::emit_init`], and never inside a `switch` body.
    pub(super) initialized: bool,
    /// Whether an assignment to it fails quietly outside strict mode.
    pub(super) soft: bool,
    /// Whether it is a lexical declaration a direct `eval`'s `var` may not shadow.
    pub(super) lexical: bool,
    /// Whether a module imports it, read by [`Instr::GetImport`].
    pub(super) import: bool,
    /// Whether it only ever holds one body's closure, a never-written function declaration.
    pub(super) fixed: bool,
    /// Whether it is a plain parameter nothing writes, set before any closure can read it.
    ///
    /// Its function's `arguments` is not mapped onto it and no `eval` reaches it, so a closure's
    /// scope holds what the call passed for as long as the closure lives (`Code::settled_reads`).
    pub(super) settled: bool,
    /// Whether it is a class's private method or accessor, which a write refuses.
    pub(super) private_method: bool,
}

/// Somewhere a `break` or a `continue` can go.
pub(super) struct Target {
    /// The label it answers to, or [`Atom::EMPTY`] for the unlabelled case.
    pub(super) label: Atom,
    /// The other labels of the same loop, `a: b: for (…)`.
    pub(super) aliases: Vec<Atom>,
    /// Whether `continue` may target it.
    pub(super) is_loop: bool,
    /// Jumps to patch when the end is known.
    pub(super) breaks: Vec<Pc>,
    /// Jumps to patch when the continuation point is known.
    pub(super) continues: Vec<Pc>,
    /// How many scopes were open when it started.
    pub(super) scope_depth: usize,
    /// How many `finally` blocks were open, so a jump out knows which ones it passes.
    pub(super) finalizer_depth: usize,
    /// How deep the operand stack was when it started.
    pub(super) depth: u32,
    /// What this target left on the operand stack, and what leaving it early owes.
    pub(super) holds: Held,
}

/// What a loop keeps on the operand stack while it runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// Nothing, an ordinary loop, a labeled block.
    Nothing,
    /// A `switch`'s discriminant, popped by a jump out.
    Discriminant,
    /// A name list and a cursor.
    Names,
    /// An iterator, its `next` and a done flag.
    Iterator,
    /// The same, for a `for await`, whose close has to be waited for.
    AsyncIterator,
}

/// How many captured bindings one scope may hold, as many as other engines take at least.
///
/// A test build keeps a lower one, so its test of the refusal fits in a test's memory.
pub(super) const MOST_SCOPE_SLOTS: u32 = if cfg!(test) { 1 << 17 } else { 1 << 23 };

/// d8 compiles 51 million statements `x++;` in one function, six instructions each here.
const _: () = assert!(
    cfg!(test) || FunctionCtx::MAX_INSTRUCTIONS >= 307_000_000,
    "a function d8 compiles would be refused as too large"
);

impl FunctionCtx {
    /// Whether one of the parameters is named `name`, of the set past a handful.
    pub(super) fn has_param(&self, name: Atom) -> bool {
        if self.param_set.is_empty() {
            self.param_names.contains(&name)
        } else {
            self.param_set.contains(&name)
        }
    }

    /// Whether `instr` loads a name it may find missing or in its dead zone, a `ReferenceError`.
    fn loads_a_name(instr: Instr) -> bool {
        matches!(
            instr,
            Instr::GetGlobal(_)
                | Instr::GetGlobalForCall(_)
                | Instr::GetGlobalPropForCall { .. }
                | Instr::GetName(_)
                | Instr::GetNameForCall(_)
                | Instr::GetNameOrArguments(_)
                | Instr::GetLocalChecked(_)
                | Instr::GetVarChecked { .. }
                | Instr::GetVarForCallLocalChecked { .. }
        )
    }

    /// Notes that a statement begins at `start`, for its first instruction ([`Self::emit`]).
    pub(super) fn begin_statement(&mut self, start: u32) {
        self.statement_at = Some(start);
    }

    /// Forgets a statement position nothing took, so it never reaches a later statement.
    pub(super) fn end_statement(&mut self) {
        self.statement_at = None;
    }

    pub(super) fn new(
        name: crate::heap::string::StringId,
        source: crate::heap::string::StringId,
        flags: CodeFlags,
    ) -> Self {
        let mut code = Code::new(name, source);
        code.flags = flags;
        Self {
            code,
            parent_scope_needed: std::cell::Cell::new(true),
            scope_base: 0,
            var_scope: 0,
            locals: 0,
            depth: 0,
            max_depth: 0,
            targets: Vec::new(),
            pending_labels: Vec::new(),
            finalizers: Vec::new(),
            resource_slots: Vec::new(),
            finally_copies: Vec::new(),
            completion: None,
            relied: Vec::new(),
            jumps: Vec::new(),
            statement_at: None,
            landed: std::cell::Cell::new(0),
            full: false,
            fold: fuse::enabled(),
            arguments_call: false,
            initializer_at: None,
            param_names: Vec::new(),
            param_set: FxHashSet::default(),
            annex_b: FxHashSet::default(),
            fixable: false,
            mapped_unwritten: false,
            fixed_reads: Vec::new(),
            settled_reads: Vec::new(),
        }
    }

    /// Checks the depths this body relies on against its instructions.
    pub(super) fn check_depths(&mut self) {
        if cfg!(debug_assertions)
            && let Some(at) = crate::bytecode::verify::depths(&self.code)
                .and_then(|depths| crate::bytecode::verify::past_reserve(&self.code, &depths))
        {
            panic!(
                "the stack passes the {} slots the body reserves at {at}",
                self.code.max_stack
            );
        }
        if self.relied.is_empty() && self.code.handlers.is_empty() {
            return;
        }
        let Some(depths) = crate::bytecode::verify::depths(&self.code) else {
            return;
        };
        let at_most = |at: Pc| depths.get(at as usize).copied().flatten();
        for &(at, tracked) in &self.relied {
            if let Some(real) = at_most(at) {
                assert!(
                    real == tracked,
                    "the compiler tracked the stack as {tracked} deep at {at}, where its code has it {real}"
                );
            }
        }
        self.trim_handlers(&depths);
        if cfg!(debug_assertions) {
            for handler in &self.code.handlers {
                for at in handler.start..handler.end {
                    if let Some(real) = at_most(at) {
                        assert!(
                            real >= handler.stack_depth,
                            "a handler cuts the stack back to {} over {at}, where it is {real}",
                            handler.stack_depth
                        );
                    }
                }
            }
        }
    }

    /// Cuts each handler's region where the stack is shallower than its depth ([`trimmed`]).
    pub(super) fn trim_handlers(&mut self, depths: &[Option<u32>]) {
        if let Some(handlers) = trimmed(&self.code.handlers, depths) {
            self.code.handlers = handlers;
        }
    }

    /// The body, done. `tierable` is whether either tier takes bodies at all (`Engine::tiering`).
    pub(super) fn finish(mut self, tierable: bool) -> Code {
        if !self.parent_scope_needed.get() {
            self.code.flags.insert(CodeFlags::INDEPENDENT_SCOPE);
        }
        if self.code.flags.contains(CodeFlags::ASYNC)
            && !self.code.flags.contains(CodeFlags::GENERATOR)
            && !self.code.instrs.contains(&Instr::Await)
        {
            self.code.flags.insert(CodeFlags::NEVER_AWAITS);
        }
        // A `Nop` still at the top is an unneeded placeholder, so the frame skips it.
        self.code.entry = if self.code.hoist_end != 0 {
            self.code.hoist_end
        } else {
            Pc::from(self.code.instrs.first() == Some(&Instr::Nop))
        };
        self.code.locals = self.locals;
        self.code.max_stack = self.max_depth + 8;
        if self.code.flags.contains(CodeFlags::GENERATOR)
            || self.code.flags.contains(CodeFlags::ASYNC)
        {
            self.code.suspend_stack = crate::bytecode::verify::suspend_stack(&self.code);
        }
        // Kept for the body's life, the room its growth left is not.
        self.code.constants.shrink_to_fit();
        // Instructions were folded as emitted, the one remaining fold left to the pass.
        self.check_depths();
        if self.arguments_call {
            fuse::fuse(&mut self.code, &self.jumps, self.mapped_unwritten);
        }
        // Kept only where the instruction is still the read noted there, the pass above moves
        // instructions, and a fold may take a read into the instruction before it.
        if !self.arguments_call {
            let reads = |instr: Instr, (depth, index): (u16, u32)| match instr {
                Instr::GetVar {
                    depth: at_depth,
                    index: at_index,
                }
                | Instr::GetVarForCall {
                    depth: at_depth,
                    index: at_index,
                } => (at_depth, at_index) == (depth, index),
                Instr::GetVarForCallLocal {
                    depth: at_depth,
                    index: at_index,
                    ..
                }
                | Instr::GetVarForCallLocalChecked {
                    depth: at_depth,
                    index: at_index,
                    ..
                } => (at_depth, u32::from(at_index)) == (depth, index),
                _ => false,
            };
            let code = &self.code;
            let still = |&(at, depth, index): &(Pc, u16, u32)| {
                code.instrs
                    .get(at as usize)
                    .is_some_and(|&instr| reads(instr, (depth, index)))
            };
            let kept: Vec<_> = std::mem::take(&mut self.fixed_reads)
                .into_iter()
                .filter(still)
                .collect();
            let settled: Vec<_> = std::mem::take(&mut self.settled_reads)
                .into_iter()
                .filter(still)
                .collect();
            self.code.fixed_reads = kept.into_boxed_slice();
            self.code.settled_reads = settled.into_boxed_slice();
        }
        // One call-feedback slot per call, sized after fusion.
        self.code.fit_call_sites();
        // After fusion, the body gains its terminator and every position is checked once.
        self.code.seal();
        self.code.tierable.set(tierable);
        self.code
    }

    /// The most instructions one function may have.
    ///
    /// Above what d8 compiles in one function, so memory runs out first. It stops a compiler bug
    /// that emits in a loop. A test build keeps a lower one, so its tests of the refusal fit in a
    /// test's memory.
    pub(super) const MAX_INSTRUCTIONS: usize = if cfg!(test) { 1 << 22 } else { 1 << 29 };

    /// Emits an instruction and returns where it went.
    pub(super) fn emit(&mut self, instr: Instr, span: Span) -> Pc {
        // These operations may find bindings that static resolution never saw. Ordinary calls do
        // not inspect their caller's environment. Direct eval and with explicitly do.
        if matches!(
            instr,
            Instr::GetName(_)
                | Instr::GetNameForCall(_)
                | Instr::GetNameOrArguments(_)
                | Instr::GetNameRef(_)
                | Instr::ResolveName(_)
                | Instr::TypeOfName(_)
                | Instr::SetName(_)
                | Instr::SetNameOrArguments(_)
                | Instr::SetNameRef(_)
                | Instr::DeleteName(_)
                | Instr::PushWith
                | Instr::DirectEval(_)
                | Instr::DirectEvalSpread(_)
                | Instr::GetImplicit(_)
                | Instr::BindThisImplicit
        ) {
            self.parent_scope_needed.set(true);
        }
        if self.code.instrs.len() >= Self::MAX_INSTRUCTIONS {
            // Emitting nothing is safe, since the program is refused when the body ends.
            self.full = true;
            return self.code.instrs.len().saturating_sub(1) as Pc;
        }
        let at = self.code.instrs.len() as Pc;
        self.code.instrs.push(instr);
        // A statement's first instruction stands at the statement where it loads a name that may
        // be missing, the one place its position is ever seen.
        let start = match self.statement_at.take() {
            Some(start) if Self::loads_a_name(instr) => start,
            _ => span.start,
        };
        self.code.spans.building().push(start);
        if fuse::is_jump(instr) {
            self.jumps.push(at);
        }
        self.track(instr);
        if self.fold && fuse::ends_a_fold(instr) {
            let landed = self.landed.get();
            if matches!(instr, Instr::Call(2 | 3))
                && at > landed
                && at > 0
                && self.code.instrs[at as usize - 1] == Instr::GetArguments
            {
                self.arguments_call = true;
            }
            fuse::fold_tail(&mut self.code, landed);
            return self.code.instrs.len() as Pc - 1;
        }
        at
    }

    /// Keeps the operand stack depth in step with what was emitted.
    ///
    /// The handler table records how deep the stack was when a `try` began, and an unwind to the
    /// wrong depth corrupts the frame below it.
    pub(super) fn track(&mut self, instr: Instr) {
        let change: i32 = match instr {
            Instr::PushUndefined
            | Instr::PushNull
            | Instr::PushTrue
            | Instr::PushFalse
            | Instr::PushEmpty
            | Instr::PushInt(_)
            | Instr::PushConst(_)
            | Instr::PushIntrinsic(_)
            | Instr::GetLocal(_)
            | Instr::GetLocalChecked(_)
            | Instr::GetVar { .. }
            | Instr::GetVarChecked { .. }
            | Instr::GetImport { .. }
            | Instr::GetGlobal(_)
            | Instr::GetGlobalOrUndefined(_)
            | Instr::NewObject
            | Instr::NewObjectConst(_)
            | Instr::NewArray(_)
            | Instr::NewArrayConst(_)
            | Instr::Dup
            | Instr::DupSecond
            | Instr::Peek(_)
            | Instr::GetThis
            | Instr::GetNewTarget
            | Instr::GetHome
            | Instr::GetGlobalThis
            | Instr::GetImplicit(_)
            | Instr::GetArguments
            | Instr::GetCallee
            | Instr::Closure(_)
            | Instr::AddLocals { .. }
            | Instr::SubLocals { .. }
            | Instr::MulLocals { .. }
            | Instr::AddLocalNumber { .. }
            | Instr::SubLocalNumber { .. }
            | Instr::MulLocalNumber { .. }
            | Instr::MakeClass(_) => 1,

            Instr::Pop
            | Instr::SetArguments
            | Instr::SetNameOrArguments(_)
            | Instr::SetLocal(_)
            | Instr::InitLocal(_)
            | Instr::SetLocalConst(_)
            | Instr::SetVar { .. }
            | Instr::InitVar { .. }
            | Instr::SetGlobal(_)
            | Instr::Throw
            | Instr::Return
            | Instr::JumpIfTrue(_)
            | Instr::JumpIfFalse(_)
            | Instr::Add
            | Instr::Sub
            | Instr::Mul
            | Instr::Div
            | Instr::Rem
            | Instr::Pow
            | Instr::BitAnd
            | Instr::BitOr
            | Instr::BitXor
            | Instr::Shl
            | Instr::Shr
            | Instr::UShr
            | Instr::LooseEq
            | Instr::LooseNe
            | Instr::StrictEq
            | Instr::StrictNe
            | Instr::Lt
            | Instr::Le
            | Instr::Gt
            | Instr::Ge
            | Instr::In
            | Instr::InstanceOf
            | Instr::GetElem
            | Instr::AppendElem
            | Instr::AppendSpread
            | Instr::ObjectSpread
            | Instr::DefineProp(_)
            | Instr::InitProp { .. }
            | Instr::DefineGetter(_)
            | Instr::DefineSetter(_)
            | Instr::SetProto => -1,

            // Names the function on top *and leaves it there*, which is the whole point, it is
            // emitted between building a value and doing something else with it.
            Instr::SetFunctionName(_)
            | Instr::NameLikeCallee
            | Instr::InferClassName(_)
            | Instr::AddLocal { .. }
            | Instr::SubLocal { .. }
            | Instr::MulLocal { .. }
            | Instr::RequireCoercible => 0,

            // Pops the closure it defines.
            Instr::DeclareGlobalFunction(_) => -1,
            // Pops on the path that falls through and keeps the value on the path that jumps. The
            // fall-through is the one the following instructions are compiled against.
            Instr::JumpIfTrueElsePop(_)
            | Instr::JumpIfFalseElsePop(_)
            | Instr::JumpIfNullishElsePop(_) => -1,
            Instr::GetName(_) | Instr::TypeOfName(_) | Instr::GetPropForCall(_) => 1,
            // The value and the receiver it is called on.
            Instr::GetNameForCall(_) => 2,
            Instr::PushWith => -1,
            Instr::SetName(_) => -1,
            Instr::DeleteName(_) => 1,
            Instr::DeclareEvalFunction(_) | Instr::SetEvalVar(_) => -1,
            Instr::PopN(n) => -(n as i32),
            Instr::AppendValues(n) => -(n as i32),
            Instr::SetProp(_) => -1,
            Instr::SetLocalChecked(_) | Instr::SetVarChecked { .. } => -1,
            Instr::SetElem => -2,
            Instr::DefineComputed => -2,
            Instr::DefineComputedGetter | Instr::DefineComputedSetter => -2,
            Instr::JumpIfStrictEq(_) | Instr::JumpIfNotStrictEq(_) => -2,
            Instr::Call(argc) => -(argc as i32) - 1,
            Instr::CallArguments => -2,
            Instr::ReflectArguments => -3,
            Instr::New(argc) => -(argc as i32),
            // The parent, the arguments and the new target go. The function under them stays, and
            // the object made goes on it.
            Instr::SuperCall(argc) => -(argc as i32) - 1,
            Instr::GetSuperConstructor => 1,
            Instr::InitializeInstance => -1,
            // The callee and its receiver are beneath the arguments, as for an ordinary call.
            Instr::DirectEval(operand) => -((operand & !Instr::EVAL_STRICT) as i32) - 1,
            Instr::DirectEvalSpread(_) => -2,
            Instr::CallSpread => -2,
            Instr::NewSpread => -1,
            Instr::SuperCallSpread => -2,
            Instr::GetIterator(_) => 2,
            Instr::RestArgs(_) | Instr::GetArg(_) => 1,
            Instr::MakeClassPair => 0,
            Instr::DefineMethod(_) => -2,
            Instr::IteratorRest => 1,
            Instr::ObjectRest => -1,
            Instr::Rot3Down | Instr::SetHome(_) | Instr::ResumeCheck(_) | Instr::GeneratorStart => {
                0
            }
            // A suspension leaves the depth unchanged, since the frame is saved whole.
            Instr::Yield | Instr::Await => 0,
            Instr::DefineField(_) | Instr::DeferStatic(_) | Instr::DefinePrivate(_) => -2,
            Instr::SetInitializer => -1,
            Instr::GetInitializer | Instr::FieldKey(_) => 1,
            Instr::RunStatics(_) => 0,
            Instr::NewPrivateName(_) => 1,
            Instr::GetPrivate(_) | Instr::HasPrivate(_) => -1,
            Instr::SetPrivate(_) => -2,
            Instr::NewRegExp(_) | Instr::TemplateObject(_) => 1,
            Instr::NameFromKey(_) => 0,
            Instr::GetNameOrArguments(_) => 1,
            Instr::GetLocalProp { .. } | Instr::GetLocalElem { .. } | Instr::GetVarProp { .. } => 1,
            Instr::GetLocalPropForCall { .. } | Instr::GetGlobalPropForCall { .. } => 2,
            // The load and the receiver a plain call wants after it.
            Instr::GetLocalForCall(_)
            | Instr::GetGlobalForCall(_)
            | Instr::GetVarForCall { .. } => 2,
            Instr::ClearLocal(_) | Instr::ClearLocals { .. } => 0,
            Instr::IntLocal { .. } | Instr::IntLocalChecked { .. } => 2,
            Instr::StrictEqIntLocal { .. } | Instr::StrictEqIntLocalChecked { .. } => 1,
            Instr::GetVarForCallLocal { .. } | Instr::GetVarForCallLocalChecked { .. } => 3,
            Instr::IntLocalProp { .. } => 2,
            Instr::Concat(count) => 1 - i32::try_from(count).unwrap_or(1),
            Instr::AddLocalProp { .. }
            | Instr::SubLocalProp { .. }
            | Instr::MulLocalProp { .. } => 0,
            Instr::AddLocalsProp { .. }
            | Instr::SubLocalsProp { .. }
            | Instr::MulLocalsProp { .. } => 1,
            Instr::AddMulLocals { .. } | Instr::SubMulLocals { .. } => 0,
            Instr::GetLocalPropKeep { .. } => 2,
            Instr::StepLocal { .. } | Instr::StepGlobal { .. } => 0,
            // Hands back the old value.
            Instr::PostStepLocal { .. } => 1,
            Instr::GetNameRef(_) => 3,
            Instr::ResolveName(_) => 2,
            Instr::CheckResolvable(_) => 1,
            Instr::NewDisposal(_) | Instr::AddDisposable { .. } | Instr::DisposeNormal(_) => 0,
            Instr::DisposeThrow(_) => -1,
            Instr::DisposeSeed(_) | Instr::DisposeFail(_) => -1,
            Instr::DisposeStep(_) => 2,
            Instr::DisposeFinish(_) | Instr::DisposeRethrow(_) => 0,
            Instr::JumpIfLt(_) | Instr::JumpIfLe(_) | Instr::JumpIfGt(_) | Instr::JumpIfGe(_) => -2,
            Instr::JumpIfNotLt(_)
            | Instr::JumpIfNotLe(_)
            | Instr::JumpIfNotGt(_)
            | Instr::JumpIfNotGe(_) => -2,
            Instr::SetPropDrop(_) => -2,
            Instr::AddIntoProp(_) | Instr::SubIntoProp(_) | Instr::MulIntoProp(_) => -3,
            Instr::SetElemDrop => -3,
            Instr::SetGlobalChecked(_) => -1,
            Instr::SetNameRef(_) => -2,
            Instr::GetAsyncIterator(_) => 2,
            Instr::ImportCall { argc, .. } => -i32::from(argc) + 1,
            Instr::ImportMeta => 1,
            Instr::IteratorNext(_) => 1,
            Instr::IteratorNextRaw => 1,
            Instr::IteratorSkip => 0,
            // The fall-through path leaves the value, the jump the triple.
            Instr::IteratorStep(_) => 0,
            Instr::IteratorClose => -3,
            Instr::IteratorCloseThrow => -4,
            // Takes the triple off and leaves what `return` gave back. The path that jumps leaves
            // nothing, which is where `AsyncCloseCheck` puts the other one too.
            Instr::AsyncCloseBegin(_) | Instr::AsyncCloseQuiet(_) => -2,
            Instr::AsyncCloseCheck => -1,
            Instr::ResumeIgnore => 0,
            Instr::DelegateCall(_) => 2,
            Instr::DelegateResult(_) => 0,
            Instr::DelegateResume(_) => -1,
            // Takes the object off and leaves the name list *and* the cursor, which is two.
            Instr::ForInStart => 2,
            Instr::ForInNext(_) => 1,
            Instr::DeleteElem => -1,
            // Each of them has `this` under the base, as the receiver.
            Instr::GetPropSuper(_) => -1,
            Instr::GetElemSuper => -2,
            Instr::SetPropSuper(_) => -2,
            Instr::SetElemSuper => -3,
            _ => 0,
        };
        // A jump that pops on one path and not the other is counted as popping. The peak is what
        // `max_stack` needs and the other path only ever uses less.
        let next = self.depth as i32 + change;
        self.depth = next.max(0) as u32;
        self.max_depth = self.max_depth.max(self.depth);
    }

    /// Emits a jump with a placeholder target, to be filled in by [`FunctionCtx::patch`].
    pub(super) fn emit_jump(&mut self, make: fn(Pc) -> Instr, span: Span) -> Pc {
        self.emit(make(Pc::MAX), span)
    }

    /// Points a previously emitted jump at the current position.
    pub(super) fn patch(&mut self, at: Pc) {
        let here = self.here();
        self.patch_to(at, here);
    }

    /// Points a jump at a given position.
    pub(super) fn patch_to(&mut self, at: Pc, target: Pc) {
        let instr = &mut self.code.instrs[at as usize];
        match instr {
            Instr::ResumeCheck(slot)
            | Instr::Jump(slot)
            | Instr::JumpIfTrue(slot)
            | Instr::JumpIfFalse(slot)
            | Instr::JumpIfTrueElsePop(slot)
            | Instr::JumpIfFalseElsePop(slot)
            | Instr::JumpIfNullishElsePop(slot)
            | Instr::JumpIfNullish(slot)
            | Instr::JumpIfStrictEq(slot)
            | Instr::JumpIfNotStrictEq(slot)
            | Instr::IteratorNext(slot)
            | Instr::IteratorStep(slot)
            | Instr::AsyncCloseBegin(slot)
            | Instr::AsyncCloseQuiet(slot)
            | Instr::DelegateResult(slot)
            | Instr::ForInNext(slot)
            | Instr::JumpIfLt(slot)
            | Instr::JumpIfLe(slot)
            | Instr::JumpIfGt(slot)
            | Instr::JumpIfGe(slot)
            | Instr::JumpIfNotLt(slot)
            | Instr::JumpIfNotLe(slot)
            | Instr::JumpIfNotGt(slot)
            | Instr::JumpIfNotGe(slot) => *slot = target,
            // A full body's emits answer its last instruction, whatever that is, refused anyway.
            _ if self.full => {}
            other => panic!("tried to patch a {other:?}, which is not a jump"),
        }
    }

    /// Where the next instruction goes, a position nothing is folded away from.
    pub(super) fn here(&self) -> Pc {
        let here = self.code.instrs.len() as Pc;
        self.landed.set(here);
        here
    }

    /// Adds a constant and returns its index.
    pub(super) fn constant(&mut self, constant: Constant) -> u32 {
        // A nested body may pass an outer binding through, so the dependency is kept.
        if matches!(constant, Constant::Function(_)) {
            self.parent_scope_needed.set(true);
        }
        self.code.constants.push(constant);
        self.code.constants.len() as u32 - 1
    }
}

/// Where a class being built gets a name it does not write itself (`Compiler::class_naming`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in super::super) enum ClassNaming {
    /// From a name known as it is compiled, or none.
    Known,
    /// From the property key under the class on the stack.
    FromKey,
    /// As the running field initializer is named.
    LikeCallee,
}

pub(super) struct Compiler<'a> {
    /// Whether a debugger is attached, asked once at the start.
    pub(super) debugging: bool,
    /// Whether the statements being compiled now get a debugger marker.
    pub(super) mark_statements: bool,
    /// How many `switch` bodies are open. See [`BindingInfo::initialized`].
    pub(super) switch_depth: u32,
    /// How many class bodies are open, all strict code ([`Instr::EVAL_STRICT`]).
    pub(super) class_depth: u32,
    /// For the body of a direct `eval`, the names lexically bound around it ([`Program`]).
    pub(super) outer_lexical: Vec<Atom>,
    pub(super) engine: &'a mut Engine,
    pub(super) ast: &'a Ast,
    /// The program all of this is read from.
    pub(super) program: &'a std::rc::Rc<ProgramSource>,
    /// What names an anonymous function written here, as V8's inferrer stacks it.
    pub(super) infer: Vec<Inferred>,
    /// The stack where the class being compiled is written, which names its computed members.
    pub(super) members_infer: Vec<Inferred>,
    /// The function being compiled, by name, for a `this.x = function` in a constructor.
    pub(super) enclosing: Atom,
    /// The first thing that went wrong.
    pub(super) error: Option<CompileError>,
    /// The whole source, for `Function.prototype.toString` and default class constructors.
    pub(super) source: crate::heap::string::StringId,
    /// The names the function being compiled has to put in a scope object.
    pub(super) current_captures: Option<&'a [Atom]>,
    /// Every scope open at this point, across every enclosing function, innermost last.
    pub(super) scopes: Vec<CompScope>,
    /// Whether every binding declared here should be assumed captured.
    pub(super) assume_captured: bool,
    /// Whether the function being compiled needs its parameters kept in step with `arguments`.
    pub(super) mapping_wanted: bool,
    /// Whether an unresolved name is looked up at run time, not on the global.
    pub(super) dynamic_names: bool,
    /// Whether a direct `eval` can reach here, which [`Self::shadowable`] asks.
    pub(super) eval_dynamic: bool,
    /// Whether a direct `eval` or `with` is written in this function or one around it.
    pub(super) eval_within: bool,
    /// Whether this function holds a direct `eval` or `with` itself.
    pub(super) own_eval: bool,
    /// Whether the whole program is a direct `eval`'s body, resolved nowhere statically.
    pub(super) eval_body_program: bool,
    /// Whether this code is a direct `eval`'s body, whose `var`s are its caller's.
    pub(super) eval_body: bool,
    /// Whether this is a real script, whose top-level `let` belongs to the realm.
    pub(super) script_top: bool,
    /// For each open `with`, where its scope begins on the scope stack.
    pub(super) with_scopes: Vec<usize>,
    /// Whether declaring `arguments` here is an error.
    ///
    /// The class currently being emitted, whose text is its constructor's `toString`.
    pub(super) class_span: Option<Span>,
    /// The statement about to be compiled that ends its list, which has no continuation of its
    /// own ([`Compiler::continuation`]).
    pub(super) closing: rockjumper_syntax::ast::NodeId,
    /// The expression statement about to be compiled whose value a later statement of its list
    /// replaces, so it is compiled for its effect alone ([`Compiler::value_replaced`]).
    pub(super) replaced: rockjumper_syntax::ast::NodeId,
    /// The name the function about to be made is given by its binding or its key.
    pub(super) named_by: Option<Atom>,
    /// Whether the constructor about to be compiled is a base class's with instance fields.
    pub(super) initializer_pending: bool,
    /// Whether the constructor to compile is a derived class's ([`CodeFlags::DERIVED`]).
    pub(super) derived_pending: bool,
    /// The scopes open here as bindingless shells, shared by stubs that find no names.
    pub(super) shells: Option<std::rc::Rc<[CompScope]>>,
    /// Module code, whose top-level bindings live in a scope object.
    pub(super) module: bool,
    /// What the module being compiled imports and exports, filled in as the declarations are met.
    pub(super) meta: ModuleMeta,
    /// Where each request is in [`ModuleMeta::requests`], a search of them for every `import` and
    /// `export … from` being the square of a long module's count.
    pub(super) requested: FxHashMap<Request, u32>,
    /// `export { f }` written above the `let f` it names, waiting for the slot to exist.
    pub(super) pending_exports: Vec<(Atom, Atom)>,
    /// The functions a recompiled body made the first time, by site ([`Compiler::reused`]).
    pub(super) reuse: FxHashMap<(u32, u32), std::collections::VecDeque<CodeId>>,
    /// True for a direct `eval` in a parameter default, which may not declare `arguments`.
    pub(super) forbid_arguments: bool,
    /// Whether this is a direct `eval` inside a function.
    pub(super) eval_in_function: bool,
    /// Whether the code being compiled has a function's `this`, `new.target` and `arguments`.
    ///
    /// An arrow inherits them from where it was written, so this follows the nesting rather than
    /// the code being compiled, it is what a direct `eval` inside is allowed to name.
    pub(super) in_function_context: bool,
    /// Whether it is a class field initializer, where `arguments` is a syntax error.
    ///
    /// An arrow written in one inherits the ban, because the `arguments` it would name is the
    /// initializer's and there is none.
    pub(super) class_field_context: bool,
    /// Whether a `super.x` here has a home object ([`CodeFlags::HOME`]).
    pub(super) home_context: bool,
    /// Whether a `super()` here has a constructor to bind ([`CodeFlags::SUPER_CALL`]).
    pub(super) super_call_context: bool,
    /// Whether the hoisting pass is only checking the global object takes the names.
    pub(super) checking_globals: bool,
    /// Whether this is a script a console evaluates in REPL mode ([`Program::repl`]).
    pub(super) repl: bool,
    /// The names this REPL-mode script declares again, reached by name.
    pub(super) repl_redeclared: FxHashSet<Atom>,
    /// Whether the expression being emitted is part of a class, and so strict code.
    pub(super) class_strict: bool,
    /// Where the next class built takes a name it does not write itself.
    pub(super) class_naming: ClassNaming,
    /// Whether the next function is `new Function`'s, which binds no name of its own.
    pub(super) anonymous_function: bool,
    /// How deep the walk is, bounded so a deep tree cannot exhaust the machine stack.
    pub(super) depth: u32,
    /// A floor set for the compile where none was, taken back when it ends.
    pub(super) _armed: rockjumper_syntax::ArmedFloor,
    /// Where the stack ends, read once for the whole compile ([`rockjumper_syntax::StackFloor`]).
    pub(super) floor: rockjumper_syntax::StackFloor,
    /// How deeply it may recurse, the parser's limit by the same room
    /// ([`rockjumper_syntax::nesting_limit_here`]).
    pub(super) limit: u32,
}

impl Compiler<'_> {
    /// Enters one level, reporting once if the tree is pathologically deep.
    pub(super) fn enter(&mut self) -> bool {
        self.depth += 1;
        let limit = self.limit;
        // The count and the stack floor both, one keeps the answer the same on every machine, the
        // other keeps it safe on a machine with less room than this one assumed.
        if self.depth > limit || !self.floor.left() {
            if (self.depth == limit + 1 || !self.floor.left()) && self.error.is_none() {
                self.error = Some(CompileError {
                    message: "the program is nested too deeply".into(),
                    overflow: true,
                    exhausted: false,
                });
            }
            return false;
        }
        true
    }

    pub(super) fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Whether the body being compiled is past the host's budget, which then stops the compile as
    /// a tree too deep would, with the heap's error.
    ///
    /// Asked a statement at a time, the body's instructions, spans and constants in hand.
    pub(super) fn outgrown(&mut self, code: &Code) -> bool {
        let allowance = self.engine.compile_allowance();
        if allowance == 0 {
            return false;
        }
        let held = code.body_bytes() + code.constants.capacity() * size_of::<Constant>();
        if held <= allowance {
            return false;
        }
        if self.error.is_none() {
            self.error = Some(CompileError {
                message: "the compile outgrew the heap's budget".into(),
                overflow: false,
                exhausted: true,
            });
        }
        // As a depth past the limit, every walk stops where it stands.
        self.limit = 0;
        true
    }

    /// Whether a walk beside the expression and statement walks may go a level deeper.
    ///
    /// What such a walk reads was counted where it was parsed and compiled, so it counts no level
    /// of its own, but each of its recursions asks the floor. A tree the parser took in fewer bytes
    /// a level than the walk needs stays within the stack that way.
    #[inline(always)]
    pub(super) fn room(&mut self) -> bool {
        if self.floor.left() {
            return true;
        }
        self.out_of_room();
        false
    }

    /// The error of a walk past the floor, the first one kept.
    #[cold]
    #[inline(never)]
    fn out_of_room(&mut self) {
        if self.error.is_none() {
            self.error = Some(CompileError {
                message: "the program is nested too deeply".into(),
                overflow: true,
                exhausted: false,
            });
        }
    }

    /// Whether bodies compiled now count their blocks.
    pub(in super::super) fn covering(&self) -> bool {
        self.engine
            .coverage
            .as_deref()
            .is_some_and(crate::host::coverage::Coverage::blocks)
    }

    /// A coverage counter for the parsed byte range from `start` to `end`, or for what follows
    /// `start` where `end` is none, kept only where `keep`, counting where `counted`.
    fn cover_at(
        &mut self,
        ctx: &mut FunctionCtx,
        (start, end): (u32, Option<u32>),
        counted: bool,
        keep: bool,
        at: Span,
    ) {
        if !self.covering() {
            return;
        }
        let (source, function) = (self.source, ctx.code.span);
        let slot = self
            .engine
            .coverage
            .as_deref_mut()
            .and_then(|coverage| match end {
                Some(end) => coverage.range(source, function, start, end),
                None => coverage.position(source, function, (start, (at.start, at.end)), keep),
            });
        if let Some(slot) = slot.filter(|_| counted) {
            ctx.emit(Instr::CountBlock(slot), at);
        }
    }

    /// A function's own coverage counter, at its body's start, counting calls exactly.
    pub(in super::super) fn cover_function(&mut self, ctx: &mut FunctionCtx, at: Span) {
        let (source, function) = (self.source, ctx.code.span);
        let slot = self
            .engine
            .coverage
            .as_deref_mut()
            .and_then(|coverage| coverage.function_slot(source, function));
        if let Some(slot) = slot {
            ctx.emit(Instr::CountBlock(slot), at);
        }
    }

    /// A coverage counter for the block `range`.
    pub(in super::super) fn cover(&mut self, ctx: &mut FunctionCtx, range: Span) {
        self.cover_at(ctx, (range.start, Some(range.end)), true, true, range);
    }

    /// A coverage counter for what follows `span`.
    pub(in super::super) fn cover_after(
        &mut self,
        ctx: &mut FunctionCtx,
        span: Span,
        counted: bool,
    ) {
        self.cover_at(ctx, (span.end, None), counted, true, span);
    }

    /// A coverage counter for what follows the statement at `span`.
    ///
    /// None for the last statement of a body, a block or a `case`, where what encloses it goes
    /// on, as V8 has it.
    pub(in super::super) fn continuation(
        &mut self,
        ctx: &mut FunctionCtx,
        span: Span,
        counted: bool,
        closing: bool,
    ) {
        self.cover_at(ctx, (span.end, None), counted, !closing, span);
    }

    /// The range from the operator between `before` and `after` to `after`'s end, V8's for the
    /// operand an operator may skip.
    ///
    /// From `after`'s start where no operator is found.
    pub(in super::super) fn operator_range(&mut self, before: Span, after: Span) -> Span {
        if !self.covering() {
            return after;
        }
        match self.next_token(before.end, after.start, true) {
            Some((at, _)) => Span::new(at, after.end),
            None => after,
        }
    }

    /// `span` short of the `;` it ends with, where a class field's range ends.
    pub(in super::super) fn before_semicolon(&mut self, span: Span) -> Span {
        if span.end <= span.start {
            return span;
        }
        let program = self.program;
        let last = program.text_of(self.engine, Span::new(span.end - 1, span.end));
        if last.as_ref() == b";" {
            Span::new(span.start, span.end - 1)
        } else {
            span
        }
    }

    /// Where V8 continues after a `yield` or an `await` ending at `end`, past a `;` right after.
    pub(in super::super) fn after_suspend(&mut self, end: u32) -> Span {
        let limit = self
            .ast
            .span(self.ast.root())
            .end
            .min(end.saturating_add(256));
        match self.next_token(end, limit, false) {
            Some((at, b';')) => Span::new(at, at + 1),
            _ => Span::new(end, end),
        }
    }

    /// Where the first token from `from` before `to` starts and its first byte, past white
    /// space, comments and, where `parens`, closing parentheses.
    fn next_token(&mut self, from: u32, to: u32, parens: bool) -> Option<(u32, u8)> {
        if from >= to {
            return None;
        }
        let program = self.program;
        let text = program.text_of(self.engine, Span::new(from, to));
        let mut at = 0;
        while let Some(&byte) = text.get(at) {
            let rest = &text[at..];
            let skip = match byte {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => 1,
                b')' if parens => 1,
                b'/' if rest.get(1) == Some(&b'/') => (0..rest.len())
                    .find(|&end| {
                        matches!(rest[end], b'\n' | b'\r')
                            || rest[end..].starts_with("\u{2028}".as_bytes())
                            || rest[end..].starts_with("\u{2029}".as_bytes())
                    })
                    .unwrap_or(rest.len()),
                b'/' if rest.get(1) == Some(&b'*') => rest
                    .windows(2)
                    .skip(2)
                    .position(|pair| pair == b"*/")
                    .map_or(rest.len(), |end| end + 4),
                0x80.. => match js_space(rest) {
                    Some(length) => length,
                    None => return Some((from + at as u32, byte)),
                },
                _ => return Some((from + at as u32, byte)),
            };
            at += skip;
        }
        None
    }

    /// A span as a body keeps it ([`Code::span`]), offsets into its source's WTF-8 text.
    ///
    /// [`Code::span`]: crate::bytecode::Code::span
    pub(super) fn text_range(span: Span) -> (u32, u32) {
        (span.start, span.end)
    }
}

/// The length of the white space or line terminator `text` starts with, none for anything else.
///
/// What JavaScript skips between tokens beyond ASCII, the no-break space, the byte order mark, the
/// line and paragraph separators and the other space separators.
fn js_space(text: &[u8]) -> Option<usize> {
    let length = match text.first()? {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    let c = std::str::from_utf8(text.get(..length)?)
        .ok()?
        .chars()
        .next()?;
    matches!(
        c,
        '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
    .then_some(length)
}

impl Compiler<'_> {
    /// Refuses the program of a body too long to emit whole.
    pub(super) fn refuse_full(&mut self, ctx: &FunctionCtx) {
        if ctx.full {
            self.fail("Function is too large to compile");
        }
    }

    /// Records an error, keeping the first.
    pub(super) fn fail(&mut self, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(CompileError {
                message: message.into(),
                overflow: false,
                exhausted: false,
            });
        }
    }

    /// The two lines a [`Instr::GetIterator`] reads through, `@@iterator`'s and `next`'s.
    pub(super) fn iterator_lines(&mut self, ctx: &mut FunctionCtx, asynchronous: bool) -> u32 {
        use crate::realm::WellKnown;
        let symbol = if asynchronous {
            WellKnown::AsyncIterator
        } else {
            WellKnown::Iterator
        };
        let line = ctx.constant(Constant::Symbol(symbol as u8));
        self.name_constant_text(ctx, "next");
        line
    }

    /// A constant holding an interned name, noted so its cache line names it early.
    pub(super) fn name_constant(&mut self, ctx: &mut FunctionCtx, atom: Atom) -> u32 {
        let id = self.engine.atom_string(atom);
        let _ = self.engine.key_from_string(id);
        ctx.constant(Constant::String(id))
    }

    /// A constant holding a string.
    pub(super) fn string_constant(
        &mut self,
        ctx: &mut FunctionCtx,
        text: rockjumper_syntax::TextRef<'_>,
    ) -> u32 {
        let id = self.engine.strings.from_ref(text);
        // Interned, so `===` between two names compares handles.
        let id = self.engine.strings.intern(id);
        ctx.constant(Constant::String(id))
    }

    /// Emits whatever pushes a number.
    pub(super) fn emit_number(ctx: &mut FunctionCtx, value: f64, span: Span) {
        let as_int = value as i32;
        if f64::from(as_int) == value && (as_int != 0 || value.is_sign_positive()) {
            ctx.emit(Instr::PushInt(as_int), span);
            return;
        }
        let index = ctx.constant(Constant::Number(value));
        ctx.emit(Instr::PushConst(index), span);
    }

    /// Declares a name in the innermost scope.
    pub(super) fn declare(
        &mut self,
        ctx: &mut FunctionCtx,
        name: Atom,
        constant: bool,
        dead_zone: bool,
        captured: bool,
    ) {
        let scope = self.scopes.last_mut().expect("a scope is always open");
        // The same name declared twice in one scope is one binding.
        if let Some(&existing) = scope.bindings.get(&name)
            && existing.captured == captured
        {
            let slot = existing.slot;
            let lexical = dead_zone || existing.lexical;
            scope.bindings.insert(
                name,
                BindingInfo {
                    slot,
                    captured,
                    constant,
                    dead_zone,
                    initialized: false,
                    soft: false,
                    lexical,
                    import: existing.import,
                    fixed: false,
                    settled: false,
                    private_method: false,
                },
            );
            return;
        }
        let slot = if captured {
            scope.runtime = true;
            let index = scope.runtime_size;
            scope.runtime_size += 1;
            index
        } else {
            let slot = ctx.locals;
            ctx.locals += 1;
            slot
        };
        // A scope's slots past what other engines take are refused, each a word of every scope
        // object the function makes.
        if captured && slot >= MOST_SCOPE_SLOTS {
            self.fail(format!(
                "Too many variables in one scope (only {MOST_SCOPE_SLOTS} allowed)"
            ));
        }
        let scope = self.scopes.last_mut().expect("a scope is always open");
        scope.bindings.insert(
            name,
            BindingInfo {
                slot,
                captured,
                constant,
                dead_zone,
                initialized: false,
                soft: false,
                lexical: dead_zone,
                import: false,
                fixed: false,
                settled: false,
                private_method: false,
            },
        );
    }

    /// Notes that a name the innermost scope declares is a block function.
    pub(super) fn mark_block_function(&mut self, name: Atom) {
        let scope = self.scopes.last_mut().expect("a scope is always open");
        if let Some(info) = scope.bindings.get_mut(&name) {
            info.lexical = true;
        }
    }

    /// Notes that a lexical binding's declaration was emitted ([`BindingInfo::initialized`]).
    pub(super) fn mark_initialized(&mut self, ctx: &FunctionCtx, name: Atom) {
        if self.switch_depth > 0 {
            return;
        }
        for index in (ctx.scope_base..self.scopes.len()).rev() {
            if let Some(info) = self.scopes[index].bindings.get_mut(&name) {
                info.initialized = true;
                return;
            }
        }
    }

    /// Marks the binding just declared as one a sloppy assignment passes over in silence.
    pub(super) fn soften(&mut self, name: Atom) {
        let scope = self.scopes.last_mut().expect("a scope is always open");
        if let Some(info) = scope.bindings.get_mut(&name) {
            info.soft = true;
        }
    }

    /// Finds a name, and how many runtime scopes out it is.
    pub(super) fn resolve(&self, ctx: &FunctionCtx, name: Atom) -> Option<(BindingInfo, u16)> {
        self.resolve_within(ctx, name, usize::MAX)
    }

    /// The same, ignoring every scope inside `outermost`, for Annex B's block functions.
    pub(super) fn resolve_within(
        &self,
        ctx: &FunctionCtx,
        name: Atom,
        outermost: usize,
    ) -> Option<(BindingInfo, u16)> {
        let mut depth = 0u16;
        let mut crossed_function = false;
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(&info) = scope.bindings.get(&name).filter(|_| index <= outermost) {
                if crossed_function {
                    ctx.parent_scope_needed.set(true);
                }
                if crossed_function && !info.captured {
                    // A compiler bug in a parsed program. A code cache can say so wrongly, and the
                    // verifier holds what is compiled from it to its scopes.
                    debug_assert!(
                        self.program.checks.is_some(),
                        "a binding reached from a nested function was not captured"
                    );
                    return None;
                }
                return Some((info, depth));
            }
            if scope.runtime {
                depth += 1;
            }
            if index == ctx.scope_base {
                crossed_function = true;
            }
        }
        None
    }

    /// Where a name is, unless a `with` could be holding it instead.
    pub(super) fn resolve_visible(
        &self,
        ctx: &FunctionCtx,
        name: Atom,
    ) -> Option<(BindingInfo, u16)> {
        if self.behind_with(name) {
            return None;
        }
        self.resolve(ctx, name)
    }

    /// Whether an open `with` stands between this name and whatever declared it.
    pub(super) fn behind_with(&self, name: Atom) -> bool {
        let Some(&opened) = self.with_scopes.last() else {
            return false;
        };
        !self.scopes[opened..]
            .iter()
            .any(|scope| scope.bindings.contains_key(&name))
    }

    /// Emits a read of a name.
    pub(super) fn emit_load(&mut self, ctx: &mut FunctionCtx, name: Atom, span: Span) {
        if self.own_arguments(ctx, name) {
            ctx.code.flags.insert(CodeFlags::USES_ARGUMENTS);
            ctx.emit(Instr::GetArguments, span);
            return;
        }
        // A binding an `eval` in this function could hide is found by name, not by slot.
        if self.shadowable(ctx, name) {
            let index = self.name_constant(ctx, name);
            ctx.emit(Instr::GetName(index), span);
            return;
        }
        match self.resolve_visible(ctx, name) {
            Some((info, depth)) if info.captured => {
                let index = info.slot;
                let instr = if info.import {
                    Instr::GetImport { depth, index }
                } else if info.dead_zone && !info.initialized {
                    Instr::GetVarChecked { depth, index }
                } else {
                    Instr::GetVar { depth, index }
                };
                let at = ctx.emit(instr, span);
                if info.fixed && matches!(instr, Instr::GetVar { .. }) {
                    ctx.fixed_reads.push((at, depth, index));
                } else if info.settled && matches!(instr, Instr::GetVar { .. }) {
                    ctx.settled_reads.push((at, depth, index));
                }
            }
            Some((info, _)) => {
                let instr = if info.dead_zone && !info.initialized {
                    Instr::GetLocalChecked(info.slot)
                } else {
                    Instr::GetLocal(info.slot)
                };
                ctx.emit(instr, span);
            }
            None if self.means_arguments(ctx, name) => {
                // `arguments` is the frame itself, made on first use.
                ctx.code.flags.insert(CodeFlags::USES_ARGUMENTS);
                let by_name = ctx
                    .code
                    .flags
                    .intersects(CodeFlags::SCRIPT.union(CodeFlags::ARROW))
                    || self.behind_with(name);
                let instr = if by_name {
                    let index = self.name_constant(ctx, name);
                    Instr::GetNameOrArguments(index)
                } else {
                    Instr::GetArguments
                };
                ctx.emit(instr, span);
            }
            None => {
                if let Some(id) = self.intrinsic(name) {
                    ctx.emit(Instr::PushIntrinsic(id), span);
                    return;
                }
                let index = self.name_constant(ctx, name);
                let instr = if self.dynamic_names {
                    Instr::GetName(index)
                } else {
                    Instr::GetGlobal(index)
                };
                ctx.emit(instr, span);
            }
        }
    }

    /// Whether the code being compiled has implicit bindings of its own.
    pub(super) fn owns_implicit(&self, ctx: &FunctionCtx) -> bool {
        !(ctx.code.flags.contains(CodeFlags::ARROW)
            || ctx.code.flags.contains(CodeFlags::SCRIPT)
                && self.eval_body_program
                && self.eval_in_function)
    }

    /// A binding of the function being compiled, from its own scopes, and how far out.
    pub(super) fn resolve_own(&self, ctx: &FunctionCtx, name: Atom) -> Option<(BindingInfo, u16)> {
        let mut depth = 0u16;
        for scope in self.scopes[ctx.scope_base..].iter().rev() {
            if let Some(&info) = scope.bindings.get(&name) {
                return Some((info, depth));
            }
            if scope.runtime {
                depth += 1;
            }
        }
        None
    }

    /// Emits a read of `this`, see [`Compiler::emit_implicit`].
    pub(in super::super) fn emit_this(&mut self, ctx: &mut FunctionCtx, span: Span) {
        self.emit_implicit(ctx, Atom::THIS, span);
    }

    /// Emits a read of an implicit binding, `this`, `new.target`, home object or function.
    ///
    /// A derived constructor reads `this` from its scope, where an arrow's `super()` may bind it.
    pub(in super::super) fn emit_implicit(
        &mut self,
        ctx: &mut FunctionCtx,
        name: Atom,
        span: Span,
    ) {
        if self.owns_implicit(ctx) {
            if name == Atom::THIS
                && ctx.code.flags.contains(CodeFlags::DERIVED)
                && let Some((info, depth)) = self.resolve_own(ctx, name)
            {
                ctx.emit(
                    Instr::GetVarChecked {
                        depth,
                        index: info.slot,
                    },
                    span,
                );
                return;
            }
            let instr = match name {
                Atom::THIS => Instr::GetThis,
                Atom::NEW_TARGET => Instr::GetNewTarget,
                Atom::SUPER => Instr::GetHome,
                _ => Instr::GetCallee,
            };
            ctx.emit(instr, span);
            return;
        }
        match self.resolve(ctx, name) {
            Some((info, depth)) => {
                debug_assert!(
                    info.captured,
                    "an implicit binding an arrow reads is a captured one"
                );
                let index = info.slot;
                ctx.emit(
                    if info.dead_zone {
                        Instr::GetVarChecked { depth, index }
                    } else {
                        Instr::GetVar { depth, index }
                    },
                    span,
                );
            }
            None if self.eval_body_program => {
                let index = self.name_constant(ctx, name);
                ctx.emit(Instr::GetImplicit(index), span);
            }
            // A top-level arrow in a script, whose `this` is the global object.
            None if name == Atom::THIS && !self.module => {
                ctx.emit(Instr::GetGlobalThis, span);
            }
            None => {
                ctx.emit(Instr::PushUndefined, span);
            }
        }
    }

    /// Binds the object on top as `this` after a `super()`, however many arrows deep.
    pub(super) fn emit_bind_this(&self, ctx: &mut FunctionCtx, span: Span) {
        let own = self.owns_implicit(ctx);
        let bound = if own {
            self.resolve_own(ctx, Atom::THIS)
        } else {
            self.resolve(ctx, Atom::THIS)
        };
        let instr = match bound {
            Some((info, depth)) => Instr::BindThisVar {
                depth,
                index: info.slot,
            },
            None if own => Instr::BindThis,
            None => Instr::BindThisImplicit,
        };
        ctx.emit(instr, span);
    }

    /// Declares and sets the implicit bindings a nested body takes from this function.
    pub(super) fn bind_implicit(
        &mut self,
        ctx: &mut FunctionCtx,
        wanted: impl Fn(&Self, Atom) -> bool,
        span: Span,
    ) {
        let derived = ctx.code.flags.contains(CodeFlags::DERIVED);
        for name in [
            Atom::THIS,
            Atom::NEW_TARGET,
            Atom::SUPER,
            Atom::ACTIVE_FUNCTION,
        ] {
            let applies = match name {
                Atom::SUPER => self.home_context,
                Atom::ACTIVE_FUNCTION => derived,
                _ => true,
            };
            if !applies || !wanted(self, name) {
                continue;
            }
            let empty = name == Atom::THIS && derived;
            self.declare(ctx, name, true, empty, true);
            if empty {
                continue;
            }
            self.emit_implicit(ctx, name, span);
            self.emit_init(ctx, name, span);
        }
    }

    /// The engine operation a free `%Name` names in privileged source.
    pub(super) fn intrinsic(&self, name: Atom) -> Option<u32> {
        if !rockjumper_syntax::privileged_now() {
            return None;
        }
        let rockjumper_syntax::TextRef::Latin1(text) = self.engine.interner.resolve(name) else {
            return None;
        };
        let id = crate::builtins::twins::intrinsic_id(text);
        debug_assert!(
            id.is_some() || text.first() != Some(&b'%'),
            "privileged source names no such operation"
        );
        id
    }

    /// Whether reading this name has to go through the scope chain at run time.
    ///
    /// Only an `eval` declaring further in, or an object environment, can move a reference.
    pub(super) fn shadowable(&self, _ctx: &FunctionCtx, name: Atom) -> bool {
        if !self.eval_dynamic {
            return false;
        }
        for (index, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(info) = scope.bindings.get(&name) {
                // A function expression's own name sits outside it, so an `eval` can shadow it.
                let from = if info.soft { index } else { index + 1 };
                return self.scopes[from..].iter().any(|between| between.eval_here);
            }
        }
        false
    }

    /// Whether a name this scope does not bind is the frame's own `arguments`.
    pub(in super::super) fn means_arguments(&self, ctx: &FunctionCtx, name: Atom) -> bool {
        name == Atom::ARGUMENTS
            && self.in_function_context
            && (!ctx.code.flags.contains(CodeFlags::SCRIPT) || self.eval_in_function)
    }

    /// Whether `arguments` here is the frame's own rather than a binding further out.
    pub(super) fn own_arguments(&self, ctx: &FunctionCtx, name: Atom) -> bool {
        self.means_arguments(ctx, name)
            && !ctx.code.flags.contains(CodeFlags::ARROW)
            // An `eval` body sees the chain it runs in, not this compiler's layout.
            && !ctx.code.flags.contains(CodeFlags::SCRIPT)
            // A `with` above may be holding an `arguments` of its own, and an object environment
            // record is asked before the function environment behind it.
            && !self.behind_with(name)
            && !self.scopes[ctx.scope_base..].iter().any(|scope| scope.bindings.contains_key(&name))
    }

    pub(super) fn is_by_name(&self, ctx: &FunctionCtx, name: Atom) -> bool {
        // Only where names resolve at run time, since the global base cannot move.
        self.dynamic_names
            && (self.resolve_visible(ctx, name).is_none() || self.shadowable(ctx, name))
            && !self.own_arguments(ctx, name)
    }

    /// The frame slot a name lives in, where nothing can move it.
    ///
    /// `None` for captured, dead-zone, `eval`-shadowable and run-time names.
    pub(super) fn plain_global(&mut self, ctx: &mut FunctionCtx, name: Atom) -> Option<u32> {
        if !self.is_plain_global(ctx, name) {
            return None;
        }
        Some(self.name_constant(ctx, name))
    }

    /// Whether [`Self::plain_global`] makes a constant for a name, asked before one is made.
    pub(super) fn is_plain_global(&self, ctx: &FunctionCtx, name: Atom) -> bool {
        !(self.dynamic_names
            || self.own_arguments(ctx, name)
            || self.shadowable(ctx, name)
            || self.means_arguments(ctx, name)
            || self.resolve_visible(ctx, name).is_some())
    }

    /// Whether the next `count` constants are all numbered within the sixteen bits a fused
    /// instruction names one by, asked before any is made so none is made in vain.
    pub(super) fn narrow_room(ctx: &FunctionCtx, count: usize) -> bool {
        ctx.code.constants.len() + count <= 1 << 16
    }

    pub(super) fn plain_local(&self, ctx: &FunctionCtx, name: Atom) -> Option<u16> {
        if self.own_arguments(ctx, name) || self.shadowable(ctx, name) {
            return None;
        }
        match self.resolve_visible(ctx, name) {
            Some((info, _))
                if !info.captured && (!info.dead_zone || info.initialized) && !info.constant =>
            {
                u16::try_from(info.slot).ok()
            }
            _ => None,
        }
    }

    /// Whether a name is one [`Self::emit_store`] would write straight to the global object.
    pub(super) fn is_free_global(&self, ctx: &FunctionCtx, name: Atom) -> bool {
        !self.dynamic_names
            && self.resolve_visible(ctx, name).is_none()
            && !self.means_arguments(ctx, name)
    }

    /// Emits a write of a name, popping the value.
    pub(super) fn emit_store(&mut self, ctx: &mut FunctionCtx, name: Atom, span: Span) {
        if self.own_arguments(ctx, name) {
            ctx.code.flags.insert(CodeFlags::USES_ARGUMENTS);
            ctx.emit(Instr::SetArguments, span);
            return;
        }
        if self.shadowable(ctx, name) {
            let index = self.name_constant(ctx, name);
            ctx.emit(Instr::SetName(index), span);
            return;
        }
        match self.resolve_visible(ctx, name) {
            Some((info, depth)) if info.captured => {
                if info.constant {
                    // A soft one outside strict code swallows the write and says nothing.
                    if info.soft && !ctx.code.flags.contains(CodeFlags::STRICT) {
                        ctx.emit(Instr::Pop, span);
                        return;
                    }
                    // Not yet initialized, it is the dead zone that answers, before the constness
                    // does, `x = 1; const x = 2;` is a `ReferenceError` (`SetMutableBinding`).
                    if info.import {
                        ctx.emit(
                            Instr::GetImport {
                                depth,
                                index: info.slot,
                            },
                            span,
                        );
                        ctx.emit(Instr::Pop, span);
                    } else if info.dead_zone && !info.initialized {
                        ctx.emit(
                            Instr::GetVarChecked {
                                depth,
                                index: info.slot,
                            },
                            span,
                        );
                        ctx.emit(Instr::Pop, span);
                    }
                    let index = self.constant_message(ctx, Message::ConstAssign);
                    ctx.emit(Instr::Pop, span);
                    ctx.emit(Instr::ThrowType(index), span);
                    return;
                }
                // A script's own top-level binding, which no instruction names, told as the engine
                // tells a store by name (`Engine::note_stores_by_name`).
                if self
                    .scopes
                    .iter()
                    .rposition(|scope| scope.bindings.contains_key(&name))
                    == Some(0)
                {
                    let id = self.engine.atom_string(name);
                    self.engine
                        .watches
                        .with(|watches| watches.lexical_written(id.raw()));
                }
                // A `let` cannot be assigned to before its declaration has run, any more than it
                // can be read, `x = 1; let x;` is a `ReferenceError`.
                let instr = if info.dead_zone && !info.initialized {
                    Instr::SetVarChecked {
                        depth,
                        index: info.slot,
                    }
                } else {
                    Instr::SetVar {
                        depth,
                        index: info.slot,
                    }
                };
                ctx.emit(instr, span);
            }
            Some((info, _)) => {
                if info.constant {
                    // A soft one outside strict code swallows the write and says nothing.
                    if info.soft && !ctx.code.flags.contains(CodeFlags::STRICT) {
                        ctx.emit(Instr::Pop, span);
                        return;
                    }
                    if info.dead_zone && !info.initialized {
                        ctx.emit(Instr::GetLocalChecked(info.slot), span);
                        ctx.emit(Instr::Pop, span);
                    }
                    let index = self.constant_message(ctx, Message::ConstAssign);
                    ctx.emit(Instr::Pop, span);
                    ctx.emit(Instr::ThrowType(index), span);
                    return;
                }
                let instr = if info.dead_zone && !info.initialized {
                    Instr::SetLocalChecked(info.slot)
                } else {
                    Instr::SetLocal(info.slot)
                };
                ctx.emit(instr, span);
            }
            None if self.means_arguments(ctx, name) => {
                // Assigning to `arguments` replaces the frame's own binding.
                ctx.code.flags.insert(CodeFlags::USES_ARGUMENTS);
                let by_name = ctx
                    .code
                    .flags
                    .intersects(CodeFlags::SCRIPT.union(CodeFlags::ARROW))
                    || self.behind_with(name);
                let instr = if by_name {
                    let index = self.name_constant(ctx, name);
                    Instr::SetNameOrArguments(index)
                } else {
                    Instr::SetArguments
                };
                ctx.emit(instr, span);
            }
            None => {
                let index = self.name_constant(ctx, name);
                let instr = if self.dynamic_names {
                    Instr::SetName(index)
                } else {
                    Instr::SetGlobal(index)
                };
                ctx.emit(instr, span);
            }
        }
    }

    /// Emits a write to a name's `var` past shadowing blocks, Annex B.3.3.
    pub(super) fn emit_store_var(&mut self, ctx: &mut FunctionCtx, name: Atom, span: Span) {
        match self.resolve_within(ctx, name, ctx.var_scope) {
            Some((info, depth)) if info.captured => {
                ctx.emit(
                    Instr::SetVar {
                        depth,
                        index: info.slot,
                    },
                    span,
                );
            }
            Some((info, _)) => {
                ctx.emit(Instr::SetLocal(info.slot), span);
            }
            None => {
                // Nothing the compiler declared, the `var` is a property of the global object, or,
                // in an `eval` body, a binding in the calling function that only a name reaches.
                let index = self.name_constant(ctx, name);
                let instr = if self.eval_body {
                    Instr::SetEvalVar(index)
                } else {
                    Instr::SetGlobal(index)
                };
                ctx.emit(instr, span);
            }
        }
    }

    /// Emits the first write to a `let` or `const`, leaving its dead zone.
    pub(super) fn emit_init(&mut self, ctx: &mut FunctionCtx, name: Atom, span: Span) {
        self.mark_initialized(ctx, name);
        match self.resolve(ctx, name) {
            Some((info, depth)) if info.captured => {
                ctx.emit(
                    Instr::InitVar {
                        depth,
                        index: info.slot,
                    },
                    span,
                );
            }
            Some((info, _)) => {
                ctx.emit(Instr::InitLocal(info.slot), span);
            }
            // A console's declaration again, which writes the binding an earlier one made.
            None if self.repl_redeclared.contains(&name) => {
                let index = self.name_constant(ctx, name);
                ctx.emit(Instr::InitReplLexical(index), span);
            }
            None => {
                let index = self.name_constant(ctx, name);
                let instr = if self.dynamic_names {
                    Instr::SetName(index)
                } else {
                    Instr::SetGlobal(index)
                };
                ctx.emit(instr, span);
            }
        }
    }

    /// Whether this REPL script's `name` redeclares an earlier REPL binding of its kind.
    pub(super) fn repl_declares_again(&mut self, name: Atom, constant: bool) -> bool {
        if !self.repl {
            return false;
        }
        let held = self.engine.atom_string(name);
        let realm = &self.engine.realm;
        realm.global_lexicals.contains_key(&held)
            && realm.repl_lexicals.get(&held) == Some(&constant)
    }

    /// Records the names a scope's slots hold, and gives back the index [`Instr::PushScope`] uses.
    ///
    /// The list is what a direct `eval` searches, so it is by slot, a hole is a slot the compiler
    /// counted and no name claimed, which nothing can then name either.
    pub(super) fn register_scope_names(
        &mut self,
        ctx: &mut FunctionCtx,
        scope: &CompScope,
        kind: crate::host::ScopeKind,
    ) -> u32 {
        let mut names: Vec<crate::heap::string::StringId> =
            vec![crate::heap::string::StringId::NONE; scope.runtime_size as usize];
        let mut lexical = Vec::new();
        let mut immutable = Vec::new();
        for (&atom, info) in &scope.bindings {
            // A lexical name is listed whether or not it was captured, a direct `eval` colliding
            // with one is an error even when nothing else ever reads it.
            if info.lexical {
                lexical.push(self.engine.atom_string(atom));
            }
            if !info.captured {
                continue;
            }
            // A direct `eval` writes by name and cannot have been told at compile time that the
            // name is a `const`, so the scope has to be able to say so itself.
            if info.constant {
                immutable.push((self.engine.atom_string(atom), info.soft));
            }
            let Some(slot) = names.get_mut(info.slot as usize) else {
                continue;
            };
            *slot = self.engine.atom_string(atom);
        }
        // What a debugger names a function's own scope by, as V8's `FunctionDebugName`.
        let function = if kind == crate::host::ScopeKind::Function {
            if ctx.code.name.is_none() || self.engine.strings.len_of(ctx.code.name) == 0 {
                ctx.code.inferred
            } else {
                ctx.code.name
            }
        } else {
            crate::heap::string::StringId::NONE
        };
        let index = ctx.code.scope_names.len() as u32;
        ctx.code.scope_names.push(crate::bytecode::ScopeShape {
            info: std::rc::Rc::new(crate::heap::scope::ScopeInfo {
                names: names.into(),
                lexical: lexical.into(),
                immutable: immutable.into(),
                kind,
                function,
                ..crate::heap::scope::ScopeInfo::default()
            }),
            variable_environment: scope.variable_environment,
        });
        index
    }

    /// A constant holding a message, for the instructions that throw.
    pub(in super::super) fn constant_message(
        &mut self,
        ctx: &mut FunctionCtx,
        message: Message,
    ) -> u32 {
        let id = self.engine.string(&message.format(&[]));
        ctx.constant(Constant::String(id))
    }

    /// Opens a block scope, emitting the runtime scope only if something in it is captured.
    pub(super) fn enter_block(
        &mut self,
        ctx: &mut FunctionCtx,
        names: &[(Atom, bool, bool)],
        span: Span,
    ) -> bool {
        let any_captured = names
            .iter()
            .any(|&(name, _, _)| self.is_captured_here(name));
        self.scopes.push(CompScope::new(any_captured));
        let placeholder = any_captured.then(|| ctx.emit(Instr::PushScope(0), span));
        self.scopes.last_mut().expect("just pushed").opened_at = placeholder;
        for &(name, constant, dead_zone) in names {
            let captured = any_captured && self.is_captured_here(name);
            self.declare(ctx, name, constant, dead_zone, captured);
        }
        any_captured
    }

    /// Closes a block scope.
    pub(super) fn leave_block(&mut self, ctx: &mut FunctionCtx, had_scope: bool, span: Span) {
        let scope = self.scopes.pop().expect("a scope is always open");
        // The name list is written now, because now is when it is known.
        if let Some(at) = scope.opened_at {
            let kind = if scope.catch {
                crate::host::ScopeKind::Catch
            } else {
                crate::host::ScopeKind::Block
            };
            let index = self.register_scope_names(ctx, &scope, kind);
            ctx.code.instrs[at as usize] = Instr::PushScope(index);
        }
        Self::forget_block_locals(ctx, &scope, span);
        if had_scope {
            ctx.emit(Instr::PopScope, span);
        }
    }

    /// Puts the frame slots of a block being left back in their dead zone, where the frame can stop.
    ///
    /// A generator's or an async function's frame is kept whole while it waits, every slot of it
    /// traced, so a block it has left would otherwise keep what its `let` and `const` last held
    /// for as long as the frame lives, a large thing made before an `await` among it. V8 keeps only
    /// the registers still allocated where the frame stops. Slots are never handed out twice, so a
    /// block entered again sets its own once more. Consecutive slots fold into one instruction.
    pub(super) fn forget_block_locals(ctx: &mut FunctionCtx, scope: &CompScope, span: Span) {
        if scope.variable_environment || !ctx.suspends() {
            return;
        }
        let mut slots: Vec<u32> = scope
            .bindings
            .values()
            .filter(|info| !info.captured && !info.import)
            .map(|info| info.slot)
            .collect();
        if slots.is_empty() {
            return;
        }
        // In slot order, so the bytecode is the same from run to run and the stores fold.
        slots.sort_unstable();
        slots.dedup();
        for slot in slots {
            ctx.emit(Instr::ClearLocal(slot), span);
        }
    }

    /// Whether a name is mentioned by a nested function of the one being compiled.
    ///
    /// Set by the pre-pass. The compiler's own scope stack cannot know, because the nested function
    /// has not been walked yet when the binding it captures is declared. The text of a name.
    pub(super) fn name_text(&self, name: Atom) -> String {
        self.engine.interner.resolve(name).to_string()
    }

    pub(super) fn is_captured_here(&self, name: Atom) -> bool {
        // A module's top-level declarations all go in the scope object, since imports are live.
        if self.module && self.scopes.len() == 1 {
            return true;
        }
        self.assume_captured
            || self
                .current_captures
                .is_some_and(|set| set.binary_search(&name).is_ok())
    }
}

impl Compiler<'_> {
    /// Runs `body` with the capture set of one function in effect.
    pub(super) fn with_captures<T>(
        &mut self,
        func: Option<FuncId>,
        body: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let previous = self.current_captures;
        let ast = self.ast;
        self.current_captures = Some(match func {
            Some(id) => ast.names(ast.func(id).captured),
            None => ast.names(ast.top().captured),
        });
        let out = body(self);
        self.current_captures = previous;
        out
    }
}

/// Handlers with their regions cut where the stack is shallower than their depth, `None` where
/// nothing is cut.
///
/// The tails of jumps out, so the unwinder still finds the innermost handler. Each region finds
/// its next cut by a descent of a tree of the depths' least values, so nested regions cost
/// `n log n` rather than `n²`.
pub(super) fn trimmed(
    handlers: &[crate::bytecode::Handler],
    depths: &[Option<u32>],
) -> Option<Vec<crate::bytecode::Handler>> {
    let least = Least::of(depths);
    if handlers.iter().all(|handler| {
        least
            .first_below(
                handler.start as usize,
                handler.end as usize,
                handler.stack_depth,
            )
            .is_none()
    }) {
        return None;
    }
    // What is left between the cuts, each run as long as it goes.
    let mut out = Vec::with_capacity(handlers.len() + 2);
    for &handler in handlers {
        let (end, level) = (handler.end as usize, handler.stack_depth);
        let mut start = handler.start as usize;
        while let Some(cut) = least.first_below(start, end, level) {
            if start < cut {
                out.push(crate::bytecode::Handler {
                    start: start as Pc,
                    end: cut as Pc,
                    ..handler
                });
            }
            start = cut + 1;
        }
        if start < end {
            out.push(crate::bytecode::Handler {
                start: start as Pc,
                end: handler.end,
                ..handler
            });
        }
    }
    Some(out)
}

/// The least depth over every span of places, a tree over them, an unknown depth never the least.
struct Least {
    /// The leaves from `size`, each node the least of its two below.
    tree: Vec<u32>,
    /// The leaves' count, a power of two.
    size: usize,
}

impl Least {
    fn of(depths: &[Option<u32>]) -> Self {
        let size = depths.len().next_power_of_two().max(1);
        let mut tree = vec![u32::MAX; 2 * size];
        for (at, depth) in depths.iter().enumerate() {
            tree[size + at] = depth.unwrap_or(u32::MAX);
        }
        for node in (1..size).rev() {
            tree[node] = tree[2 * node].min(tree[2 * node + 1]);
        }
        Self { tree, size }
    }

    /// The first place from `from` up to `to` whose depth is below `level`.
    fn first_below(&self, from: usize, to: usize, level: u32) -> Option<usize> {
        self.below(1, 0, self.size, from, to.min(self.size), level)
    }

    /// [`Least::first_below`] within `node`, which spans `low..high`.
    fn below(
        &self,
        node: usize,
        low: usize,
        high: usize,
        from: usize,
        to: usize,
        level: u32,
    ) -> Option<usize> {
        if high <= from || to <= low || self.tree[node] >= level {
            return None;
        }
        if high - low == 1 {
            return Some(low);
        }
        let middle = low.midpoint(high);
        self.below(2 * node, low, middle, from, to, level)
            .or_else(|| self.below(2 * node + 1, middle, high, from, to, level))
    }
}
