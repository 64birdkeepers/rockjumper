// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Module graphs fetched while the program runs on.
//!
//! A loader that [answers later](crate::host::ModuleLoader::answers_later) gets a [`ResolveTicket`]
//! per specifier and a [`LoadTicket`] per module, and answers through [`Engine::finish_resolve`]
//! and [`Engine::finish_load`]. A module's imports are all asked for at once and their modules
//! shared between graphs, and once nothing is outstanding [`Engine::load_requested_modules`]
//! fulfills its promise.
//!
//! [`Engine::finish_resolve`]: crate::Engine::finish_resolve
//! [`Engine::finish_load`]: crate::Engine::finish_load
//! [`Engine::load_requested_modules`]: crate::Engine::load_requested_modules

use rustc_hash::{FxHashMap, FxHashSet};

use rockjumper_syntax::ast::ImportPhase;

use crate::heap::object::ObjectId;
use crate::host::loader::{
    Load, LoadError, LoadTicket, Resolution, ResolveTicket, Resolved, Source,
};
use crate::module::{ModuleId, NO_MODULE, module_key};
use crate::value::Value;

/// What a graph does when its last module has arrived.
#[derive(Clone, Copy, Debug)]
enum Done {
    /// `import()`, linking the root, queuing its evaluation, and settling the promise with that.
    ///
    /// The evaluation runs in `context`, the host's context where `import()` was called, however
    /// late the last module arrives.
    Import {
        promise: ObjectId,
        phase: ImportPhase,
        context: Value,
    },
    /// [`Engine::load_requested_modules`], fulfill the promise.
    ///
    /// [`Engine::load_requested_modules`]: crate::Engine::load_requested_modules
    Requested { promise: ObjectId },
}

impl Done {
    /// The promise the graph settles.
    fn promise(self) -> ObjectId {
        match self {
            Self::Import { promise, .. } | Self::Requested { promise } => promise,
        }
    }
}

/// One graph being loaded, `GraphLoadingState`.
#[derive(Debug)]
struct Graph {
    /// The realm whose module map the graph's modules go into.
    realm: u32,
    /// The module at its top, or [`NO_MODULE`] until an `import()`'s has arrived.
    root: ModuleId,
    /// How many fetches it still waits on.
    pending: u32,
    /// The modules already walked.
    visited: FxHashSet<ModuleId>,
    /// What to do at the end.
    done: Done,
}

/// One module being fetched.
#[derive(Debug)]
struct Fetch {
    realm: u32,
    /// The name it is registered under, its resolved name, and any kind after a nul.
    key: String,
    /// What the program wrote, for messages.
    wrote: String,
    /// Who waits for it, a graph, and where the answer goes.
    ///
    /// A module's request by index, or the graph's root where the module is [`NO_MODULE`].
    waiters: Vec<(u64, ModuleId, usize)>,
}

/// One specifier being resolved, for one graph.
#[derive(Debug)]
struct Resolving {
    realm: u32,
    graph: u64,
    /// The module whose request it is, and which, or [`NO_MODULE`] for the graph's root.
    referrer: ModuleId,
    at: usize,
    /// What the program wrote, the specifier.
    wrote: String,
    /// The first attribute of an `import()` to refuse once it resolves, name and value.
    refused: Option<(String, String)>,
}

/// Every graph and fetch in flight.
#[derive(Debug, Default)]
pub(crate) struct Loading {
    /// The graphs in flight, by a number never given twice, as an answer may still come for one
    /// that failed, which must not count against another.
    graphs: FxHashMap<u64, Graph>,
    /// The next graph's number.
    next_graph: u64,
    /// The fetches, by ticket. `None` where one was answered.
    fetches: Vec<Option<Fetch>>,
    /// The resolutions, by ticket. `None` where one was answered.
    resolves: Vec<Option<Resolving>>,
    /// The fetch for each module in flight, by realm and key.
    ///
    /// So a second graph waits on the first one's fetch.
    in_flight: FxHashMap<(u32, String), u32>,
}

impl Loading {
    /// What a graph in flight holds, its promise, and its realm, which must outlive it.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        for graph in self.graphs.values() {
            tracer.object(graph.done.promise());
            if let Done::Import { context, .. } = graph.done {
                tracer.value(context);
            }
            tracer.realm(graph.realm);
        }
        for fetch in self.fetches.iter().flatten() {
            tracer.realm(fetch.realm);
        }
        for asked in self.resolves.iter().flatten() {
            tracer.realm(asked.realm);
        }
    }

    fn add_graph(&mut self, graph: Graph) -> u64 {
        let number = self.next_graph;
        self.next_graph += 1;
        self.graphs.insert(number, graph);
        number
    }

    fn add_fetch(&mut self, fetch: Fetch) -> u32 {
        first_free(&mut self.fetches, fetch)
    }

    fn add_resolve(&mut self, asked: Resolving) -> u32 {
        first_free(&mut self.resolves, asked)
    }

    fn graph_mut(&mut self, graph: u64) -> Option<&mut Graph> {
        self.graphs.get_mut(&graph)
    }
}

/// Puts `item` in the first free slot, answering its ticket.
///
/// A ticket is given again once answered, which a repeated or late answer finds empty, or an
/// answer for another, which the loader is held to never giving twice.
fn first_free<T>(slots: &mut Vec<Option<T>>, item: T) -> u32 {
    let at = slots
        .iter()
        .position(Option::is_none)
        .unwrap_or(slots.len());
    if at == slots.len() {
        slots.push(Some(item));
    } else {
        slots[at] = Some(item);
    }
    u32::try_from(at).expect("a ticket")
}

/// Module graphs loaded while the program runs.
impl crate::Engine {
    /// Whether the host's loader answers later, which sends `import()` here.
    pub(crate) fn loads_later(&self) -> bool {
        self.loader
            .as_ref()
            .is_some_and(|loader| loader.answers_later())
    }

    /// `LoadRequestedModules`, loading everything below a host-compiled module through the loader.
    ///
    /// Answers a promise fulfilled when the graph arrived and rejected with the first failure, or
    /// with a `TypeError` for an id naming no module.
    pub fn load_requested_modules(&mut self, module: ModuleId) -> Value {
        let promise = crate::builtins::new_promise_for_host(self);
        let Some(realm) = self.modules.get(module as usize).map(|held| held.realm) else {
            let guard = self.root_object(promise);
            let error = self.type_error("no module has that id");
            self.unroot(guard);
            crate::builtins::reject_host_promise(self, promise, error);
            return Value::object(promise.raw());
        };
        let graph = self.loading.add_graph(Graph {
            realm,
            root: module,
            pending: 0,
            visited: FxHashSet::default(),
            done: Done::Requested { promise },
        });
        self.walk_graph(graph, module);
        self.settle_graph(graph);
        Value::object(promise.raw())
    }

    /// `import()` through a loader that answers later, `wrote` resolved against `referrer`.
    ///
    /// The promise settles when the graph is done, and rejects with `refused` once the specifier
    /// resolves, an attribute the loader refuses then.
    pub(crate) fn import_later(
        &mut self,
        referrer: &str,
        kind: &str,
        wrote: &str,
        refused: Option<(String, String)>,
        promise: ObjectId,
        phase: ImportPhase,
    ) {
        let graph = self.loading.add_graph(Graph {
            realm: self.realm_index,
            root: NO_MODULE,
            pending: 0,
            visited: FxHashSet::default(),
            done: Done::Import {
                promise,
                phase,
                context: self.continuation_data(),
            },
        });
        self.begin_request(graph, NO_MODULE, 0, referrer, kind, wrote, refused);
        self.settle_graph(graph);
    }

    /// `FinishLoadingImportedModule`'s first half, what a specifier a loader resolving later was
    /// asked for names, or why it names nothing.
    ///
    /// The module is then found in the asking realm or fetched. A repeated or late ticket is
    /// ignored, as is one for a graph that has failed meanwhile.
    pub fn finish_resolve(&mut self, ticket: ResolveTicket, result: Result<Resolved, LoadError>) {
        let Some(asked) = self
            .loading
            .resolves
            .get_mut(ticket.0 as usize)
            .and_then(Option::take)
        else {
            return;
        };
        let Some(held) = self.loading.graph_mut(asked.graph) else {
            return;
        };
        held.pending -= 1;
        if !self.realm_is_alive(asked.realm as usize) {
            return;
        }
        let graph = asked.graph;
        let found = self.in_realm(asked.realm as usize, |engine| {
            engine.resolved_request(asked, result)
        });
        match found {
            Ok(()) => self.settle_graph(graph),
            Err(error) => self.fail_graph(graph, error),
        }
    }

    /// Resolves one request of a graph, now or once the loader answers, and asks for its module.
    #[expect(
        clippy::too_many_arguments,
        reason = "a request's place in its graph, what it asks for and what to refuse"
    )]
    fn begin_request(
        &mut self,
        graph: u64,
        referrer: ModuleId,
        at: usize,
        base: &str,
        kind: &str,
        wrote: &str,
        refused: Option<(String, String)>,
    ) {
        if let Some(held) = self.loading.graph_mut(graph) {
            held.pending += 1;
        }
        let ticket = self.loading.add_resolve(Resolving {
            realm: self.realm_index,
            graph,
            referrer,
            at,
            wrote: wrote.to_string(),
            refused,
        });
        let answer = match self.loader.clone() {
            Some(loader) => self.in_host(|engine| {
                loader.begin_resolve(engine, ResolveTicket(ticket), base, wrote, kind)
            }),
            None => self
                .fallback_loader()
                .resolve_of_kind(self, base, wrote, kind)
                .map(Resolution::Ready),
        };
        match answer {
            Ok(Resolution::Pending) => {}
            Ok(Resolution::Ready(resolved)) => {
                self.finish_resolve(ResolveTicket(ticket), Ok(resolved));
            }
            Err(why) => self.finish_resolve(ResolveTicket(ticket), Err(why)),
        }
    }

    /// The module a resolved request names, walked where the realm has it and fetched where not.
    ///
    /// # Errors
    /// Why the specifier names nothing, or the attribute refused once it resolved.
    fn resolved_request(
        &mut self,
        asked: Resolving,
        result: Result<Resolved, LoadError>,
    ) -> crate::JsResult<()> {
        let Resolving {
            graph,
            referrer,
            at,
            wrote,
            refused,
            ..
        } = asked;
        let resolved =
            result.map_err(|why| self.load_failure(&format!("cannot resolve `{wrote}`"), why))?;
        if let Some((name, value)) = refused
            && let Some(loader) = self.loader.clone()
        {
            let why = self
                .in_host(|engine| loader.refuse_attribute(engine, &resolved.name, &name, &value));
            return Err(self.load_failure(&format!("cannot load `{wrote}`"), why));
        }
        let key = module_key(&resolved.name, &resolved.kind);
        let Some(known) = self.realm.modules.get(&key).copied() else {
            self.request_fetch(graph, referrer, at, &resolved.name, &resolved.kind, wrote);
            return Ok(());
        };
        if referrer == NO_MODULE {
            if let Some(held) = self.loading.graph_mut(graph) {
                held.root = known;
            }
        } else if let Some(slot) = self.modules[referrer as usize].loaded.get_mut(at) {
            *slot = known;
        }
        self.walk_module(graph, known);
        Ok(())
    }

    /// `FinishLoadingImportedModule`, the source a loader promised, or why there is none.
    ///
    /// Registered in the asking realm, its imports asked in turn. A repeated or late ticket is
    /// ignored.
    pub fn finish_load(&mut self, ticket: LoadTicket, result: Result<Source, LoadError>) {
        let Some(fetch) = self
            .loading
            .fetches
            .get_mut(ticket.0 as usize)
            .and_then(Option::take)
        else {
            return;
        };
        self.loading
            .in_flight
            .remove(&(fetch.realm, fetch.key.clone()));
        if !self.realm_is_alive(fetch.realm as usize) {
            return;
        }
        let registered: Result<ModuleId, Value> =
            self.in_realm(fetch.realm as usize, |engine| match result {
                Ok(source) => engine.register_answer(&fetch.key, source),
                Err(why) => {
                    Err(engine.load_failure(&format!("cannot load `{}`", fetch.wrote), why))
                }
            });
        // Held while the waiters are told, telling one may run a loader that collects.
        let guard = match registered {
            Err(error) => Some(self.root(error)),
            Ok(_) => None,
        };
        for (graph, referrer, at) in fetch.waiters {
            let Some(held) = self.loading.graph_mut(graph) else {
                continue;
            };
            held.pending -= 1;
            match registered {
                Ok(id) => {
                    if referrer == NO_MODULE {
                        held.root = id;
                    } else if let Some(slot) = self.modules[referrer as usize].loaded.get_mut(at) {
                        *slot = id;
                    }
                    self.walk_graph(graph, id);
                    self.settle_graph(graph);
                }
                Err(error) => self.fail_graph(graph, error),
            }
        }
        if let Some(guard) = guard {
            self.unroot(guard);
        }
    }

    /// One answer, registered under its key in the running realm.
    fn register_answer(&mut self, key: &str, source: Source) -> crate::JsResult<ModuleId> {
        match source {
            Source::Module(bytes) => self.register_module(key, &bytes, false),
            Source::ModuleFrom(bytes, origin) => {
                let before = std::mem::replace(&mut self.source_origin, origin);
                let made = self.register_module(key, &bytes, false);
                self.source_origin = before;
                made
            }
            Source::Value(value) => self.synthetic_module(key, value),
            Source::Exports(exports) => self.synthetic_exports(key, exports),
            Source::Wasm(bytes) => self.wasm_module(key, bytes),
        }
    }

    /// `InnerModuleLoading` in the graph's realm.
    ///
    /// Every unloaded request is asked for, every loaded one walked.
    fn walk_graph(&mut self, graph: u64, module: ModuleId) {
        let Some(realm) = self.loading.graph_mut(graph).map(|held| held.realm) else {
            return;
        };
        if !self.realm_is_alive(realm as usize) {
            return;
        }
        self.in_realm(realm as usize, |engine| engine.walk_module(graph, module));
    }

    fn walk_module(&mut self, graph: u64, module: ModuleId) {
        let Some(held) = self.loading.graph_mut(graph) else {
            return;
        };
        if !held.visited.insert(module) {
            return;
        }
        // The walk holds the graph open until every request is made, as step 2.c counts them first,
        // or an at-once loader would link too early.
        held.pending += 1;
        self.walk_requests(graph, module);
        if let Some(held) = self.loading.graph_mut(graph) {
            held.pending -= 1;
        }
        self.settle_graph(graph);
    }

    /// Asks for every request of `module` not yet loaded, and walks those that are.
    fn walk_requests(&mut self, graph: u64, module: ModuleId) {
        let requests = self.modules[module as usize].meta.requests.clone();
        let referrer = self.modules[module as usize].specifier.clone();
        for (at, request) in requests.iter().enumerate() {
            if self.loading.graph_mut(graph).is_none() {
                return;
            }
            let loaded = self.modules[module as usize]
                .loaded
                .get(at)
                .copied()
                .unwrap_or(NO_MODULE);
            if loaded != NO_MODULE {
                self.walk_module(graph, loaded);
                continue;
            }
            // A name the host claimed is not resolved at all.
            if let Some(&claimed) = self.realm.host_modules.get(&request.specifier) {
                self.modules[module as usize].loaded[at] = claimed;
                continue;
            }
            self.begin_request(
                graph,
                module,
                at,
                &referrer,
                &request.kind,
                &request.specifier,
                None,
            );
        }
    }

    /// Asks the loader for one module, or joins the fetch already asking for it.
    fn request_fetch(
        &mut self,
        graph: u64,
        referrer: ModuleId,
        at: usize,
        resolved: &str,
        kind: &str,
        wrote: String,
    ) {
        let realm = self.realm_index;
        let key = module_key(resolved, kind);
        if let Some(held) = self.loading.graph_mut(graph) {
            held.pending += 1;
        }
        if let Some(&fetch) = self.loading.in_flight.get(&(realm, key.clone()))
            && let Some(Some(waiting)) = self.loading.fetches.get_mut(fetch as usize)
        {
            waiting.waiters.push((graph, referrer, at));
            return;
        }
        let ticket = self.loading.add_fetch(Fetch {
            realm,
            key: key.clone(),
            wrote,
            waiters: vec![(graph, referrer, at)],
        });
        self.loading.in_flight.insert((realm, key), ticket);
        let answer = match self.loader.clone() {
            Some(loader) => {
                self.in_host(|engine| loader.begin_load(engine, LoadTicket(ticket), resolved, kind))
            }
            None => self
                .fallback_loader()
                .load(self, resolved, kind)
                .map(Load::Ready),
        };
        match answer {
            Ok(Load::Pending) => {}
            Ok(Load::Ready(source)) => self.finish_load(LoadTicket(ticket), Ok(source)),
            Err(why) => self.finish_load(LoadTicket(ticket), Err(why)),
        }
    }

    /// The end of a graph whose count has reached zero.
    fn settle_graph(&mut self, graph: u64) {
        let ready = self
            .loading
            .graph_mut(graph)
            .is_some_and(|held| held.pending == 0 && held.root != NO_MODULE);
        if !ready {
            return;
        }
        let Some(held) = self.loading.graphs.remove(&graph) else {
            return;
        };
        match held.done {
            Done::Requested { promise } => {
                crate::builtins::resolve_host_promise(self, promise, Value::UNDEFINED);
            }
            Done::Import {
                promise,
                phase,
                context,
            } => {
                let guard = self.root_all(&[Value::object(promise.raw()), context]);
                let linked =
                    self.in_realm(held.realm as usize, |engine| engine.link_told(held.root));
                match linked {
                    Ok(()) => {
                        self.queue_import_evaluation(
                            held.root,
                            phase,
                            Value::object(promise.raw()),
                            context,
                        );
                    }
                    Err(error) => crate::builtins::reject_host_promise(self, promise, error),
                }
                self.unroot(guard);
            }
        }
    }

    /// A graph that cannot be loaded, its promise rejected, and its later answers ignored.
    fn fail_graph(&mut self, graph: u64, error: Value) {
        if let Some(held) = self.loading.graphs.remove(&graph) {
            crate::builtins::reject_host_promise(self, held.done.promise(), error);
        }
    }
}
