// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modules, many files, one program.
//!
//! Loading, linking and evaluation are separate walks, as the specification keeps them, so each
//! failure stays visible. Cycles are handled by Tarjan's algorithm (`dfs_index`, `dfs_ancestor`).
//! An import is the exporter's binding itself, a [`Link`] in the importer's
//! environment, which is why the linker builds the environments.

use rockjumper_syntax::ast::ImportPhase;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::JsResult;
use crate::compile::{ImportEntry, IndirectExport, ModuleMeta, StarExport};
use crate::engine::Engine;
use crate::function::CodeId;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::scope::{Link, ScopeId};
use crate::heap::table::Internal;
use crate::value::Value;

/// A handle to a module.
pub(crate) type ModuleId = u32;

pub(crate) const NO_MODULE: ModuleId = u32::MAX;

/// What an import of a WebAssembly module other than its source throws, as d8 says it.
const WASM_ONLY_SOURCE: &str = "WebAssembly modules are only supported in source phase imports";

/// How far a module has got.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    /// Parsed and registered, nothing else.
    New,
    /// On the linking stack.
    Linking,
    /// Its environment exists and every import in it points somewhere.
    Linked,
    /// On the evaluation stack.
    Evaluating,
    /// Its body started and waits at a top-level `await`, or on a dependency that does.
    EvaluatingAsync,
    /// Its body has run.
    Evaluated,
}

/// An entry of a module's source where a linking error is shown.
#[derive(Clone, Copy, Debug)]
struct Entry {
    module: ModuleId,
    at: (u32, u32),
}

/// What an entry asks of the module a request names, which name and how far.
#[derive(Clone, Copy)]
struct Import<'a> {
    /// The module that wrote the request.
    id: ModuleId,
    request: u32,
    /// The name asked for, or `None` for the namespace.
    imported: Option<&'a str>,
    /// How far the ask goes.
    phase: ImportPhase,
}

/// The names being found per module, to detect cycles.
type Seen = FxHashMap<ModuleId, Vec<String>>;

/// Where a name a module exports actually lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub(crate) enum Resolution {
    /// A binding of a module, in a slot of its environment.
    Binding(ModuleId, u32),
    /// A module's namespace object, `export * as ns`, and whether it is the deferred one.
    Namespace(ModuleId, bool),
    /// A module's source object, which `export { x }` of an `import source x` names.
    Source(ModuleId),
    /// No module exports that name.
    Missing,
    /// Two different modules export it through `export *`, and neither wins.
    Ambiguous,
}

/// What [`Engine::resolve_export`] does next.
enum Ask {
    /// Asks a module for a name.
    Name(ModuleId, String),
    /// Hands the innermost walk an answer, or the caller once there is none.
    Answered(Resolution),
}

/// One module's part in [`Engine::resolve_export`].
enum Step {
    /// Its own answer.
    Answer(Resolution),
    /// A re-export, the module and the name to ask there.
    Follow(ModuleId, String),
    /// Its `export *`s are to be asked.
    Stars,
}

/// A module whose `export *`s [`Engine::resolve_export`] is asking in turn.
struct StarWalk {
    module: ModuleId,
    /// The name asked of every star.
    name: String,
    /// The next star to ask.
    star: usize,
    /// What the stars asked so far agree on.
    found: Resolution,
}

/// An export name as a string literal of the placeholder a synthetic module is compiled from,
/// every character a literal cannot hold as it is escaped, a line break among them.
fn quoted_name(name: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(name.len());
    for unit in name.chars() {
        match unit {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            unit if u32::from(unit) < 0x20 => {
                write!(out, "\\u{:04x}", u32::from(unit)).expect("a String takes every write");
            }
            unit => out.push(unit),
        }
    }
    out
}

/// The name a module is known by in a realm's map, its resolved name and any kind after a nul.
///
/// What it loads as is part of its identity, so one file imported as JSON and as a module is two
/// module records.
pub(crate) fn module_key(name: &str, kind: &str) -> String {
    if kind.is_empty() {
        name.to_string()
    } else {
        format!("{name}\u{0}{kind}")
    }
}

/// How an `import()` found its module.
enum Imported {
    /// Loaded and linked now.
    Now(ModuleId),
    /// To be resolved and fetched by a loader that answers later, `wrote` against `referrer` as
    /// `kind`, into `realm`'s module map, with the first attribute to refuse once it resolves.
    Later {
        referrer: String,
        kind: String,
        wrote: String,
        refused: Option<(String, String)>,
        realm: usize,
    },
    /// Answered by the host for code it gave a word (`ModuleLoader::import_dynamically`).
    Answered(Value),
}

#[derive(Debug)]
pub(crate) struct Module {
    /// The realm it was loaded into, which it lives exactly as long as.
    pub realm: u32,
    /// What it is registered under, the base its own requests resolve against.
    pub specifier: String,
    /// Its compiled top level.
    pub code: CodeId,
    /// What it asks for and offers, from the compiler.
    pub meta: ModuleMeta,
    /// Its environment, built by the linker.
    pub scope: ScopeId,
    /// Its namespace object, built the first time anything asks for one.
    pub namespace: ObjectId,
    /// Its deferred namespace object, touching whose names evaluates the module.
    pub(crate) deferred_namespace: ObjectId,
    /// `import.meta`, likewise.
    pub(crate) meta_object: ObjectId,
    /// How far it has got.
    pub status: Status,
    /// What it threw, if it did. [`Value::EMPTY`] if it did not.
    pub error: Value,
    /// The module's source object, a `WebAssembly.Module`, [`Value::EMPTY`] for JavaScript.
    pub source: Value,
    /// For a JSON module, the parsed document. [`Value::EMPTY`] for every other module.
    pub json: Value,
    /// For a synthetic module, each name and value ([`Source::Exports`]).
    ///
    /// [`Source::Exports`]: crate::host::Source::Exports
    pub synthetic: Box<[(String, Value)]>,
    /// One module per entry of `meta.requests`, in the same order.
    pub loaded: Vec<ModuleId>,
    /// Tarjan's two indices.
    pub(crate) dfs_index: u32,
    /// The lowest index anything reachable from here was reached at.
    pub(crate) dfs_ancestor: u32,
    /// Whether this module's top level contains an `await`, making its evaluation asynchronous.
    pub(crate) has_tla: bool,
    /// Whether this module is waiting, on its own `await`, or on a dependency that is.
    pub(crate) async_evaluation: bool,
    /// The order it started waiting in, the order finished ones run in.
    pub(crate) async_order: u32,
    /// How many of its dependencies are still waiting.
    pub(crate) pending_async: u32,
    /// The modules waiting on this one, to be told when it finishes.
    pub(crate) async_parents: Vec<ModuleId>,
    /// The module whose cycle this one belongs to, which carries the promise.
    pub(crate) cycle_root: ModuleId,
    /// The promise `Evaluate()` handed out, if anything asked.
    pub capability: Option<(ObjectId, Value, Value)>,
    /// Where its pending top-level `await` is written, or `u32::MAX`.
    pub awaiting: u32,
    /// Whether the loader hears of it when its promise rejects, an entry that was still waiting.
    pub(crate) tells_loader: bool,
    /// What the host keeps for a module of its own ([`Engine::set_module_data`]), for a synthetic
    /// one the function its evaluation calls, [`Value::EMPTY`] where it keeps nothing.
    pub(crate) host: Value,
    /// Whether [`Module::host`] is a synthetic module's evaluation steps.
    pub(crate) steps: bool,
    /// Whether the host made it for itself, a record of its own under no name a loader resolves
    /// to, its `import.meta` given no `url` ([`Engine::compile_host_module`]).
    pub(crate) owned: bool,
}

impl Module {
    /// A slot whose module died with its realm, holding nothing the collector follows.
    pub(crate) fn vacant() -> Self {
        Self {
            realm: u32::MAX,
            specifier: String::new(),
            code: CodeId::NONE,
            meta: ModuleMeta::default(),
            scope: ScopeId::NONE,
            namespace: ObjectId::NONE,
            deferred_namespace: ObjectId::NONE,
            meta_object: ObjectId::NONE,
            status: Status::New,
            error: Value::EMPTY,
            source: Value::EMPTY,
            json: Value::EMPTY,
            synthetic: Box::new([]),
            loaded: Vec::new(),
            dfs_index: 0,
            dfs_ancestor: 0,
            has_tla: false,
            async_evaluation: false,
            async_order: 0,
            pending_async: 0,
            async_parents: Vec::new(),
            cycle_root: NO_MODULE,
            capability: None,
            awaiting: u32::MAX,
            tells_loader: false,
            host: Value::EMPTY,
            steps: false,
            owned: false,
        }
    }

    /// Whether this slot's module died with its realm.
    #[must_use]
    pub(crate) fn is_vacant(&self) -> bool {
        self.code.is_none()
    }
}

/// Modules.
impl Engine {
    /// Notes where a module's body stopped at an `await` ([`Engine::stalled_top_level_await`]).
    pub(crate) fn note_module_await(&mut self, code: CodeId, pc: usize) {
        let body = self.codes.get(code);
        let module = body.module.get();
        if module == NO_MODULE {
            return;
        }
        let at = body.spans.get(pc.saturating_sub(1)).unwrap_or(u32::MAX);
        if let Some(held) = self.modules.get_mut(module as usize)
            && held.code == code
        {
            held.awaiting = at;
        }
    }

    /// The error for a top-level `await` that never finished.
    ///
    /// `entry` is the module registered under that name, or else what it resolves to, so a host
    /// that names the module it ran asks its loader nothing more as the program ends.
    pub fn stalled_top_level_await(&mut self, entry: &str) -> Option<Value> {
        let root = if let Some(&root) = self.realm.modules.get(entry) {
            root
        } else {
            let full = self.resolve_module("", entry).ok()?;
            *self.realm.modules.get(&full)?
        };
        // Depth first, a module's dependencies before it.
        let mut visited = vec![false; self.modules.len()];
        let mut order = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if std::mem::replace(&mut visited[id as usize], true) {
                continue;
            }
            order.push(id);
            stack.extend(
                self.modules[id as usize]
                    .loaded
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&loaded| loaded != NO_MODULE),
            );
        }
        let id = order.into_iter().find(|&id| {
            let held = &self.modules[id as usize];
            held.status == Status::EvaluatingAsync
                && held.pending_async == 0
                && held.awaiting != u32::MAX
        })? as usize;
        let (code, at) = (self.modules[id].code, self.modules[id].awaiting);
        let error = self.plain_error("Top-level await promise never resolved");
        let source = self.codes.get(code).source;
        let guard = self.root(error);
        crate::builtins::error::keep_place(
            self,
            ObjectId::from_raw(error.as_handle()),
            source,
            at,
            at + 1,
        );
        self.unroot(guard);
        Some(error)
    }

    /// Runs a module, and everything it names, from a file.
    ///
    /// # Errors
    /// A `SyntaxError` for text that will not parse or names that will not link, whatever the host
    /// says when a file cannot be found, and whatever the bodies throw.
    pub fn run_module_file(&mut self, path: &str) -> JsResult {
        self.run_module_file_phase(path).1
    }

    /// As [`Engine::run_module_file`], and where it stopped.
    ///
    /// The three stages a module goes through, parsing, resolution and evaluation, are separate
    /// calls here, so saying which one ended it costs nothing.
    ///
    /// # Errors
    /// As [`Engine::run_module_file`].
    pub fn run_module_file_phase(&mut self, path: &str) -> (crate::eval::Phase, JsResult) {
        use crate::eval::Phase;
        // The entry module goes through the host's loader like any other.
        let full = match self.resolve_module("", path) {
            Ok(full) => full,
            Err(error) => return (Phase::Parse, Err(error)),
        };
        let source = match self.load_module_source(&full, "", path) {
            Ok(crate::host::Source::Module(source)) => source,
            Ok(crate::host::Source::ModuleFrom(source, origin)) => {
                self.source_origin = origin;
                source
            }
            // An entry point that is not a module is not something to run, there is no body.
            Ok(
                crate::host::Source::Value(_)
                | crate::host::Source::Exports(_)
                | crate::host::Source::Wasm(_),
            ) => {
                let message = format!("`{path}` is not a module");
                return (Phase::Parse, self.throw_type(&message));
            }
            Err(error) => return (Phase::Parse, Err(error)),
        };
        let id = match self.register_module(&full, &source, false) {
            Ok(id) => id,
            Err(error) => return (Phase::Parse, Err(error)),
        };
        // Everything this file names is loaded here too.
        if let Err(error) = self.load_dependencies(id, &full) {
            return (Phase::Resolution, Err(error));
        }
        // A link that fails is the entry's failure, which the loader hears as it hears one of an
        // `import()`, so it can say where the import that failed is.
        if let Err(error) = self.link_module(id) {
            self.report_import_failure(id, error);
            return (Phase::Resolution, Err(error));
        }
        let promise = match self.evaluate_module(id) {
            Ok(promise) => promise,
            Err(error) => return (Phase::Run, Err(error)),
        };
        // The jobs are drained here, the answer whatever the promise ended as. The loader hears
        // that the entry failed as it hears it of an import(), now or when it rejects later.
        self.run_jobs();
        let settled = match crate::builtins::settled_host_promise(self, promise) {
            // The host is answered the error, so the rejection is not also an unhandled one. A
            // promise still waiting is left alone, its rejection the host's only word of it.
            Some(Err(error)) => {
                crate::builtins::promise::mark_handled(self, promise);
                self.report_import_failure(id, error);
                Err(error)
            }
            Some(Ok(_)) => Ok(Value::UNDEFINED),
            None => {
                self.modules[id as usize].tells_loader = true;
                Ok(Value::UNDEFINED)
            }
        };
        (Phase::Run, settled)
    }

    /// Parses and registers one module, then everything it names.
    ///
    /// # Errors
    /// A `SyntaxError` for text that will not parse, and whatever the host says about a file it
    /// cannot produce.
    pub fn load_module(&mut self, specifier: &str, source: &str) -> JsResult<ModuleId> {
        self.load_module_bytes(specifier, source.as_bytes())
    }

    /// The same, for source that is not valid UTF-8.
    ///
    /// # Errors
    /// As [`Engine::load_module`].
    pub(crate) fn load_module_bytes(
        &mut self,
        specifier: &str,
        source: &[u8],
    ) -> JsResult<ModuleId> {
        self.register_module(specifier, source, true)
    }

    /// Both of the above, parse, compile, register, and, when asked, walk the imports.
    pub(crate) fn register_module(
        &mut self,
        specifier: &str,
        source: &[u8],
        with_dependencies: bool,
    ) -> JsResult<ModuleId> {
        self.register_module_owned(specifier, source, with_dependencies, false)
    }

    /// [`Engine::register_module`], an owned module a record of its own whatever its name, under
    /// a key no loader's answer can be, `\0` and its id.
    fn register_module_owned(
        &mut self,
        specifier: &str,
        source: &[u8],
        with_dependencies: bool,
        owned: bool,
    ) -> JsResult<ModuleId> {
        if !owned && let Some(&existing) = self.realm.modules.get(specifier) {
            return Ok(existing);
        }
        self.arm_stack_floor();
        // A module is called by the name it is registered under.
        let named = std::mem::replace(&mut self.source_name, specifier.to_string());
        let counted = crate::counters::enter(crate::counters::Phase::FrontEnd);
        let lazy = self.reads_lazily();
        let parsed = rockjumper_syntax::Parser::new(
            source,
            &mut self.interner,
            rockjumper_syntax::SourceKind::Module,
        )
        .lazy(lazy)
        .parse();
        if !parsed.errors.is_empty() {
            let error = self.parse_failure(&parsed.errors, source, crate::source::Held::Nothing);
            self.source_name = named;
            return Err(error);
        }
        let compiled = crate::compile::compile_module(self, parsed.ast, source);
        drop(counted);
        self.source_name = named;
        let (code, mut meta) = match compiled {
            Ok(pair) => pair,
            Err(error) => return Err(self.compile_failure(&error)),
        };
        // A name both imported and exported is the other module's to offer.
        redirect_reexported_imports(&mut meta);

        // A top-level `await` makes a module asynchronous, as the compiled body shows.
        let has_tla = self
            .codes
            .get(code)
            .instrs
            .contains(&crate::bytecode::Instr::Await);
        // A slot a dead realm's module left, or a new one, nothing can name a vacant slot's old
        // module, since only its realm's map did.
        let id = self
            .free_modules
            .pop()
            .unwrap_or(self.modules.len() as ModuleId);
        self.stamp_module(code, id);
        let requests = meta.requests.clone();
        let module = Module {
            realm: self.realm_index,
            specifier: specifier.to_string(),
            code,
            meta,
            scope: ScopeId::NONE,
            namespace: ObjectId::NONE,
            deferred_namespace: ObjectId::NONE,
            meta_object: ObjectId::NONE,
            status: Status::New,
            error: Value::EMPTY,
            source: Value::EMPTY,
            json: Value::EMPTY,
            synthetic: Box::new([]),
            loaded: vec![NO_MODULE; requests.len()],
            dfs_index: 0,
            dfs_ancestor: 0,
            has_tla,
            async_evaluation: false,
            async_order: 0,
            pending_async: 0,
            async_parents: Vec::new(),
            cycle_root: id,
            capability: None,
            awaiting: u32::MAX,
            tells_loader: false,
            host: Value::EMPTY,
            steps: false,
            owned: false,
        };
        if (id as usize) < self.modules.len() {
            self.modules[id as usize] = module;
        } else {
            self.modules.push(module);
        }
        self.modules[id as usize].owned = owned;
        let key = if owned {
            format!("\0{id}")
        } else {
            specifier.to_string()
        };
        std::sync::Arc::make_mut(&mut self.realm.modules).insert(key, id);

        if !with_dependencies {
            return Ok(id);
        }
        self.load_dependencies(id, specifier)?;
        Ok(id)
    }

    /// Everything a registered module names, loaded and registered, depth first.
    ///
    /// # Errors
    /// Whatever the host says of a module it cannot produce, or a `SyntaxError` for one that will
    /// not parse.
    pub(crate) fn load_dependencies(&mut self, id: ModuleId, specifier: &str) -> JsResult<()> {
        let requests = self.modules[id as usize].meta.requests.clone();
        for (at, request) in requests.iter().enumerate() {
            match self.load_request(specifier, request) {
                Ok(child) => self.modules[id as usize].loaded[at] = child,
                // A module that could not be loaded whole is no module.
                Err(error) => {
                    std::sync::Arc::make_mut(&mut self.realm.modules).remove(specifier);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Whether `source` parses as a module, nothing registered, compiled or run.
    ///
    /// What a host asks to tell a module from a script by its syntax, for a file whose type
    /// nothing states.
    #[must_use]
    pub fn parses_as_module(&mut self, source: &str) -> bool {
        let lazy = self.reads_lazily();
        rockjumper_syntax::Parser::new(
            source.as_bytes(),
            &mut self.interner,
            rockjumper_syntax::SourceKind::Module,
        )
        .lazy(lazy)
        .parse()
        .errors
        .is_empty()
    }

    /// Parses and registers one module and nothing else, its requests unfilled.
    ///
    /// For a host that links the graph itself ([`Engine::supply_module`]).
    ///
    /// # Errors
    /// A `SyntaxError` for text that will not parse.
    pub fn compile_module(&mut self, specifier: &str, source: &str) -> JsResult<ModuleId> {
        self.register_module(specifier, source.as_bytes(), false)
    }

    /// [`Engine::compile_module`], the module a record of its own, as node's `vm.SourceTextModule`
    /// makes one. Two of one name are two modules, no loader's answer names it, and its
    /// `import.meta` has no `url`, the hook being told `\0` and its id for its name
    /// ([`Engine::set_import_meta_hook`]), so the host can find what it keeps for it
    /// ([`Engine::module_data`]).
    ///
    /// # Errors
    /// A `SyntaxError` for text that will not parse.
    pub fn compile_host_module(&mut self, name: &str, source: &str) -> JsResult<ModuleId> {
        self.register_module_owned(name, source.as_bytes(), false, true)
    }

    /// Keeps `value` for module `id`, which the collector holds as long as the module lives.
    ///
    /// For a synthetic module the steps are kept here, and this replaces them.
    pub fn set_module_data(&mut self, id: ModuleId, value: Value) {
        self.door(value);
        if let Some(module) = self.modules.get_mut(id as usize) {
            module.host = value;
            module.steps = false;
        }
    }

    /// What the host keeps for module `id`, `undefined` where it keeps nothing.
    #[must_use]
    pub fn module_data(&self, id: ModuleId) -> Value {
        match self.modules.get(id as usize) {
            Some(module) if !module.host.is_empty() => module.host,
            _ => Value::UNDEFINED,
        }
    }

    /// A synthetic module record, as node's `vm.SyntheticModule` makes one, each name a binding
    /// of its own, `undefined` until [`Engine::set_synthetic_export`] sets it, and `steps` called
    /// when the graph is evaluated, where a body would run, a throw failing the module.
    ///
    /// For a host that links the graph itself ([`Engine::supply_module`]), as
    /// [`Engine::compile_module`].
    ///
    /// # Errors
    /// Only from compiling the placeholder that holds the bindings, which takes any name.
    pub fn create_synthetic_module(
        &mut self,
        specifier: &str,
        names: &[String],
        steps: Value,
    ) -> JsResult<ModuleId> {
        use std::fmt::Write as _;
        self.door(steps);
        // A `var` each, which linking makes `undefined`, so a name read before it is set is that.
        let mut text = String::new();
        for at in 0..names.len() {
            write!(text, "var __export{at};").expect("a String takes every write");
        }
        if !names.is_empty() {
            text.push_str("export {");
            for (at, name) in names.iter().enumerate() {
                let quoted = quoted_name(name);
                write!(
                    text,
                    "{}__export{at} as \"{quoted}\"",
                    if at == 0 { " " } else { ", " }
                )
                .expect("a String takes every write");
            }
            text.push_str(" };");
        }
        let guard = self.root(steps);
        let made = self.register_module_owned(specifier, text.as_bytes(), false, true);
        self.unroot(guard);
        let id = made?;
        self.modules[id as usize].host = steps;
        self.modules[id as usize].steps = true;
        Ok(id)
    }

    /// Sets a synthetic module's export `name` to `value`, live for every module importing it.
    ///
    /// The name is matched as the host gave it, whatever the placeholder's text escaped of it.
    ///
    /// False where the module is no linked synthetic one or exports no such name.
    pub fn set_synthetic_export(&mut self, id: ModuleId, name: &str, value: Value) -> bool {
        self.door(value);
        let Some(module) = self.modules.get(id as usize) else {
            return false;
        };
        if !module.steps || module.scope.is_none() {
            return false;
        }
        let Some(slot) = module
            .meta
            .local_exports
            .iter()
            .find(|export| export.name == name)
            .map(|export| export.slot)
        else {
            return false;
        };
        let scope = module.scope;
        self.scopes.get_mut(scope).values[slot as usize] = value;
        true
    }

    /// What a module imports, in first-written order, specifier, attributes and phase.
    #[must_use]
    pub fn module_requests(&self, id: ModuleId) -> Vec<(String, String, &'static str)> {
        let Some(module) = self.modules.get(id as usize) else {
            return Vec::new();
        };
        module
            .meta
            .requests
            .iter()
            .map(|request| {
                let phase = match request.phase {
                    ImportPhase::Source => "source",
                    ImportPhase::Defer => "defer",
                    ImportPhase::Evaluation => "",
                };
                (request.specifier.clone(), request.kind.clone(), phase)
            })
            .collect()
    }

    /// Every key and value each of a module's requests was written with, in the order of
    /// [`Engine::module_requests`], each request's by key, as V8 keeps them.
    #[must_use]
    pub fn module_request_attributes(&self, id: ModuleId) -> Vec<Vec<(String, String)>> {
        let Some(module) = self.modules.get(id as usize) else {
            return Vec::new();
        };
        module
            .meta
            .requests
            .iter()
            .map(|request| request.attributes.clone())
            .collect()
    }

    /// Answers one of a module's requests with the module that satisfies it.
    ///
    /// `false` for an index naming no request, a module already linked, or an id naming none.
    pub fn supply_module(&mut self, id: ModuleId, at: usize, child: ModuleId) -> bool {
        if child as usize >= self.modules.len() {
            return false;
        }
        let Some(module) = self.modules.get_mut(id as usize) else {
            return false;
        };
        if !matches!(module.status, Status::New) || at >= module.loaded.len() {
            return false;
        }
        module.loaded[at] = child;
        true
    }

    /// Whether evaluating a linked module would wait.
    #[must_use]
    pub fn module_graph_has_top_level_await(&self, id: ModuleId) -> bool {
        self.walk_module_graph(id, |module| module.has_tla)
    }

    /// What each module of `id`'s graph whose own top level has an `await` is registered under.
    ///
    /// In the order node's `findModulesWithTopLevelAwait` finds them, the root first, then the
    /// last request's graph before the one of the request before it, for the locations
    /// `--experimental-print-required-tla` reports when `require` refuses such a graph.
    #[must_use]
    pub fn module_graph_top_level_awaits(&self, id: ModuleId) -> Vec<String> {
        let mut found = Vec::new();
        self.walk_module_graph(id, |module| {
            if module.has_tla {
                found.push(module.specifier.clone());
            }
            false
        });
        found
    }

    /// Visits each module reachable from `id` once, depth first from the last request, until
    /// `stop` answers true, and answers whether it did.
    fn walk_module_graph(&self, id: ModuleId, mut stop: impl FnMut(&Module) -> bool) -> bool {
        let mut seen = vec![false; self.modules.len()];
        let mut pending = vec![id];
        while let Some(at) = pending.pop() {
            let Some(module) = self.modules.get(at as usize) else {
                continue;
            };
            if std::mem::replace(&mut seen[at as usize], true) {
                continue;
            }
            if stop(module) {
                return true;
            }
            pending.extend_from_slice(&module.loaded);
        }
        false
    }

    /// Where a module is in its life, as `unlinked`, `linked`, `evaluated` or `errored`.
    ///
    /// Between them `linking`, `evaluating` and `evaluating-async`.
    #[must_use]
    pub fn module_status(&self, id: ModuleId) -> &'static str {
        let Some(module) = self.modules.get(id as usize) else {
            return "unlinked";
        };
        if !module.error.is_empty() {
            return "errored";
        }
        match module.status {
            Status::New => "unlinked",
            Status::Linking => "linking",
            Status::Linked => "linked",
            Status::Evaluating => "evaluating",
            Status::EvaluatingAsync => "evaluating-async",
            Status::Evaluated => "evaluated",
        }
    }

    /// What a module that failed threw, or `undefined` for one that did not.
    #[must_use]
    pub fn module_error(&self, id: ModuleId) -> Value {
        match self.modules.get(id as usize) {
            Some(module) if !module.error.is_empty() => module.error,
            _ => Value::UNDEFINED,
        }
    }

    /// Registers a module the host provides, for the source phase.
    #[expect(
        clippy::missing_panics_doc,
        reason = "the placeholder is an empty module, which always parses and compiles"
    )]
    pub fn define_module_source(&mut self, specifier: &str, source: Value) {
        self.door(source);
        let guard = self.root(source);
        let made = self.load_module(specifier, "");
        self.unroot(guard);
        let id = made.expect("an empty module parses and compiles");
        self.modules[id as usize].source = source;
        std::sync::Arc::make_mut(&mut self.realm.host_modules).insert(specifier.to_string(), id);
    }

    /// One `import "…"`, resolved against the module that wrote it and loaded.
    fn load_request(
        &mut self,
        referrer: &str,
        request: &crate::compile::Request,
    ) -> JsResult<ModuleId> {
        // A specifier the host has claimed is not a path and is not resolved against one.
        if let Some(&held) = self.realm.host_modules.get(&request.specifier) {
            return Ok(held);
        }
        let resolved = self.resolve_module_of_kind(referrer, &request.specifier, &request.kind)?;
        self.load_of_kind(&resolved.name, &resolved.kind, &request.specifier)
    }

    /// Loads one resolved path as whatever `with { type: … }` asked for.
    ///
    /// What was asked for is part of the identity, the same file imported as JSON and as a module
    /// is two module records, and only one of them is a module.
    ///
    /// # Errors
    /// A `TypeError` if the file cannot be read or the kind is one this host does not load, and a
    /// `SyntaxError` if what was read does not parse.
    fn load_of_kind(&mut self, resolved: &str, kind: &str, wrote: &str) -> JsResult<ModuleId> {
        let key = module_key(resolved, kind);
        if let Some(&existing) = self.realm.modules.get(&key) {
            return Ok(existing);
        }
        // What the text is, and what kind of module it makes, are the host's two answers. See
        // `crate::host::loader`.
        match self.load_module_source(resolved, kind, wrote)? {
            crate::host::Source::Module(source) => self.load_module_bytes(&key, &source),
            crate::host::Source::ModuleFrom(source, origin) => {
                // Its origin is its source's, which every body compiled from it keeps.
                let before = std::mem::replace(&mut self.source_origin, origin);
                let made = self.load_module_bytes(&key, &source);
                self.source_origin = before;
                made
            }
            crate::host::Source::Value(value) => self.synthetic_module(&key, value),
            crate::host::Source::Exports(exports) => self.synthetic_exports(&key, exports),
            crate::host::Source::Wasm(bytes) => self.wasm_module(&key, bytes),
        }
    }

    /// A WebAssembly module, an empty module whose source is its `WebAssembly.Module`.
    ///
    /// Only the source phase takes it ([`WASM_ONLY_SOURCE`]).
    ///
    /// # Errors
    /// The `CompileError` of bytes that are no module.
    pub(crate) fn wasm_module(&mut self, key: &str, bytes: Vec<u8>) -> JsResult<ModuleId> {
        let source = crate::builtins::wasm::module_of(self, bytes)?;
        let guard = self.root(source);
        let made = self.load_module(key, "");
        self.unroot(guard);
        let id = made?;
        self.modules[id as usize].source = source;
        Ok(id)
    }

    /// Whether a module is a WebAssembly module ([`Engine::wasm_module`]).
    fn is_wasm(&self, id: ModuleId) -> bool {
        crate::builtins::wasm::module_index(self, self.modules[id as usize].source).is_some()
    }

    /// A module whose names and values the host supplies, a placeholder exporting each.
    ///
    /// # Errors
    /// Only from compiling the placeholder, which cannot fail.
    pub(crate) fn synthetic_exports(
        &mut self,
        key: &str,
        exports: Vec<(String, Value)>,
    ) -> JsResult<ModuleId> {
        use std::fmt::Write as _;
        let mut text = String::new();
        for at in 0..exports.len() {
            write!(text, "let __export{at};").expect("a String takes every write");
        }
        text.push_str("export {");
        for (at, (name, _)) in exports.iter().enumerate() {
            // A string literal with only what JSON escapes, which a module's export name accepts.
            let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
            write!(
                text,
                "{}__export{at} as \"{quoted}\"",
                if at == 0 { " " } else { ", " }
            )
            .expect("a String takes every write");
        }
        text.push_str(" };");
        let values: Vec<Value> = exports.iter().map(|(_, value)| *value).collect();
        let guard = self.root_all(&values);
        let made = self.load_module(key, &text);
        self.unroot(guard);
        let id = made?;
        self.modules[id as usize].synthetic = exports.into_boxed_slice();
        Ok(id)
    }

    /// A module that is one `default` export and nothing else.
    ///
    /// The body compiled for it is a placeholder the evaluation never runs, the value is put into
    /// the binding directly, which is what a synthetic module record amounts to here.
    ///
    /// # Errors
    /// Only from compiling the placeholder, which cannot fail.
    pub(crate) fn synthetic_module(&mut self, key: &str, value: Value) -> JsResult<ModuleId> {
        let guard = self.root(value);
        let made = self.load_module(key, "export default null;");
        self.unroot(guard);
        let id = made?;
        self.modules[id as usize].json = value;
        Ok(id)
    }

    /// `Module.Link()`, building every environment in the graph and matching every name.
    ///
    /// # Errors
    /// A `SyntaxError` naming the first import that does not resolve, and a `TypeError` for a
    /// request no module was supplied for or an id naming no module.
    pub fn link_module(&mut self, id: ModuleId) -> JsResult<()> {
        if id as usize >= self.modules.len() {
            return self.throw_type("no module has that id");
        }
        let mut stack = Vec::new();
        let mut index = 0;
        self.link_answers.clear();
        let linked = self.inner_link(id, &mut stack, &mut index);
        self.link_answers = FxHashMap::default();
        match linked {
            Ok(()) => Ok(()),
            Err(error) => {
                // A failed link leaves nothing half-built, every module the walk touched goes back
                // to where it was, so that a second attempt is a fresh one.
                for held in stack {
                    let module = &mut self.modules[held as usize];
                    module.status = Status::New;
                    module.scope = ScopeId::NONE;
                }
                Err(error)
            }
        }
    }

    /// `InnerModuleLinking`.
    fn inner_link(
        &mut self,
        id: ModuleId,
        stack: &mut Vec<ModuleId>,
        index: &mut u32,
    ) -> JsResult<()> {
        // A module a level, and an import chain is as long as a program writes it.
        if !self.stack_left() {
            return Err(self.stack_overflow());
        }
        match self.modules[id as usize].status {
            Status::New => {}
            _ => return Ok(()),
        }
        {
            let module = &mut self.modules[id as usize];
            module.status = Status::Linking;
            module.dfs_index = *index;
            module.dfs_ancestor = *index;
        }
        *index += 1;
        stack.push(id);

        let children = self.modules[id as usize].loaded.clone();
        for (request, child) in (0..).zip(children) {
            if child == NO_MODULE {
                let specifier = self.request_specifier(id, request);
                return self.throw_type(&format!("no module was supplied for '{specifier}'"));
            }
            if self.is_wasm(child)
                && self.modules[id as usize].meta.requests[request as usize].phase
                    != ImportPhase::Source
            {
                return Err(self.plain_error(WASM_ONLY_SOURCE));
            }
            self.inner_link(child, stack, index)?;
            if self.modules[child as usize].status == Status::Linking {
                let lowest = self.modules[child as usize].dfs_ancestor;
                let module = &mut self.modules[id as usize];
                module.dfs_ancestor = module.dfs_ancestor.min(lowest);
            }
        }

        self.initialize_environment(id)?;

        let module = &self.modules[id as usize];
        if module.dfs_ancestor == module.dfs_index {
            // The root of a strongly connected component, everything above it on the stack was
            // reached from it and can reach it back, so the whole cycle is linked together.
            while let Some(held) = stack.pop() {
                self.modules[held as usize].status = Status::Linked;
                if held == id {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `InitializeEnvironment`, a module's environment, built the first time anything asks.
    fn module_scope(&mut self, id: ModuleId) -> ScopeId {
        let held = self.modules[id as usize].scope;
        if held.is_some() {
            return held;
        }
        let code = self.modules[id as usize].code;
        let shape = self.codes.get(code).module_scope;
        let scope = if shape == u32::MAX {
            // A module with no bindings at all still has an environment. It is empty.
            self.new_engine_scope(ScopeId::NONE, true)
        } else {
            self.new_scope(ScopeId::NONE, code, shape)
        };
        let size = self.scopes.get(scope).values.len();
        self.scopes.get_mut(scope).set_links(vec![Link::OWN; size]);
        self.modules[id as usize].scope = scope;
        scope
    }

    /// The `SyntaxError` for a name a module cannot give.
    fn link_error(&mut self, template: crate::message::Message, args: &[&str], at: Entry) -> Value {
        let error = self.error_from(crate::realm::NativeError::Syntax, template, args);
        let source = self.codes.get(self.modules[at.module as usize].code).source;
        let guard = self.root(error);
        crate::builtins::error::keep_place(
            self,
            ObjectId::from_raw(error.as_handle()),
            source,
            at.at.0,
            at.at.1,
        );
        self.unroot(guard);
        error
    }

    /// The specifier a module wrote for one of its requests.
    fn request_specifier(&self, id: ModuleId, request: u32) -> String {
        self.modules[id as usize].meta.requests[request as usize]
            .specifier
            .clone()
    }

    /// What a requested module offers under a name.
    fn resolve_import_for_link(
        &mut self,
        import: Import<'_>,
        loc: Entry,
        must_resolve: bool,
        seen: &mut Seen,
    ) -> Result<Option<Resolution>, Value> {
        let Import {
            id,
            request,
            imported,
            phase,
        } = import;
        let from = self.modules[id as usize].loaded[request as usize];
        if from == NO_MODULE {
            return Ok(None);
        }
        if phase == ImportPhase::Source {
            return Ok(Some(Resolution::Source(from)));
        }
        match imported {
            None => {
                let deferred = self.modules[id as usize].meta.requests[request as usize].phase
                    == ImportPhase::Defer;
                Ok(Some(Resolution::Namespace(from, deferred)))
            }
            Some(name) => {
                let specifier = self.request_specifier(id, request);
                self.resolve_export_for_link(from, &specifier, name, loc, must_resolve, seen)
            }
        }
    }

    /// Which module's binding a name is for linking.
    ///
    /// Each answer is kept for the rest of the link, so a chain of re-exports is walked once.
    fn resolve_export_for_link(
        &mut self,
        id: ModuleId,
        specifier: &str,
        name: &str,
        loc: Entry,
        must_resolve: bool,
        seen: &mut Seen,
    ) -> Result<Option<Resolution>, Value> {
        if let Some(&found) = self.link_answers.get(&id).and_then(|names| names.get(name)) {
            return Ok(Some(found));
        }
        // A module a level, a chain of re-exports being as long as a program writes it.
        if !self.stack_left() {
            return Err(self.stack_overflow());
        }
        let found =
            self.resolve_export_for_link_once(id, specifier, name, loc, must_resolve, seen)?;
        if let Some(found) = found {
            self.link_answers
                .entry(id)
                .or_default()
                .insert(name.to_string(), found);
        }
        Ok(found)
    }

    /// [`Engine::resolve_export_for_link`] of a name not answered yet.
    fn resolve_export_for_link_once(
        &mut self,
        id: ModuleId,
        specifier: &str,
        name: &str,
        loc: Entry,
        must_resolve: bool,
        seen: &mut Seen,
    ) -> Result<Option<Resolution>, Value> {
        // The one entry looked up in place, not the module's lists copied, a step at a time through
        // a module that exports hundreds.
        let meta = &self.modules[id as usize].meta;
        if let Some(entry) = meta.local_export(name) {
            return Ok(Some(Resolution::Binding(id, entry.slot)));
        }
        // A name asked for again while it is being found is a cycle.
        let names = seen.entry(id).or_default();
        if names.iter().any(|held| held == name) {
            if must_resolve {
                return Err(self.link_error(
                    crate::message::Message::CyclicModuleDependency,
                    &[name, specifier],
                    loc,
                ));
            }
            return Ok(None);
        }
        names.push(name.to_string());
        let indirect = self.modules[id as usize]
            .meta
            .indirect_export(name)
            .map(|entry| (entry.at, entry.request, entry.import.clone(), entry.phase));
        if let Some((at, request, imported, phase)) = indirect {
            let at = Entry { module: id, at };
            let import = Import {
                id,
                request,
                imported: imported.as_deref(),
                phase,
            };
            return self.resolve_import_for_link(import, at, must_resolve, seen);
        }
        // `export *` never re-exports a default. Naming one has to be written out.
        if name != "default" {
            let stars: Vec<StarExport> = self.modules[id as usize].meta.star_exports.clone();
            let mut unique: Option<Resolution> = None;
            for star in stars {
                let at = Entry {
                    module: id,
                    at: star.at,
                };
                let import = Import {
                    id,
                    request: star.request,
                    imported: Some(name),
                    phase: ImportPhase::Evaluation,
                };
                if let Some(found) = self.resolve_import_for_link(import, at, false, seen)? {
                    match unique {
                        None => unique = Some(found),
                        Some(held) if held != found => {
                            return Err(self.link_error(
                                crate::message::Message::AmbiguousExport,
                                &[specifier, name],
                                loc,
                            ));
                        }
                        Some(_) => {}
                    }
                }
            }
            if unique.is_some() {
                return Ok(unique);
            }
        }
        if must_resolve {
            return Err(self.link_error(
                crate::message::Message::UnresolvableExport,
                &[specifier, name],
                loc,
            ));
        }
        Ok(None)
    }

    fn initialize_environment(&mut self, id: ModuleId) -> JsResult<()> {
        let scope = self.module_scope(id);

        let imports: Vec<ImportEntry> = self.modules[id as usize].meta.imports.clone();
        for entry in &imports {
            let from = self.modules[id as usize].loaded[entry.request as usize];
            if from == NO_MODULE {
                continue;
            }
            let phase = self.modules[id as usize].meta.requests[entry.request as usize].phase;
            // A source-phase import of a JavaScript module has no source to give.
            if phase == ImportPhase::Source {
                let source = self.modules[from as usize].source;
                if source.is_empty() {
                    return Err(self
                        .syntax_error("this module has no source phase representation to import"));
                }
                self.scopes.get_mut(scope).values[entry.slot as usize] = source;
                continue;
            }
            let Some(name) = &entry.name else {
                // `import * as ns from "m"`, an ordinary binding holding the namespace object, the
                // deferred one when the request that brought it here was deferred.
                let namespace = self.namespace_of_phase(from, phase == ImportPhase::Defer);
                self.scopes.get_mut(scope).values[entry.slot as usize] = namespace;
                continue;
            };
            let at = Entry {
                module: id,
                at: entry.at,
            };
            let import = Import {
                id,
                request: entry.request,
                imported: Some(name),
                phase,
            };
            let resolved = self.resolve_import_for_link(import, at, true, &mut Seen::default())?;
            match resolved.unwrap_or(Resolution::Missing) {
                // The binding stays where it is and this module points at it, which is what makes
                // an import live.
                Resolution::Binding(owner, slot) => {
                    let target = self.module_scope(owner);
                    if let Some(link) = self.scopes.get_mut(scope).link_mut(entry.slot as usize) {
                        *link = Link {
                            scope: target,
                            index: slot,
                        };
                    }
                }
                Resolution::Namespace(owner, deferred) => {
                    let namespace = self.namespace_of_phase(owner, deferred);
                    self.scopes.get_mut(scope).values[entry.slot as usize] = namespace;
                }
                Resolution::Source(owner) => {
                    let source = self.modules[owner as usize].source;
                    if source.is_empty() {
                        return Err(self.syntax_error(
                            "this module has no source phase representation to import",
                        ));
                    }
                    self.scopes.get_mut(scope).values[entry.slot as usize] = source;
                }
                Resolution::Ambiguous | Resolution::Missing => {
                    let specifier = self.request_specifier(id, entry.request);
                    return Err(self.link_error(
                        crate::message::Message::UnresolvableExport,
                        &[&specifier, name],
                        at,
                    ));
                }
            }
        }
        // Every indirect export has to name something, and this is where saying so is a syntax
        // error rather than a surprise later.
        let indirect: Vec<IndirectExport> = self.modules[id as usize].meta.indirect_exports.clone();
        for entry in &indirect {
            let at = Entry {
                module: id,
                at: entry.at,
            };
            self.resolve_export_for_link(id, "", &entry.name, at, true, &mut Seen::default())?;
        }
        // The declarations run now, before any module in the graph is evaluated.
        self.run_module_declarations(id)?;
        Ok(())
    }

    /// Runs the prologue the compiler put in front of a module's body.
    ///
    /// It cannot throw, it makes closures and writes `undefined` into slots, and nothing it
    /// contains can call anything.
    fn run_module_declarations(&mut self, id: ModuleId) -> JsResult<()> {
        let (code, scope) = {
            let module = &self.modules[id as usize];
            (module.code, module.scope)
        };
        if self.codes.get(code).hoist_end == 0 {
            return Ok(());
        }
        let entry = self.frames.len();
        let args_base = self.stack_top + 2;
        self.reserve(2);
        self.stack[args_base - 2] = Value::UNDEFINED;
        self.stack[args_base - 1] = Value::UNDEFINED;
        self.stack_top = args_base;
        // In the module's own realm, whoever asked for the graph to be linked.
        let realm = self.modules[id as usize].realm;
        let held = self.enter_realm(realm);
        self.push_frame(
            code,
            Value::UNDEFINED,
            ObjectId::NONE,
            scope,
            Value::UNDEFINED,
            args_base,
            0,
            realm,
        );
        self.frames.last_mut().expect("just pushed").pc = 0;
        let ran = self.execute(entry);
        self.enter_realm(held);
        ran?;
        Ok(())
    }

    /// `ResolveExport`, which module's binding a name really is, changing nothing.
    ///
    /// Walked with a list of its own rather than the machine stack, a chain of re-exports being as
    /// long as a program writes it.
    pub(crate) fn resolve_export(
        &self,
        id: ModuleId,
        name: &str,
        visited: &mut FxHashSet<(ModuleId, String)>,
    ) -> Resolution {
        // The `export *`s being asked, innermost last, each with the name asked of it, the next star
        // and what its stars answered so far.
        let mut walks: Vec<StarWalk> = Vec::new();
        let mut next = Ask::Name(id, name.to_string());
        loop {
            next = match next {
                Ask::Name(module, name) => match self.resolve_step(module, &name, visited) {
                    Step::Answer(found) => Ask::Answered(found),
                    Step::Follow(from, inner) => Ask::Name(from, inner),
                    Step::Stars => {
                        walks.push(StarWalk {
                            module,
                            name,
                            star: 0,
                            found: Resolution::Missing,
                        });
                        self.next_star(&mut walks)
                    }
                },
                Ask::Answered(found) => {
                    let Some(walk) = walks.last_mut() else {
                        return found;
                    };
                    match (found, walk.found) {
                        (Resolution::Ambiguous, _) => {
                            walks.pop();
                            Ask::Answered(Resolution::Ambiguous)
                        }
                        (Resolution::Missing, _) => self.next_star(&mut walks),
                        (found, Resolution::Missing) => {
                            walk.found = found;
                            self.next_star(&mut walks)
                        }
                        // Two stars offering the same name is only an error if they are different
                        // bindings, re-exporting the same module twice is not ambiguous.
                        (found, held) if held != found => {
                            walks.pop();
                            Ask::Answered(Resolution::Ambiguous)
                        }
                        _ => self.next_star(&mut walks),
                    }
                }
            };
        }
    }

    /// What every name a module's `export *`s offer resolves to, in one walk rather than one a name.
    ///
    /// Where the stars below form a tree of modules that export only their own bindings,
    /// `ResolveExport` of a name finds each module that binds it with no module above it on the way
    /// binding it too, one such module being the answer and two an ambiguity. `None` where the stars
    /// reach a module twice or reach one with an indirect export, whose answers need the walk a name.
    /// A name the module exports itself is not answered here.
    fn star_tree_answers(&self, id: ModuleId) -> Option<FxHashMap<String, Resolution>> {
        let mut answers: FxHashMap<String, Resolution> = FxHashMap::default();
        let mut seen: FxHashSet<ModuleId> = FxHashSet::default();
        seen.insert(id);
        // How many modules on the way down bind a name, each hiding it from the modules below.
        let mut hidden: FxHashMap<&str, u32> = FxHashMap::default();
        let names = |module: ModuleId| {
            self.modules[module as usize]
                .meta
                .local_exports
                .iter()
                .map(|entry| entry.name.as_str())
        };
        // Each module whose stars are being walked, and the next star.
        let mut walks: Vec<(ModuleId, usize)> = vec![(id, 0)];
        while let Some((module, star)) = walks.last_mut() {
            let held = &self.modules[*module as usize];
            let Some(next) = held.meta.star_exports.get(*star) else {
                let done = *module;
                walks.pop();
                if done != id {
                    for name in names(done) {
                        if let Some(count) = hidden.get_mut(name) {
                            *count -= 1;
                        }
                    }
                }
                continue;
            };
            *star += 1;
            let from = held.loaded[next.request as usize];
            if from == NO_MODULE {
                continue;
            }
            let child = &self.modules[from as usize];
            if !seen.insert(from) || !child.meta.indirect_exports.is_empty() {
                return None;
            }
            for entry in &child.meta.local_exports {
                if entry.name != "default"
                    && hidden
                        .get(entry.name.as_str())
                        .is_none_or(|&count| count == 0)
                {
                    answers
                        .entry(entry.name.clone())
                        .and_modify(|found| *found = Resolution::Ambiguous)
                        .or_insert(Resolution::Binding(from, entry.slot));
                }
            }
            for name in names(from) {
                *hidden.entry(name).or_insert(0) += 1;
            }
            walks.push((from, 0));
        }
        Some(answers)
    }

    /// One module's own answer for a name, or where to look next.
    fn resolve_step(
        &self,
        id: ModuleId,
        name: &str,
        visited: &mut FxHashSet<(ModuleId, String)>,
    ) -> Step {
        if !visited.insert((id, name.to_string())) {
            return Step::Answer(Resolution::Missing);
        }
        let meta = &self.modules[id as usize].meta;
        if let Some(entry) = meta.local_export(name) {
            return Step::Answer(Resolution::Binding(id, entry.slot));
        }
        if let Some(entry) = meta.indirect_export(name) {
            let from = self.modules[id as usize].loaded[entry.request as usize];
            if from == NO_MODULE {
                return Step::Answer(Resolution::Missing);
            }
            if entry.phase == ImportPhase::Source {
                return Step::Answer(Resolution::Source(from));
            }
            return match &entry.import {
                None => {
                    let phase = meta.requests[entry.request as usize].phase;
                    Step::Answer(Resolution::Namespace(from, phase == ImportPhase::Defer))
                }
                Some(inner) => Step::Follow(from, inner.clone()),
            };
        }
        // `export *` never re-exports a default. Naming one has to be written out.
        if name == "default" {
            return Step::Answer(Resolution::Missing);
        }
        Step::Stars
    }

    /// The innermost walk's next star to ask, or what its stars answered once all have.
    fn next_star(&self, walks: &mut Vec<StarWalk>) -> Ask {
        let walk = walks.last_mut().expect("a walk is being asked");
        let module = &self.modules[walk.module as usize];
        while let Some(star) = module.meta.star_exports.get(walk.star) {
            walk.star += 1;
            let from = module.loaded[star.request as usize];
            if from != NO_MODULE {
                return Ask::Name(from, walk.name.clone());
            }
        }
        let found = walk.found;
        walks.pop();
        Ask::Answered(found)
    }

    /// `GetExportedNames`, every name a module offers, in the order they were written.
    ///
    /// Its own names, then each star's, depth first, a star's `default` and a name already offered
    /// left out. Walked with a list of its own rather than the machine stack, `export *` chaining
    /// as many modules as a program writes.
    pub(crate) fn exported_names(&self, id: ModuleId) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut offered: FxHashSet<String> = FxHashSet::default();
        let mut seen: FxHashSet<ModuleId> = FxHashSet::default();
        seen.insert(id);
        // Each module whose stars are being walked, and the next star.
        let mut walks: Vec<(ModuleId, usize)> = vec![(id, 0)];
        let mut offer = |module: ModuleId, root: bool, names: &mut Vec<String>| {
            let meta = &self.modules[module as usize].meta;
            let own = meta.local_exports.iter().map(|entry| &entry.name);
            for name in own.chain(meta.indirect_exports.iter().map(|entry| &entry.name)) {
                if (root || name != "default") && offered.insert(name.clone()) {
                    names.push(name.clone());
                }
            }
        };
        offer(id, true, &mut names);
        while let Some((module, star)) = walks.last_mut() {
            let held = &self.modules[*module as usize];
            let Some(next) = held.meta.star_exports.get(*star) else {
                walks.pop();
                continue;
            };
            *star += 1;
            let from = held.loaded[next.request as usize];
            if from == NO_MODULE || !seen.insert(from) {
                continue;
            }
            offer(from, false, &mut names);
            walks.push((from, 0));
        }
        names
    }

    /// `Module.Evaluate()`, running every body in the graph, deepest first, into a promise.
    ///
    /// # Errors
    /// A `TypeError` for a module not linked or an id naming none, and what settling the promise
    /// throws, a termination or a host's promise hook. A module that throws rejects the promise
    /// instead.
    pub fn evaluate_module(&mut self, id: ModuleId) -> JsResult {
        match self.modules.get(id as usize).map(|module| module.status) {
            None => return self.throw_type("no module has that id"),
            Some(Status::New | Status::Linking) => {
                return self.throw_type("this module is not linked");
            }
            Some(_) => {}
        }
        // A graph already evaluated answers with the promise its cycle root is holding, so asking
        // twice does not run anything twice.
        let root = if matches!(
            self.modules[id as usize].status,
            Status::EvaluatingAsync | Status::Evaluated
        ) {
            self.modules[id as usize].cycle_root
        } else {
            id
        };
        if let Some((promise, ..)) = self.modules[root as usize].capability {
            return Ok(Value::object(promise.raw()));
        }
        let promise = crate::builtins::new_promise_for_host(self);
        // Two functions are made before this reaches the module's capability, and making a
        // function allocates. Held until it is somewhere the collector can see it.
        let guard = self.root_object(promise);
        let (resolve, reject) = crate::builtins::host_resolvers(self, promise);
        self.modules[root as usize].capability = Some((promise, resolve, reject));
        self.unroot(guard);

        let mut stack = Vec::new();
        let mut index = 0;
        match self.inner_evaluate(root, &mut stack, &mut index) {
            Err(error) => {
                // Everything the failed walk touched is finished, and finished with the same error,
                // one module in a cycle throwing takes the whole cycle with it.
                for held in stack {
                    let module = &mut self.modules[held as usize];
                    module.status = Status::Evaluated;
                    module.error = error;
                }
                let module = &mut self.modules[root as usize];
                module.status = Status::Evaluated;
                module.error = error;
                self.call(reject, Value::UNDEFINED, &[error])?;
            }
            Ok(()) => {
                if !self.modules[root as usize].async_evaluation {
                    self.call(resolve, Value::UNDEFINED, &[Value::UNDEFINED])?;
                }
            }
        }
        Ok(Value::object(promise.raw()))
    }

    /// `InnerModuleEvaluation`.
    fn inner_evaluate(
        &mut self,
        id: ModuleId,
        stack: &mut Vec<ModuleId>,
        index: &mut u32,
    ) -> JsResult<()> {
        // A module a level, and an import chain is as long as a program writes it.
        if !self.stack_left() {
            return Err(self.stack_overflow());
        }
        match self.modules[id as usize].status {
            Status::EvaluatingAsync | Status::Evaluated => {
                let error = self.modules[id as usize].error;
                return if error.is_empty() { Ok(()) } else { Err(error) };
            }
            Status::Evaluating => return Ok(()),
            _ => {}
        }
        {
            let module = &mut self.modules[id as usize];
            module.status = Status::Evaluating;
            module.dfs_index = *index;
            module.dfs_ancestor = *index;
            module.pending_async = 0;
        }
        *index += 1;
        stack.push(id);

        // A deferred ask loads and links, evaluating only the parts that wait.
        let children = self.modules[id as usize].loaded.clone();
        let mut evaluating: Vec<ModuleId> = Vec::with_capacity(children.len());
        for (at, child) in children.into_iter().enumerate() {
            if child == NO_MODULE {
                continue;
            }
            if self.modules[id as usize].meta.requests[at].phase == ImportPhase::Defer {
                for waiting in self.asynchronous_dependencies(child) {
                    if !evaluating.contains(&waiting) {
                        evaluating.push(waiting);
                    }
                }
            } else if !evaluating.contains(&child) {
                evaluating.push(child);
            }
        }
        for child in evaluating {
            self.inner_evaluate(child, stack, index)?;
            let child = if self.modules[child as usize].status == Status::Evaluating {
                let lowest = self.modules[child as usize].dfs_ancestor;
                let module = &mut self.modules[id as usize];
                module.dfs_ancestor = module.dfs_ancestor.min(lowest);
                child
            } else {
                // Outside this cycle, what matters is the root of *its* cycle, because that is what
                // carries the error and the waiting.
                let root = self.modules[child as usize].cycle_root;
                let error = self.modules[root as usize].error;
                if !error.is_empty() {
                    return Err(error);
                }
                root
            };
            if self.modules[child as usize].async_evaluation {
                self.modules[id as usize].pending_async += 1;
                self.modules[child as usize].async_parents.push(id);
            }
        }

        if self.modules[id as usize].pending_async > 0 || self.modules[id as usize].has_tla {
            let order = self.async_evaluation_order;
            self.async_evaluation_order += 1;
            let module = &mut self.modules[id as usize];
            module.async_evaluation = true;
            module.async_order = order;
            if self.modules[id as usize].pending_async == 0 {
                self.start_async_module(id)?;
            }
        } else {
            self.execute_module(id)?;
        }

        let module = &self.modules[id as usize];
        if module.dfs_ancestor == module.dfs_index {
            while let Some(held) = stack.pop() {
                let waiting = self.modules[held as usize].async_evaluation;
                let module = &mut self.modules[held as usize];
                module.status = if waiting {
                    Status::EvaluatingAsync
                } else {
                    Status::Evaluated
                };
                module.cycle_root = id;
                if held == id {
                    break;
                }
            }
        }
        Ok(())
    }

    /// `ExecuteAsyncModule`, start a module whose top level waits, and arrange to hear about it.
    fn start_async_module(&mut self, id: ModuleId) -> JsResult<()> {
        let (code, scope) = {
            let module = &self.modules[id as usize];
            (module.code, module.scope)
        };
        let entry_args = self.stack_top + 2;
        self.reserve(2);
        self.stack_top = entry_args;
        // In the module's own realm, whoever evaluates the graph, as a body that does not wait
        // runs. With no function to take a realm from, the generator takes the running one.
        let realm = self.modules[id as usize].realm;
        let held = self.enter_realm(realm);
        let started = self
            .make_generator(code, Value::UNDEFINED, ObjectId::NONE, scope, entry_args, 0)
            .map(|generator| self.start_async(ObjectId::from_raw(generator.as_handle())));
        self.enter_realm(held);
        let promise = started?;

        let on_ok = self.make_native("", 1, |engine, _, _| {
            let held = engine.slot_of_running("module")?;
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            engine.async_module_fulfilled(id)?;
            Ok(Value::UNDEFINED)
        });
        let on_err = self.make_native("", 1, |engine, _, args| {
            let held = engine.slot_of_running("module")?;
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            engine.async_module_rejected(id, Engine::arg(args, 0))?;
            Ok(Value::UNDEFINED)
        });
        let held = Value::from(id);
        self.set_internal_slot(on_ok, "module", held);
        self.set_internal_slot(on_err, "module", held);
        let target = ObjectId::from_raw(promise.as_handle());
        let (ok, err) = (Value::object(on_ok.raw()), Value::object(on_err.raw()));
        crate::builtins::host_then(self, target, ok, err);
        Ok(())
    }

    /// `AsyncModuleExecutionFulfilled`, a waiting module finished, so whatever waited on it may go.
    pub(crate) fn async_module_fulfilled(&mut self, id: ModuleId) -> JsResult<()> {
        if self.modules[id as usize].status == Status::Evaluated {
            return Ok(());
        }
        {
            let module = &mut self.modules[id as usize];
            module.async_evaluation = false;
            module.status = Status::Evaluated;
        }
        if let Some((_, resolve, _)) = self.modules[id as usize].capability {
            self.call(resolve, Value::UNDEFINED, &[Value::UNDEFINED])?;
        }
        // Everything above this module that was waiting only on it, in the order they started
        // waiting, which is the order their bodies must run in.
        let mut ready = Vec::new();
        self.gather_ancestors(id, &mut ready);
        ready.sort_by_key(|&held| self.modules[held as usize].async_order);
        for held in ready {
            if self.modules[held as usize].status == Status::Evaluated {
                continue;
            }
            if self.modules[held as usize].has_tla {
                self.start_async_module(held)?;
                continue;
            }
            if let Err(error) = self.execute_module(held) {
                self.async_module_rejected(held, error)?;
            } else {
                self.modules[held as usize].async_evaluation = false;
                self.modules[held as usize].status = Status::Evaluated;
                if let Some((_, resolve, _)) = self.modules[held as usize].capability {
                    self.call(resolve, Value::UNDEFINED, &[Value::UNDEFINED])?;
                }
            }
        }
        Ok(())
    }

    /// `GatherAvailableAncestors`, the modules that were waiting only on this one.
    ///
    /// Walked with a list of its own rather than the machine stack, the modules above being as
    /// many as a program chains.
    fn gather_ancestors(&mut self, id: ModuleId, ready: &mut Vec<ModuleId>) {
        let mut gathered: FxHashSet<ModuleId> = ready.iter().copied().collect();
        let mut below = vec![id];
        while let Some(id) = below.pop() {
            let parents = self.modules[id as usize].async_parents.clone();
            for parent in parents {
                if gathered.contains(&parent) {
                    continue;
                }
                let root = self.modules[parent as usize].cycle_root;
                if !self.modules[root as usize].error.is_empty() {
                    continue;
                }
                let pending = &mut self.modules[parent as usize].pending_async;
                if *pending == 0 {
                    continue;
                }
                *pending -= 1;
                if self.modules[parent as usize].pending_async == 0 {
                    gathered.insert(parent);
                    ready.push(parent);
                    if !self.modules[parent as usize].has_tla {
                        below.push(parent);
                    }
                }
            }
        }
    }

    /// `AsyncModuleExecutionRejected`, a waiting module threw, and everything above it is finished.
    ///
    /// Walked depth first with a list of its own rather than the machine stack, the modules above
    /// being as many as a program chains.
    pub(crate) fn async_module_rejected(&mut self, id: ModuleId, error: Value) -> JsResult<()> {
        // Each module whose parents are being told, and the next parent.
        let mut walks: Vec<(Vec<ModuleId>, usize)> = Vec::new();
        let mut next = Some(id);
        loop {
            if let Some(id) = next.take()
                && self.modules[id as usize].status != Status::Evaluated
            {
                {
                    let module = &mut self.modules[id as usize];
                    module.error = error;
                    module.status = Status::Evaluated;
                    module.async_evaluation = false;
                }
                if self.modules[id as usize].tells_loader {
                    self.report_import_failure(id, error);
                }
                // This module's own promise first and the ancestors' after, which is leaf to root,
                // what was waiting on this hears before what was waiting on that.
                if let Some((_, _, reject)) = self.modules[id as usize].capability {
                    self.call(reject, Value::UNDEFINED, &[error])?;
                }
                walks.push((self.modules[id as usize].async_parents.clone(), 0));
            }
            let Some((parents, at)) = walks.last_mut() else {
                return Ok(());
            };
            match parents.get(*at) {
                Some(&parent) => {
                    *at += 1;
                    next = Some(parent);
                }
                None => {
                    walks.pop();
                }
            }
        }
    }

    /// Runs one module's body, in its own environment, with no `this`.
    fn execute_module(&mut self, id: ModuleId) -> JsResult<()> {
        let (code, scope, json) = {
            let module = &self.modules[id as usize];
            (module.code, module.scope, module.json)
        };
        // A synthetic module of the host's own runs its steps in place of a body.
        if self.modules[id as usize].steps {
            let steps = self.modules[id as usize].host;
            self.call(steps, Value::UNDEFINED, &[])?;
            return Ok(());
        }
        // A synthetic module with names of its own has no body to run either, each binding is
        // filled with the value the host gave its name.
        if !self.modules[id as usize].synthetic.is_empty() {
            let fills: Vec<(u32, Value)> = {
                let module = &self.modules[id as usize];
                module
                    .synthetic
                    .iter()
                    .filter_map(|(name, value)| {
                        module
                            .meta
                            .local_exports
                            .iter()
                            .find(|export| export.name == *name)
                            .map(|export| (export.slot, *value))
                    })
                    .collect()
            };
            for (slot, value) in fills {
                self.scopes.get_mut(scope).values[slot as usize] = value;
            }
            return Ok(());
        }
        // A JSON module has no body to run, its one binding is filled in and that is the whole of
        // its evaluation.
        if !json.is_empty() {
            let slot = self.modules[id as usize]
                .meta
                .local_exports
                .iter()
                .find(|export| export.name == "default")
                .map_or(0, |export| export.slot);
            self.scopes.get_mut(scope).values[slot as usize] = json;
            return Ok(());
        }
        let entry = self.frames.len();
        let args_base = self.stack_top + 2;
        self.reserve(2);
        // The callee and receiver slots a module frame lacks are written.
        self.stack[args_base - 2] = Value::UNDEFINED;
        self.stack[args_base - 1] = Value::UNDEFINED;
        self.stack_top = args_base;
        // `this` at a module's top level is `undefined`, the body running in its module's realm.
        let realm = self.modules[id as usize].realm;
        let held = self.enter_realm(realm);
        self.push_frame(
            code,
            Value::UNDEFINED,
            ObjectId::NONE,
            scope,
            Value::UNDEFINED,
            args_base,
            0,
            realm,
        );
        let ran = self.execute(entry);
        self.enter_realm(held);
        ran?;
        Ok(())
    }

    /// `EvaluateSync`, running a deferred module's graph now.
    ///
    /// A graph that would wait is refused before anything runs.
    ///
    /// # Errors
    /// A `TypeError` for a graph that cannot run synchronously, and whatever the module threw.
    fn evaluate_sync(&mut self, id: ModuleId) -> JsResult<()> {
        let status = self.modules[id as usize].status;
        if !matches!(status, Status::Evaluated) && !self.ready_for_sync_execution(id) {
            return self.throw_type(
                "this module cannot be evaluated here: it waits, and a property read cannot",
            );
        }
        let promise = self.evaluate_module(id)?;
        // The graph was ready, so its promise is settled already.
        match crate::builtins::settled_host_promise(self, promise) {
            Some(Err(error)) => {
                crate::builtins::promise::mark_handled(self, promise);
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// `IsModuleSCCEvaluated`, whether this module's cycle has finished.
    fn cycle_evaluated(&self, id: ModuleId) -> bool {
        let root = self.modules[id as usize].cycle_root;
        let held = if root == NO_MODULE { id } else { root };
        matches!(self.modules[held as usize].status, Status::Evaluated)
    }

    /// `ReadyForSyncExecution`, whether evaluating this graph would have to wait for anything.
    ///
    /// Walked with a list of its own rather than the machine stack, an import chain being as long
    /// as a program writes it.
    fn ready_for_sync_execution(&self, id: ModuleId) -> bool {
        let mut seen: FxHashSet<ModuleId> = FxHashSet::default();
        let mut below = vec![id];
        while let Some(id) = below.pop() {
            if id == NO_MODULE || !seen.insert(id) {
                continue;
            }
            // Finished, whatever it did, it will not be done again.
            if self.cycle_evaluated(id) {
                continue;
            }
            // Running, or waiting on something, a read cannot join in and cannot wait.
            let module = &self.modules[id as usize];
            if matches!(module.status, Status::Evaluating | Status::EvaluatingAsync)
                || module.has_tla
            {
                return false;
            }
            below.extend(module.loaded.iter().rev().copied());
        }
        true
    }

    /// `GetModuleNamespace`, the object `import * as ns from "m"` binds.
    ///
    /// `undefined` for a module not linked or an id naming none.
    pub fn module_namespace(&mut self, id: ModuleId) -> Value {
        match self.modules.get(id as usize).map(|module| module.status) {
            None | Some(Status::New) => Value::UNDEFINED,
            Some(_) => self.namespace_of_phase(id, false),
        }
    }

    /// The namespace `import defer * as ns` binds, evaluating at the first name asked.
    pub(crate) fn deferred_namespace(&mut self, id: ModuleId) -> Value {
        self.namespace_of_phase(id, true)
    }

    fn namespace_of_phase(&mut self, id: ModuleId, deferred: bool) -> Value {
        let existing = if deferred {
            self.modules[id as usize].deferred_namespace
        } else {
            self.modules[id as usize].namespace
        };
        if existing.is_some() {
            return Value::object(existing.raw());
        }
        // Only the names that actually resolve are in it. A name two `export *`s disagree about is
        // not an error until something asks for it, and it is not there. What each resolves to is
        // kept, a linked graph's answers being fixed.
        let answers = self.star_tree_answers(id);
        let meta = &self.modules[id as usize].meta;
        let own: FxHashSet<&str> = meta
            .local_exports
            .iter()
            .map(|entry| entry.name.as_str())
            .chain(
                meta.indirect_exports
                    .iter()
                    .map(|entry| entry.name.as_str()),
            )
            .collect();
        let mut resolved: Vec<(String, Resolution)> = self
            .exported_names(id)
            .into_iter()
            .filter_map(|name| {
                let found = match &answers {
                    Some(answers) if !own.contains(name.as_str()) => {
                        answers.get(&name).copied().unwrap_or(Resolution::Missing)
                    }
                    _ => self.resolve_export(id, &name, &mut FxHashSet::default()),
                };
                (!matches!(found, Resolution::Ambiguous | Resolution::Missing))
                    .then_some((name, found))
            })
            .collect();
        // In code unit order, as `Array.prototype.sort` orders strings.
        resolved.sort_by(|(left, _), (right, _)| code_unit_order(left, right));
        let (names, bindings) = resolved.into_iter().unzip();

        let object = self.new_object(ObjectId::NONE);
        let state = NamespaceState {
            module: id,
            names,
            bindings,
            deferred,
        };
        let index = self.alloc_internal(Internal::Namespace(state));
        self.attach_internal(object, index);
        // The tag goes on before the object is closed, a namespace takes no new properties, and
        // that includes this one.
        let tag = PropertyKey::Symbol(self.realm.symbol(crate::realm::WellKnown::ToStringTag));
        let value = self.string_value(if deferred {
            "Deferred Module"
        } else {
            "Module"
        });
        let property =
            crate::ops::property::Property::data(value, crate::heap::shape::Attributes::NONE);
        let defined = self.ordinary_define_own_property(object, tag, property);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
        self.objects.get_mut(object).set_extensible(false);
        if deferred {
            self.modules[id as usize].deferred_namespace = object;
        } else {
            self.modules[id as usize].namespace = object;
        }
        Value::object(object.raw())
    }

    /// Which module a piece of code belongs to, if any.
    ///
    /// A linear walk, deliberately, it is asked only by `import()` and `import.meta`, both of which
    /// are rare, and a map would cost every module a hash entry to save nothing measurable.
    pub(crate) fn module_of_code(&self, code: CodeId) -> ModuleId {
        self.codes.get(code).module.get()
    }

    /// Marks a module's code, and every function written inside it, as belonging to that module.
    pub(crate) fn stamp_module(&mut self, code: CodeId, id: ModuleId) {
        if self.codes.get(code).module.get() == id {
            return;
        }
        self.codes.get(code).module.set(id);
        let nested: Vec<CodeId> = self
            .codes
            .get(code)
            .constants
            .iter()
            .filter_map(|constant| match constant {
                crate::bytecode::Constant::Function(inner) => Some(*inner),
                _ => None,
            })
            .collect();
        for inner in nested {
            self.stamp_module(inner, id);
        }
    }

    /// The namespace state behind an object, if it is one.
    pub(crate) fn namespace_of(&self, object: ObjectId) -> Option<&NamespaceState> {
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(Internal::Namespace(state)) => Some(state),
            _ => None,
        }
    }

    /// Reads one name off a namespace, which is a read of another module's binding.
    ///
    /// # Errors
    /// A `ReferenceError` for a binding that is still in its dead zone, which happens in a cycle,
    /// where one module reads another's `let` before it has run.
    pub(crate) fn namespace_get(&mut self, object: ObjectId, name: &str) -> JsResult {
        let Some(state) = self.namespace_of(object) else {
            return Ok(Value::UNDEFINED);
        };
        let Some(found) = state.binding(name) else {
            return Ok(Value::UNDEFINED);
        };
        match found {
            Resolution::Binding(owner, slot) => {
                let scope = self.modules[owner as usize].scope;
                if scope.is_none() {
                    return Ok(Value::UNDEFINED);
                }
                let (scope, slot) = self.follow_link(scope, slot);
                let value = self.scopes.get(scope).values[slot as usize];
                if value.is_empty() {
                    return self.throw_reference_error(
                        crate::message::Message::AccessedUninitializedVariable,
                        &[name],
                    );
                }
                Ok(value)
            }
            Resolution::Namespace(owner, deferred) => Ok(self.namespace_of_phase(owner, deferred)),
            Resolution::Source(owner) => Ok(self.modules[owner as usize].source),
            _ => Ok(Value::UNDEFINED),
        }
    }
}

/// What a namespace object is, a module, and the names it agreed to offer.
#[derive(Clone, Debug)]
pub(crate) struct NamespaceState {
    /// The module whose names these are.
    pub module: ModuleId,
    /// Sorted in code unit order, and fixed for the object's life.
    pub names: Vec<String>,
    /// What each of the names resolves to, in the same order.
    pub bindings: Vec<Resolution>,
    /// Whether asking this object for a name evaluates the module.
    pub deferred: bool,
}

impl NamespaceState {
    /// What a name it offers resolves to, `None` for a name it does not offer.
    pub(crate) fn binding(&self, name: &str) -> Option<Resolution> {
        let at = self
            .names
            .binary_search_by(|held| code_unit_order(held, name))
            .ok()?;
        self.bindings.get(at).copied()
    }
}

/// Two names in the order their UTF-16 code units put them, which is not UTF-8's byte order for a
/// character past the basic plane.
fn code_unit_order(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// `export { a }` of an import names that module's binding, an indirect export.
fn redirect_reexported_imports(meta: &mut ModuleMeta) {
    let mut moved = Vec::new();
    meta.local_exports.retain(|entry| {
        let Some(import) = meta.imports.iter().find(|held| held.local == entry.local) else {
            return true;
        };
        // A re-exported namespace import names the other module's namespace.
        moved.push(IndirectExport {
            name: entry.name.clone(),
            request: import.request,
            import: import.name.clone(),
            phase: meta.requests[import.request as usize].phase,
            at: import.at,
        });
        false
    });
    meta.indirect_exports.extend(moved);
}

/// One specifier resolved against the module that wrote it, relative forms only.
pub(crate) fn resolve_specifier(referrer: &str, request: &str) -> String {
    let base = std::path::Path::new(referrer)
        .parent()
        .map(std::path::Path::to_path_buf);
    let joined = match base {
        Some(directory) => directory.join(request),
        None => std::path::PathBuf::from(request),
    };
    let resolved = normalize(&joined);
    // Windows joins and rebuilds a path with `\`. Names written with `/` alone, as a host's
    // registered specifiers are, keep it, so an import finds the module registered by that name.
    if cfg!(windows) && !referrer.contains('\\') && !request.contains('\\') {
        return resolved.replace('\\', "/");
    }
    resolved
}

/// An absolute path, without asking the file system whether it exists.
pub(crate) fn absolute(path: &str) -> String {
    let given = std::path::Path::new(path);
    if given.is_absolute() {
        return normalize(given);
    }
    let here = std::env::current_dir().unwrap_or_default();
    normalize(&here.join(given))
}

/// Removes `.` and `..` textually, never past the root or drive.
fn normalize(path: &std::path::Path) -> String {
    use std::path::Component;
    let mut parts: Vec<Component<'_>> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(parts.last(), Some(Component::Normal(_))) {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    parts
        .iter()
        .collect::<std::path::PathBuf>()
        .to_string_lossy()
        .to_string()
}

// The object model of a namespace, a view of bindings that live elsewhere.

impl Engine {
    /// Whether this object is a module namespace.
    #[inline]
    pub(crate) fn is_namespace(&self, object: ObjectId) -> bool {
        self.namespace_of(object).is_some()
    }

    /// `GetModuleExportsList`, the names this namespace offers.
    ///
    /// For a deferred namespace, asking is what evaluates the module, which is the whole of what
    /// `import defer` means, and the reason every internal method that needs the list is fallible.
    ///
    /// # Errors
    /// Whatever the module threw, or a `TypeError` if it cannot be run from here.
    pub(crate) fn namespace_exports(&mut self, object: ObjectId) -> JsResult<Vec<String>> {
        let Some(state) = self.namespace_of(object) else {
            return Ok(Vec::new());
        };
        if !state.deferred {
            return Ok(state.names.clone());
        }
        let module = state.module;
        self.evaluate_sync(module)?;
        let Some(state) = self.namespace_of(object) else {
            return Ok(Vec::new());
        };
        Ok(state.names.clone())
    }

    /// Whether a namespace offers a name.
    ///
    /// # Errors
    /// From evaluating a deferred module.
    pub(crate) fn namespace_offers(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<bool> {
        let Some(state) = self.namespace_of(object) else {
            return Ok(false);
        };
        // A deferred one's list is had by evaluating it, as `namespace_exports` does.
        if state.deferred {
            let module = state.module;
            self.evaluate_sync(module)?;
        }
        let name = self.key_name(key);
        Ok(self
            .namespace_of(object)
            .is_some_and(|state| state.binding(&name).is_some()))
    }

    /// Whether a key is one a deferred namespace answers without running anything.
    ///
    /// A symbol, because a namespace's symbols are its own and not a module's, and `then`, so that
    /// `await import.defer(…)` does not evaluate the module by looking for a thenable.
    pub(crate) fn namespace_answers_itself(&mut self, object: ObjectId, key: PropertyKey) -> bool {
        if matches!(key, PropertyKey::Symbol(_)) {
            return true;
        }
        let Some(state) = self.namespace_of(object) else {
            return false;
        };
        if !state.deferred {
            return false;
        }
        matches!(key, PropertyKey::Name(id) if self.strings.to_rust_string(id) == "then")
    }

    /// A key as the string a namespace's name list holds.
    pub(crate) fn key_name(&mut self, key: PropertyKey) -> String {
        match key {
            PropertyKey::Index(index) => index.to_string(),
            PropertyKey::Name(id) => self.strings.to_rust_string(id),
            PropertyKey::Symbol(_) | PropertyKey::Private(_) => String::new(),
        }
    }

    /// `[[GetOwnProperty]]` on a namespace, writable but not configurable.
    pub(crate) fn namespace_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<crate::ops::property::Property>> {
        if self.namespace_answers_itself(object, key) {
            return Ok(self.ordinary_own_property(object, key));
        }
        if !self.namespace_offers(object, key)? {
            return Ok(None);
        }
        let name = self.key_name(key);
        let value = self.namespace_get(object, &name)?;
        let attributes = crate::heap::shape::Attributes::WRITABLE
            .with(crate::heap::shape::Attributes::ENUMERABLE);
        Ok(Some(crate::ops::property::Property::data(
            value, attributes,
        )))
    }

    /// `[[DefineOwnProperty]]` on a namespace, only a description of what is already there.
    pub(crate) fn namespace_define(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &crate::ops::property::Descriptor,
    ) -> JsResult<bool> {
        let Some(current) = self.namespace_own_property(object, key)? else {
            return Ok(false);
        };
        // Every field is a question about what the property already is, and an *absent* field asks
        // nothing, `Reflect.defineProperty(ns, "x", {})` is true and changes nothing.
        if descriptor.is_accessor()
            || descriptor.writable == Some(false)
            || descriptor.enumerable == Some(false)
            || descriptor.configurable == Some(true)
        {
            return Ok(false);
        }
        // A value may be restated but not changed.
        match descriptor.value {
            None => Ok(true),
            Some(value) => Ok(self.same_value(value, current.value)),
        }
    }

    /// `[[OwnPropertyKeys]]` on a namespace, the sorted names, then its own symbols.
    pub(crate) fn namespace_own_keys(&mut self, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        let names = self.namespace_exports(object)?;
        let mut keys: Vec<PropertyKey> = names.iter().map(|name| self.key(name)).collect();
        for key in self.ordinary_own_keys(object) {
            if matches!(key, PropertyKey::Symbol(_)) {
                keys.push(key);
            }
        }
        Ok(keys)
    }
}

// What a running program can reach

/// Module sources.
impl Engine {
    /// `import(specifier)`, a promise for a module's namespace, every failure a rejection.
    pub(crate) fn dynamic_import(
        &mut self,
        referrer: ModuleId,
        specifier: Value,
        options: Value,
        phase: ImportPhase,
    ) -> Value {
        // The operands were taken off the stack, and the host told of the promise, the
        // conversions and the getters on the options may all collect.
        let guard = self.root_all(&[specifier, options]);
        let promise = crate::builtins::new_promise_for_host(self);
        let answer = Value::object(promise.raw());
        // The promise is rooted while loading may run JavaScript.
        self.root(answer);
        let started =
            self.begin_dynamic_import(referrer, specifier, options, phase, promise, answer);
        self.unroot(guard);
        started
    }

    /// The body of one, with the promise it answers with already held down.
    fn begin_dynamic_import(
        &mut self,
        referrer: ModuleId,
        specifier: Value,
        options: Value,
        phase: ImportPhase,
        promise: ObjectId,
        answer: Value,
    ) -> Value {
        match self.import_now(referrer, specifier, options) {
            Ok(Imported::Now(id)) => {
                let context = self.continuation_data();
                self.queue_import_evaluation(id, phase, answer, context);
            }
            // A loader that answers later, the graph is fetched and the evaluation queued when its
            // last module has arrived (`crate::host::loading`).
            Ok(Imported::Later {
                referrer,
                kind,
                wrote,
                refused,
                realm,
            }) => {
                if realm == self.realm_index as usize {
                    self.import_later(&referrer, &kind, &wrote, refused, promise, phase);
                } else {
                    self.in_realm(realm, |engine| {
                        engine.import_later(&referrer, &kind, &wrote, refused, promise, phase);
                    });
                }
            }
            // A promise the host answered with is followed, as resolving one follows it.
            Ok(Imported::Answered(value)) => {
                crate::builtins::resolve_host_promise(self, promise, value);
            }
            Err(error) => crate::builtins::reject_host_promise(self, promise, error),
        }
        answer
    }

    /// Queues the evaluation an `import()` waits on, settling its promise with the result.
    ///
    /// The job runs in `context`, the host's context where `import()` was called, and as a
    /// reaction of the `import()`'s promise for a host that watches promises
    /// ([`crate::host::PromiseEvent::Before`]). A module so runs its top level in the context of
    /// the code that imported it, as it does where the host's own loader evaluates it, however
    /// late a loader that answers later answers.
    pub(crate) fn queue_import_evaluation(
        &mut self,
        id: ModuleId,
        phase: ImportPhase,
        answer: Value,
        context: Value,
    ) {
        // Evaluation waits for a turn of the job queue, as every host's loader does.
        let start = self.make_native("", 0, |engine, _, _| {
            let held = engine.slot_of_running("module")?;
            let waiting = engine.slot_of_running("promise")?;
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            let target = ObjectId::from_raw(waiting.as_handle());
            if engine.on_promise.is_none() {
                engine.start_import(id, target)?;
                return Ok(Value::UNDEFINED);
            }
            // Paired however the evaluation ended, as a reaction's are.
            engine.promise_event(crate::host::PromiseEvent::Before(target));
            let started = engine.start_import(id, target);
            engine.promise_event(crate::host::PromiseEvent::After(target));
            started?;
            Ok(Value::UNDEFINED)
        });
        self.set_internal_slot(start, "module", Value::from(id));
        self.set_internal_slot(start, "promise", answer);
        self.set_internal_slot(start, "deferred", Value::bool(phase == ImportPhase::Defer));
        self.set_internal_slot(start, "source", Value::bool(phase == ImportPhase::Source));
        self.push_job_in(
            crate::engine::Job::Call(Value::object(start.raw()), Vec::new()),
            context,
        );
    }

    /// What the job [`Self::queue_import_evaluation`] queued does, run inside the native that
    /// holds the module and the promise in its slots.
    fn start_import(&mut self, id: ModuleId, target: ObjectId) -> JsResult<()> {
        // `import.source(…)` loads first, then refuses a JavaScript module.
        if self.slot_of_running("source")? == Value::TRUE {
            let source = self.modules[id as usize].source;
            if source.is_empty() {
                let error =
                    self.syntax_error("this module has no source phase representation to import");
                crate::builtins::reject_host_promise(self, target, error);
            } else {
                crate::builtins::resolve_host_promise(self, target, source);
            }
            return Ok(());
        }
        if self.is_wasm(id) {
            let error = self.plain_error(WASM_ONLY_SOURCE);
            crate::builtins::reject_host_promise(self, target, error);
            return Ok(());
        }
        // `import.defer(…)` evaluates only the parts of the graph that would wait.
        if self.slot_of_running("deferred")? == Value::TRUE {
            let waiting_on = self.asynchronous_dependencies(id);
            if waiting_on.is_empty() {
                let namespace = self.deferred_namespace(id);
                crate::builtins::resolve_host_promise(self, target, namespace);
                return Ok(());
            }
            let mut promises = Vec::new();
            for dependency in waiting_on {
                match self.evaluate_module(dependency) {
                    Ok(promise) => promises.push(promise),
                    Err(error) => {
                        crate::builtins::reject_host_promise(self, target, error);
                        return Ok(());
                    }
                }
            }
            self.settle_deferred_import(id, target, &promises);
            return Ok(());
        }
        let inner = match self.evaluate_module(id) {
            Ok(inner) => inner,
            Err(error) => {
                self.report_import_failure(id, error);
                crate::builtins::reject_host_promise(self, target, error);
                return Ok(());
            }
        };
        self.settle_dynamic_import(id, target, inner);
        Ok(())
    }

    /// `GatherAsynchronousTransitiveDependencies`, the modules below this one that wait.
    ///
    /// Depth first, in the order the imports were written, walked with a list of its own rather
    /// than the machine stack, an import chain being as long as a program writes it.
    fn asynchronous_dependencies(&self, id: ModuleId) -> Vec<ModuleId> {
        let mut out = Vec::new();
        let mut seen: FxHashSet<ModuleId> = FxHashSet::default();
        let mut below = vec![id];
        while let Some(id) = below.pop() {
            if id == NO_MODULE || !seen.insert(id) {
                continue;
            }
            // Running, or part of a cycle that has finished. A module marked evaluated whose cycle
            // is still suspended is *not* finished, and what is waiting is its root.
            let module = &self.modules[id as usize];
            if matches!(module.status, Status::Evaluating) || self.cycle_evaluated(id) {
                continue;
            }
            if module.has_tla {
                out.push(id);
                continue;
            }
            below.extend(module.loaded.iter().rev().copied());
        }
        out
    }

    /// Hands over a deferred namespace once the parts of its graph that wait have finished.
    fn settle_deferred_import(&mut self, id: ModuleId, answer: ObjectId, promises: &[Value]) {
        let on_ok = self.make_native("", 1, |engine, _, _| {
            let held = engine.slot_of_running("module")?;
            let waiting = engine.slot_of_running("promise")?;
            // The last one to finish is the one that hands the namespace over. The others count
            // themselves off. Which is `Promise.all` without building one.
            let left = engine.slot_of_running("left")?.to_number().unwrap_or(0.0) - 1.0;
            let running = engine.running_native;
            engine.set_internal_slot(running, "left", Value::number(left));
            if left > 0.0 {
                return Ok(Value::UNDEFINED);
            }
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            let target = ObjectId::from_raw(waiting.as_handle());
            let namespace = engine.deferred_namespace(id);
            crate::builtins::resolve_host_promise(engine, target, namespace);
            Ok(Value::UNDEFINED)
        });
        let on_err = self.make_native("", 1, |engine, _, args| {
            let waiting = engine.slot_of_running("promise")?;
            let target = ObjectId::from_raw(waiting.as_handle());
            crate::builtins::reject_host_promise(engine, target, Engine::arg(args, 0));
            Ok(Value::UNDEFINED)
        });
        let waiting = Value::object(answer.raw());
        for helper in [on_ok, on_err] {
            self.set_internal_slot(helper, "module", Value::from(id));
            self.set_internal_slot(helper, "promise", waiting);
        }
        self.set_internal_slot(on_ok, "left", Value::number(promises.len() as f64));
        let (ok, err) = (Value::object(on_ok.raw()), Value::object(on_err.raw()));
        for &promise in promises {
            if !promise.is_object() {
                continue;
            }
            let target = ObjectId::from_raw(promise.as_handle());
            crate::builtins::host_then(self, target, ok, err);
        }
    }

    /// Ties an `import()`'s promise to the evaluation it is waiting on.
    ///
    /// Evaluating hands back a promise of its own, because the graph may contain a module whose
    /// top level waits. The namespace is only an answer once that has settled.
    fn settle_dynamic_import(&mut self, id: ModuleId, answer: ObjectId, inner: Value) {
        let on_ok = self.make_native("", 1, |engine, _, _| {
            let held = engine.slot_of_running("module")?;
            let waiting = engine.slot_of_running("promise")?;
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            let target = ObjectId::from_raw(waiting.as_handle());
            let namespace = engine.module_namespace(id);
            crate::builtins::resolve_host_promise(engine, target, namespace);
            Ok(Value::UNDEFINED)
        });
        let on_err = self.make_native("", 1, |engine, _, args| {
            let held = engine.slot_of_running("module")?;
            let waiting = engine.slot_of_running("promise")?;
            let id = held.to_number().unwrap_or(0.0) as ModuleId;
            let target = ObjectId::from_raw(waiting.as_handle());
            let error = Engine::arg(args, 0);
            engine.report_import_failure(id, error);
            crate::builtins::reject_host_promise(engine, target, error);
            Ok(Value::UNDEFINED)
        });
        let waiting = Value::object(answer.raw());
        for helper in [on_ok, on_err] {
            self.set_internal_slot(helper, "module", Value::from(id));
            self.set_internal_slot(helper, "promise", waiting);
        }
        let target = ObjectId::from_raw(inner.as_handle());
        let (ok, err) = (Value::object(on_ok.raw()), Value::object(on_err.raw()));
        crate::builtins::host_then(self, target, ok, err);
    }

    /// Tells the loader that an `import()`'s module or the entry failed, so it may explain it.
    fn report_import_failure(&mut self, id: ModuleId, error: Value) {
        let Some(loader) = self.loader.clone() else {
            return;
        };
        let resolved = self.modules[id as usize].specifier.clone();
        let waits = self.modules[id as usize].has_tla;
        // The loader runs JavaScript, which may collect, and the error is still to be thrown.
        let guard = self.root(error);
        self.in_host(|engine| loader.import_failed(engine, &resolved, waits, error));
        self.unroot(guard);
    }

    /// Everything one `import()` does before evaluation, validate, resolve, load, link.
    fn import_now(
        &mut self,
        referrer: ModuleId,
        specifier: Value,
        options: Value,
    ) -> JsResult<Imported> {
        // A non-object is a `TypeError` before anything is loaded, and so is an attribute this
        // host has never heard of, unless the loader refuses it once the specifier has resolved.
        // The specifier is a string before the options are looked at.
        let text = self.to_rust_string(specifier)?;
        let mut kind = String::new();
        let mut refused: Option<(String, String)> = None;
        // The word of the code that asks, which its host may answer the import for, or its
        // realm's where no script runs. A script without a word loads as any other code does.
        let host = self
            .active_script()
            .map_or(self.realm.origin, |script| script.origin.host);
        let mut written = Value::UNDEFINED;
        let mut realm = self.realm_index as usize;
        if !options.is_undefined() {
            if !options.is_object() {
                return self
                    .throw_type_error(crate::message::Message::NonObjectImportArgument, &[]);
            }
            let key = self.key("with");
            let attributes = self.get_on_value(options, key)?;
            if !attributes.is_undefined() {
                if !attributes.is_object() {
                    return self
                        .throw_type_error(crate::message::Message::NonObjectAttributesOption, &[]);
                }
                let object = ObjectId::from_raw(attributes.as_handle());
                // Held while its keys and values are read, a proxy's traps and its getters run
                // the program.
                self.root_object(object);
                // `EnumerableOwnProperties` reads every value before one is looked at, a getter
                // after a value that is no string still runs.
                let keys = self.own_keys(object)?;
                self.root_keys(&keys);
                let mut entries = Vec::new();
                let mut values = Vec::new();
                for key in keys {
                    // It looks at string keys and nothing else, so a symbol on the attributes
                    // object is never even asked for its value.
                    if matches!(key, PropertyKey::Symbol(_) | PropertyKey::Private(_)) {
                        continue;
                    }
                    let Some(property) = self.get_own_property(object, key)? else {
                        continue;
                    };
                    if !property.attributes.is_enumerable() {
                        continue;
                    }
                    let value = self.get(object, key)?;
                    self.push_rooted(&mut values, value);
                    entries.push(key);
                }
                // What the program wrote, for a host that answers the import itself.
                let told = (host != 0).then(|| self.new_object(ObjectId::NONE));
                if let Some(told) = told {
                    written = Value::object(told.raw());
                    self.root(written);
                }
                for (key, value) in entries.into_iter().zip(values) {
                    if !value.is_string() {
                        return self.throw_type_error(
                            crate::message::Message::NonStringImportAttributeValue,
                            &[],
                        );
                    }
                    if let Some(told) = told {
                        self.define_data(told, key, value);
                    }
                    let name = self.key_name(key);
                    // `HostGetSupportedImportAttributes`, the loader's to say.
                    let supported = match &self.loader {
                        Some(loader) => loader.supported_attributes().contains(&name.as_str()),
                        None => name == "type",
                    };
                    if !supported {
                        if self
                            .loader
                            .as_ref()
                            .is_some_and(|loader| loader.ignores_unsupported_attributes())
                        {
                            continue;
                        }
                        if self
                            .loader
                            .as_ref()
                            .is_some_and(|loader| loader.refuses_attributes_late())
                        {
                            // The first one is refused, and the values after it are still
                            // checked to be strings.
                            if refused.is_none() {
                                refused = Some((name, self.to_rust_string(value)?));
                            }
                            continue;
                        }
                        let message =
                            format!("`{name}` is not an import attribute this host knows");
                        return self.throw_type(&message);
                    }
                    if name == "type" {
                        kind = self.to_rust_string(value)?;
                    }
                }
            }
        }
        if host != 0
            && let Some(loader) = self.loader.clone()
        {
            if written.is_undefined() {
                written = Value::object(self.new_object(ObjectId::NONE).raw());
            }
            let guard = self.root(written);
            let answered =
                self.in_host(|engine| loader.import_dynamically(engine, host, &text, written));
            self.unroot(guard);
            if let Some(answered) = answered {
                return answered.map(Imported::Answered);
            }
            if let Some(named) = self.in_host(|engine| loader.import_realm(engine, host))
                && self.realm_is_alive(named)
            {
                realm = named;
            }
        }
        if realm != self.realm_index as usize {
            return self.in_realm(realm, |engine| {
                engine.import_into_realm(referrer, &text, &kind, refused)
            });
        }
        self.import_into_realm(referrer, &text, &kind, refused)
    }

    /// The part of an `import()` after its checks, the module found or loaded in the running
    /// realm's module map and linked.
    fn import_into_realm(
        &mut self,
        referrer: ModuleId,
        text: &str,
        kind: &str,
        refused: Option<(String, String)>,
    ) -> JsResult<Imported> {
        if let Some(&held) = self.realm.host_modules.get(text) {
            self.link_told(held)?;
            return Ok(Imported::Now(held));
        }
        let base = if referrer != NO_MODULE {
            self.modules[referrer as usize].specifier.clone()
        } else if self.import_without_referrer {
            self.script_path.clone()
        } else {
            self.script_referrer()
        };
        // A loader that answers later resolves later too, as node's asynchronous hooks resolve.
        if self.loads_later() {
            return Ok(Imported::Later {
                referrer: base,
                kind: kind.to_string(),
                wrote: text.to_string(),
                refused,
                realm: self.realm_index as usize,
            });
        }
        // Through the host, exactly as a static `import` goes.
        let resolved = self.resolve_module_of_kind(&base, text, kind)?;
        if let Some((name, value)) = refused
            && let Some(loader) = self.loader.clone()
        {
            let why = self
                .in_host(|engine| loader.refuse_attribute(engine, &resolved.name, &name, &value));
            return Err(self.load_failure(&format!("cannot load `{text}`"), why));
        }
        let id = self.load_of_kind(&resolved.name, &resolved.kind, text)?;
        self.link_told(id)?;
        Ok(Imported::Now(id))
    }

    /// Links an `import()`'s module, the loader told of a link that fails as of any other failure
    /// of the module, before the promise rejects.
    pub(crate) fn link_told(&mut self, id: ModuleId) -> JsResult<()> {
        let linked = self.link_module(id);
        if let Err(error) = linked {
            self.report_import_failure(id, error);
        }
        linked
    }

    /// What a script's `import()` resolves against, its script (`GetActiveScriptOrModule`).
    fn script_referrer(&mut self) -> String {
        let Some(code) = self
            .frames
            .iter()
            .rev()
            .map(|frame| frame.code)
            .find(|code| code.is_some())
        else {
            return self.script_path.clone();
        };
        let mut source = self.codes.get(code).source;
        // Bounded, as a text evalled from two places keeps the origin it was compiled at.
        for _ in 0..64 {
            let Some(origin) = self.sources.eval_origin(source) else {
                break;
            };
            source = origin.source;
        }
        self.sources
            .name(source)
            .filter(|&name| self.strings.is_live(name))
            .map(|name| self.strings.to_rust_string(name))
            .filter(|name| name != crate::source::ANONYMOUS)
            .unwrap_or_else(|| self.script_path.clone())
    }

    /// `%AbstractModuleSource%`, made on the first ask.
    pub fn abstract_module_source(&mut self) -> Value {
        let existing = self.realm.abstract_module_source;
        if existing.is_some() {
            return Value::object(existing.raw());
        }
        let prototype = self.new_object(self.realm.object_prototype);
        let constructor = self.make_native("AbstractModuleSource", 0, |engine, _, _| {
            engine.throw_type_error(
                crate::message::Message::ConstructAbstractClass,
                &["AbstractModuleSource"],
            )
        });
        if let ObjectData::Function { state, .. } = *self.objects.get(constructor).data() {
            let function = self.functions.get_mut(state);
            function.constructor = crate::function::ConstructorKind::Base;
            if let crate::function::FunctionKind::Native {
                construct, call, ..
            } = &mut function.kind
            {
                *construct = Some(*call);
            }
        }
        let key = self.realm.keys.prototype;
        let property = crate::ops::property::Property::data(
            Value::object(prototype.raw()),
            crate::heap::shape::Attributes::NONE,
        );
        self.define_known(constructor, key, property);
        let key = self.realm.keys.constructor;
        let property = crate::ops::property::Property::data(
            Value::object(constructor.raw()),
            crate::heap::shape::Attributes::BUILTIN,
        );
        self.define_known(prototype, key, property);
        // Not a data property, it reports the class name of the object it is asked about, which is
        // a different answer for every module source and no answer at all for anything else.
        self.symbol_getter(
            prototype,
            crate::realm::WellKnown::ToStringTag,
            "[Symbol.toStringTag]",
            |engine, this, _| {
                // The class name the host gave the object, and `undefined` for anything else,
                // including this prototype itself, which is not a module source.
                if !this.is_object() {
                    return Ok(Value::UNDEFINED);
                }
                let object = ObjectId::from_raw(this.as_handle());
                engine.slot_of_running_object(object, "moduleSourceClassName")
            },
        );
        self.realm.abstract_module_source = constructor;
        Value::object(constructor.raw())
    }

    /// An object shaped like a host's module source, under `%AbstractModuleSource%.prototype`.
    pub fn new_module_source(&mut self, class_name: &str) -> Value {
        let abstract_source = self.abstract_module_source();
        let constructor = ObjectId::from_raw(abstract_source.as_handle());
        let key = self.realm.keys.prototype;
        let base = self.get(constructor, key).unwrap_or(Value::UNDEFINED);
        let base = if base.is_object() {
            ObjectId::from_raw(base.as_handle())
        } else {
            self.realm.object_prototype
        };
        let prototype = self.new_object(base);
        let object = self.new_object(prototype);
        let name = self.string_value(class_name);
        self.set_internal_slot(object, "moduleSourceClassName", name);
        Value::object(object.raw())
    }

    /// `import.meta`, an ordinary object, made once per module, that the host may put things on.
    ///
    /// # Errors
    /// Never. The shape is what an object built here has.
    pub(crate) fn import_meta(&mut self, id: ModuleId) -> JsResult {
        if id == NO_MODULE {
            return Err(self.error_from(
                crate::realm::NativeError::Syntax,
                crate::message::Message::ImportMetaOutsideModule,
                &[],
            ));
        }
        let existing = self.modules[id as usize].meta_object;
        if existing.is_some() {
            return Ok(Value::object(existing.raw()));
        }
        let object = self.new_object(ObjectId::NONE);
        // An owned module's has no `url`, and the hook is told it by its key.
        let url = if self.modules[id as usize].owned {
            format!("\0{id}")
        } else {
            self.modules[id as usize].specifier.clone()
        };
        if !self.modules[id as usize].owned {
            let key = self.key("url");
            let value = self.string_value(&url);
            let property = crate::ops::property::Property::data(
                value,
                crate::heap::shape::Attributes::DEFAULT,
            );
            let defined = self.ordinary_define_own_property(object, key, property);
            debug_assert!(
                matches!(defined, Ok(true)),
                "the engine's own object takes every property"
            );
        }
        // Recorded before the host is asked, so that a hook which imports something, and so reaches
        // `import.meta` again, finds the object being built rather than starting a second one.
        self.modules[id as usize].meta_object = object;
        // `HostGetImportMetaProperties`, the host adding what it likes.
        if let Some(mut hook) = self.meta_hook.take() {
            self.in_host(|engine| hook(engine, &url, object));
            self.meta_hook = Some(hook);
        }
        Ok(Value::object(object.raw()))
    }
}

#[cfg(test)]
mod tests {
    use rustc_hash::FxHashSet;

    use super::{ModuleId, Resolution};

    /// Modules compiled from `texts` by name and linked from the first, each import naming a
    /// module by its name.
    fn linked(texts: &[(&str, &str)]) -> (crate::Engine, Vec<ModuleId>) {
        let mut engine = crate::Engine::new();
        let ids: Vec<ModuleId> = texts
            .iter()
            .map(|(name, text)| engine.compile_module(name, text).expect("compiles"))
            .collect();
        for &id in &ids {
            for (at, (specifier, _, _)) in engine.module_requests(id).into_iter().enumerate() {
                let child = texts
                    .iter()
                    .position(|(name, _)| *name == specifier)
                    .expect("a module of that name");
                assert!(engine.supply_module(id, at, ids[child]));
            }
        }
        engine.link_module(ids[0]).expect("links");
        (engine, ids)
    }

    /// The one walk's answers for the root's star names, checked against `ResolveExport` a name at
    /// a time, `None` where the walk declines the graph.
    fn star_answers_agree(texts: &[(&str, &str)]) -> Option<usize> {
        let (engine, ids) = linked(texts);
        let root = ids[0];
        let answers = engine.star_tree_answers(root)?;
        let meta = &engine.modules[root as usize].meta;
        let own: Vec<&str> = meta
            .local_exports
            .iter()
            .map(|entry| entry.name.as_str())
            .chain(
                meta.indirect_exports
                    .iter()
                    .map(|entry| entry.name.as_str()),
            )
            .collect();
        let mut asked = 0;
        for name in engine.exported_names(root) {
            if own.contains(&name.as_str()) {
                continue;
            }
            let walked = answers.get(&name).copied().unwrap_or(Resolution::Missing);
            let asked_one = engine.resolve_export(root, &name, &mut FxHashSet::default());
            assert_eq!(walked, asked_one, "`{name}`");
            asked += 1;
        }
        Some(asked)
    }

    #[test]
    fn a_star_tree_answers_every_name_as_resolve_export_does() {
        // A chain whose modules bind names over again, each hidden below the first that binds it.
        let chain: Vec<(String, String)> = (0..40)
            .map(|at| {
                let star = if at + 1 < 40 {
                    format!("export * from 'm{}';", at + 1)
                } else {
                    String::new()
                };
                let text = format!(
                    "{star} export const own{at} = {at}; export const again{} = {at}; export default {at};",
                    at % 7
                );
                (format!("m{at}"), text)
            })
            .collect();
        let chain: Vec<(&str, &str)> = chain
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        assert_eq!(star_answers_agree(&chain), Some(39 + 6));
        // Two stars offering one name, ambiguous, beside names each offers alone.
        let barrel = [
            (
                "root",
                "export * from 'a'; export * from 'b'; export const mine = 0;",
            ),
            ("a", "export const x = 1, y = 2;"),
            ("b", "export const y = 3, z = 4; export default 5;"),
        ];
        assert_eq!(star_answers_agree(&barrel), Some(3));
        let (engine, ids) = linked(&barrel);
        let answers = engine.star_tree_answers(ids[0]).expect("a tree");
        assert_eq!(answers.get("y"), Some(&Resolution::Ambiguous));
        // A name bound on the way down hides the same name further below.
        let nested = [
            ("root", "export * from 'a';"),
            ("a", "export * from 'b'; export const x = 1;"),
            ("b", "export const x = 2, w = 3;"),
        ];
        assert_eq!(star_answers_agree(&nested), Some(2));
    }

    #[test]
    fn a_star_graph_that_is_no_tree_is_left_to_resolve_export() {
        // Two ways to one module, and a module that re-exports, each need the walk a name.
        let diamond = [
            ("root", "export * from 'a'; export * from 'b';"),
            ("a", "export * from 'c';"),
            ("b", "export * from 'c';"),
            ("c", "export const x = 1;"),
        ];
        assert_eq!(star_answers_agree(&diamond), None);
        let cycle = [
            ("root", "export * from 'a';"),
            ("a", "export * from 'root'; export const x = 1;"),
        ];
        assert_eq!(star_answers_agree(&cycle), None);
        let indirect = [
            ("root", "export * from 'a';"),
            ("a", "export { x as y } from 'b';"),
            ("b", "export const x = 1;"),
        ];
        assert_eq!(star_answers_agree(&indirect), None);
    }

    #[test]
    fn a_parent_stops_at_the_root() {
        let resolved = super::resolve_specifier;
        if cfg!(windows) {
            assert_eq!(resolved(r"C:\a\b\main.js", "../c/x.js"), r"C:\a\c\x.js");
            assert_eq!(resolved(r"C:\main.js", "../../x.js"), r"C:\x.js");
            assert_eq!(
                resolved(r"\\server\share\main.js", "../x.js"),
                r"\\server\share\x.js"
            );
        } else {
            assert_eq!(resolved("/a/b/main.js", "../c/./x.js"), "/a/c/x.js");
            assert_eq!(resolved("/main.js", "../../x.js"), "/x.js");
        }
        assert_eq!(
            resolved("dir/main.js", "../x.js"),
            "x.js",
            "a relative referrer stays relative"
        );
    }
}
