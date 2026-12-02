// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Walking the heap with the edges named, the graph behind a heap snapshot.
//!
//! The engine supplies every live thing, its size and its named edges, and the format is the
//! runtime's business. [`HeapNode::snapshot_id`] holds across walks (`HeapIds`), so snapshots can
//! be compared. A walk allocates nothing on the JavaScript heap and runs no getter or trap.

use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::table::Internal;
use crate::value::Value;

/// What kind of thing a node is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum NodeKind {
    /// An ordinary object, an array, an error, a wrapper, anything with properties.
    Object,
    /// A function object, which is an object that is also called.
    Function,
    /// A string.
    String,
    /// A symbol.
    Symbol,
    /// An arbitrary-precision integer.
    BigInt,
    /// A captured-variable scope, a closure's environment.
    Scope,
    /// A compiled body.
    Code,
    /// A layout, what its objects' properties are and where they sit.
    Shape,
    /// A function state, the record a closure runs.
    ///
    /// Its own, or one its body's closures share.
    State,
    /// What the engine holds beside its things, one node each, as [`Engine::heap_usage`] counts.
    ///
    /// Unused store space, tables, cache-only bodies and stacks.
    ///
    /// [`Engine::heap_usage`]: crate::Engine::heap_usage
    System,
}

impl NodeKind {
    /// The tag an id carries, so that two kinds cannot share a number.
    const fn tag(self) -> u64 {
        match self {
            Self::Object => 0,
            Self::Function => 1,
            Self::String => 2,
            Self::Symbol => 3,
            Self::BigInt => 4,
            Self::Scope => 5,
            Self::Code => 6,
            Self::Shape => 7,
            Self::State => 8,
            Self::System => 9,
        }
    }

    /// What a snapshot reader calls it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Function => "closure",
            Self::String => "string",
            Self::Symbol => "symbol",
            Self::BigInt => "bigint",
            Self::Scope => "context",
            Self::Code | Self::State => "code",
            Self::Shape => "object shape",
            Self::System => "hidden",
        }
    }
}

/// What one thing points at another *as*.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum EdgeName {
    /// A named property.
    Property(String),
    /// An indexed one.
    Index(u32),
    /// Something the engine holds that no program named, by a constant string.
    Internal(&'static str),
}

/// One thing pointing at another.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HeapEdge {
    /// What it points at it *as*.
    pub name: EdgeName,
    /// Which node.
    pub to: u64,
}

/// One live thing.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HeapNode {
    /// Its id for the length of this walk.
    pub id: u64,
    /// Its id in every snapshot while it lives, odd and never reused.
    pub snapshot_id: u64,
    /// What kind of thing it is.
    pub kind: NodeKind,
    /// A class name, a function's name, or a short string's text.
    pub name: String,
    /// What it costs on its own, not counting what it points at.
    pub size: usize,
    /// What it points at.
    pub edges: Vec<HeapEdge>,
}

/// A place a walk starts from.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HeapRoot {
    /// What kind of root it is, the same words the collector's own accounting uses.
    pub why: &'static str,
    /// Which node.
    pub to: u64,
}

/// Heap snapshots and object tracking.
impl crate::Engine {
    /// The id a walk gives an object, for a host asking about it.
    #[must_use]
    pub fn heap_id(&self, object: ObjectId) -> u64 {
        self.door_object(object);
        node_id(NodeKind::Object, object.raw())
    }

    /// The live object a walk calls `id`, for `HeapProfiler.getObjectByHeapObjectId`.
    ///
    /// `None` for an id of anything else, or of an object gone since.
    #[must_use]
    pub fn heap_object(&self, id: u64) -> Option<ObjectId> {
        if id >> 32 != NodeKind::Object.tag() {
            return None;
        }
        let object = ObjectId::from_raw(u32::try_from(id & 0xffff_ffff).ok()?);
        self.objects.holds(object).then_some(object)
    }

    /// The id snapshots give an object while it lives ([`HeapNode::snapshot_id`]).
    ///
    /// What `HeapProfiler.getHeapObjectId` answers, kept from the first call or walk on.
    #[must_use]
    pub fn heap_snapshot_id(&mut self, object: ObjectId) -> u64 {
        self.door_object(object);
        u64::from(self.stable_id(OBJECTS, object.raw()))
    }

    /// The live object snapshots call `id`, for `HeapProfiler.getObjectByHeapObjectId`.
    ///
    /// `None` otherwise. It searches every id given, so it suits one question at a time.
    #[must_use]
    pub fn heap_object_by_snapshot_id(&self, id: u64) -> Option<ObjectId> {
        let ids = self.incremental.heap_ids.as_deref()?;
        let id = u32::try_from(id).ok()?;
        let (&raw, _) = ids.known[OBJECTS]
            .iter()
            .find(|&(_, &(given, _))| given == id)?;
        let object = ObjectId::from_raw(raw);
        self.objects.holds(object).then_some(object)
    }

    /// Tracks the heap's things over time.
    ///
    /// For the allocation timeline. Every live thing gets its id now, and each
    /// [`Self::heap_stats_update`] closes an interval. Allocation stacks are not kept.
    pub fn start_tracking_heap_objects(&mut self) {
        let mut every = [const { Vec::new() }; STORES];
        every[OBJECTS] = self.objects.ids().map(ObjectId::raw).collect();
        every[SCOPES] = self
            .scopes
            .ids()
            .map(crate::heap::scope::ScopeId::raw)
            .collect();
        every[STRINGS] = self
            .strings
            .ids()
            .map(crate::heap::string::StringId::raw)
            .collect();
        every[BIGINTS] = self
            .bigints
            .ids()
            .map(crate::heap::bigint::BigIntId::raw)
            .collect();
        every[SYMBOLS] = self
            .symbols
            .ids()
            .map(crate::heap::object::SymbolId::raw)
            .collect();
        every[CODES] = self.codes.ids().map(crate::function::CodeId::raw).collect();
        for (store, handles) in every.iter().enumerate() {
            for &raw in handles {
                self.stable_id(store, raw);
            }
        }
        let ids = self.incremental.heap_ids.get_or_insert_with(Box::default);
        // Everything given an id so far falls in the first interval.
        let (count, bytes) = ids
            .known
            .iter()
            .flat_map(|known| known.values())
            .fold((0u32, 0u64), |(count, bytes), &(_, size)| {
                (count + 1, bytes + u64::from(size))
            });
        ids.tracking = Some(Tracking {
            bounds: Vec::new(),
            now: vec![(count, bytes)],
            sent: Vec::new(),
        });
    }

    /// Stops tracking ([`Self::start_tracking_heap_objects`]), the intervals go. The ids stay.
    pub fn stop_tracking_heap_objects(&mut self) {
        if let Some(ids) = self.incremental.heap_ids.as_deref_mut() {
            ids.tracking = None;
            ids.pending = [const { Vec::new() }; CAGES];
        }
    }

    /// Whether the heap's things are being tracked.
    #[must_use]
    pub fn is_tracking_heap_objects(&self) -> bool {
        self.incremental
            .heap_ids
            .as_deref()
            .is_some_and(|ids| ids.tracking.is_some())
    }

    /// One allocation timeline step, `HeapProfiler.heapStatsUpdate`.
    ///
    /// New things get ids, the interval closes, and changed intervals are answered. Deaths count
    /// once a collection finds them.
    pub fn heap_stats_update(&mut self) -> Option<HeapStatsUpdate> {
        self.incremental.heap_ids.as_deref()?.tracking.as_ref()?;
        self.finish_deferred_sweep();
        let mut young: [Vec<u32>; CAGES] = [const { Vec::new() }; CAGES];
        for (cage, cells) in young.iter_mut().enumerate() {
            *cells = self.cage_numbered(cage as u8, |cage| cage.young_cells().collect());
        }
        for (cage, cells) in young.iter().enumerate() {
            for &raw in cells {
                self.stable_id(cage, raw);
            }
        }
        // The two arenas, few enough to look at whole.
        let arenas: Vec<(usize, u32)> = self
            .symbols
            .ids()
            .map(|id| (SYMBOLS, id.raw()))
            .chain(self.codes.ids().map(|id| (CODES, id.raw())))
            .collect();
        for (store, raw) in arenas {
            self.stable_id(store, raw);
        }
        let ids = self.incremental.heap_ids.as_deref_mut()?;
        let next = ids.next;
        let tracking = ids.tracking.as_mut()?;
        tracking.bounds.push(next);
        tracking.now.push((0, 0));
        let closed = tracking.bounds.len();
        tracking.sent.resize(closed, (0, 0));
        let mut changed = Vec::new();
        for (at, (&now, sent)) in tracking.now[..closed]
            .iter()
            .zip(tracking.sent.iter_mut())
            .enumerate()
        {
            if now != *sent {
                *sent = now;
                changed.push(HeapStatsInterval {
                    index: at as u32,
                    count: now.0,
                    size: now.1,
                });
            }
        }
        Some(HeapStatsUpdate {
            changed,
            last_seen_object_id: u64::from(next.saturating_sub(2).max(FIRST_ID)),
        })
    }

    /// The id of a thing of `store`, given now where it has none.
    fn stable_id(&mut self, store: usize, raw: u32) -> u32 {
        let young = store < CAGES && !self.cage_numbered(store as u8, |cage| cage.is_old(raw));
        self.stable_id_as(store, raw, young)
    }

    /// `Engine::stable_id`, the cell said to be young or not, as its marking left it.
    fn stable_id_as(&mut self, store: usize, raw: u32, young: bool) -> u32 {
        if let Some(&(id, _)) = self
            .incremental
            .heap_ids
            .as_deref()
            .and_then(|ids| ids.known[store].get(&raw))
        {
            return id;
        }
        let size = u32::try_from(self.heap_size(store, raw)).unwrap_or(u32::MAX);
        self.incremental
            .heap_ids
            .get_or_insert_with(Box::default)
            .give(store, raw, size, young)
    }

    /// What a thing of `store` costs on its own, as a walk counts it.
    fn heap_size(&self, store: usize, raw: u32) -> usize {
        match store {
            OBJECTS => self.objects.get(ObjectId::from_raw(raw)).memory(),
            SCOPES => self
                .scopes
                .get(crate::heap::scope::ScopeId::from_raw(raw))
                .memory(),
            STRINGS => self
                .strings
                .bytes_of(crate::heap::string::StringId::from_raw(raw)),
            BIGINTS => self
                .bigints
                .cell_bytes(crate::heap::bigint::BigIntId::from_raw(raw)),
            SYMBOLS => size_of::<crate::heap::object::Symbol>(),
            SHAPES => size_of::<crate::heap::shape::Shape>(),
            STATES => size_of::<crate::function::FunctionState>(),
            AGGREGATES => self.aggregates.as_deref().map_or(0, |cells| {
                crate::heap::aggregate::HEAD
                    + cells
                        .get(crate::heap::aggregate::AggregateId::from_raw(raw))
                        .bytes
                        .len()
            }),
            _ => self
                .codes
                .get(crate::function::CodeId::from_raw(raw))
                .budget_bytes(),
        }
    }

    /// A collection's marking is about to begin, where ids are kept.
    ///
    /// Cells given ids while young that are old now leave the minor list, and while tracking the
    /// young are noted.
    pub(crate) fn heap_ids_before_marking(&mut self) {
        let Some(mut ids) = self.incremental.heap_ids.take() else {
            return;
        };
        for (cage, young) in ids.young.iter_mut().enumerate() {
            if !young.is_empty() {
                self.cage_numbered(cage as u8, |cage| young.retain(|&raw| !cage.is_old(raw)));
            }
        }
        if ids.tracking.is_some() {
            for (cage, pending) in ids.pending.iter_mut().enumerate() {
                *pending = self.cage_numbered(cage as u8, |cage| cage.young_cells().collect());
            }
        }
        self.incremental.heap_ids = Some(ids);
    }

    /// A collection's marking is done, so the dead's ids are forgotten before the sweep.
    ///
    /// And while tracking, the young cells found live get ids before the sweep.
    pub(crate) fn heap_ids_after_marking(&mut self, minor: bool) {
        let Some(mut ids) = self.incremental.heap_ids.take() else {
            return;
        };
        for cage in 0..CAGES {
            let young = std::mem::take(&mut ids.young[cage]);
            let checked: Vec<u32> = if minor {
                young
            } else {
                ids.known[cage].keys().copied().collect()
            };
            let dead: Vec<u32> = self.cage_numbered(cage as u8, |held| {
                checked
                    .iter()
                    .copied()
                    .filter(|&raw| !held.is_marked(raw))
                    .collect()
            });
            for raw in dead {
                ids.forget(cage, raw);
            }
            // After a major collection every survivor is old. After a minor one the young list
            // keeps its live cells until the next collection finds them old.
            if minor {
                ids.young[cage] = checked
                    .into_iter()
                    .filter(|raw| ids.known[cage].contains_key(raw))
                    .collect();
            }
        }
        // Bodies and function states die at minor collections too. Symbols and layouts only at
        // major ones, where they are marked.
        ids.retain(CODES, |raw| {
            self.codes.is_marked(crate::function::CodeId::from_raw(raw))
        });
        if let Some(cells) = self.aggregates.as_deref() {
            ids.retain(AGGREGATES, |raw| {
                cells.is_marked(crate::heap::aggregate::AggregateId::from_raw(raw))
            });
        }
        ids.retain(STATES, |raw| {
            self.functions
                .is_marked(crate::function::FunctionId::from_raw(raw))
        });
        if !minor {
            ids.retain(SYMBOLS, |raw| {
                self.symbols
                    .is_marked(crate::heap::object::SymbolId::from_raw(raw))
            });
            ids.retain(SHAPES, |raw| {
                self.shapes
                    .is_marked(crate::heap::shape::ShapeId::from_raw(raw))
            });
        }
        let pending = std::mem::replace(&mut ids.pending, [const { Vec::new() }; CAGES]);
        self.incremental.heap_ids = Some(ids);
        for (cage, cells) in pending.into_iter().enumerate() {
            let live: Vec<u32> = self.cage_numbered(cage as u8, |held| {
                cells
                    .into_iter()
                    .filter(|&raw| held.is_marked(raw))
                    .collect()
            });
            for raw in live {
                self.stable_id_as(cage, raw, minor);
            }
        }
    }

    /// Where a walk begins, everything reachable without going through the heap.
    ///
    /// A snapshot needs these to tell "alive because the program holds it" from "alive because the
    /// engine does".
    #[must_use]
    pub fn heap_roots(&self) -> Vec<HeapRoot> {
        // A free function rather than a closure over `out`, the walk below wants to push directly
        // as well, and one borrow cannot be held while the other is taken.
        fn note(out: &mut Vec<HeapRoot>, why: &'static str, value: Value) {
            if let Some(id) = value_id(value) {
                out.push(HeapRoot { why, to: id });
            }
        }
        let mut out = Vec::new();
        note(
            &mut out,
            "the global object",
            Value::object(self.realm.global.raw()),
        );
        for &value in &self.roots {
            note(&mut out, "a built-in's roots", value);
        }
        for &value in &self.stack[..self.stack_top.min(self.stack.len())] {
            note(&mut out, "the operand stack", value);
        }
        for frame in &self.frames {
            note(&mut out, "a call frame", frame.this);
            out.push(HeapRoot {
                why: "a call frame",
                to: node_id(NodeKind::Code, frame.code.raw()),
            });
            if !frame.scope.is_none() {
                out.push(HeapRoot {
                    why: "a call frame",
                    to: node_id(NodeKind::Scope, frame.scope.raw()),
                });
            }
        }
        for module in &self.modules {
            if !module.namespace.is_none() {
                out.push(HeapRoot {
                    why: "a loaded module",
                    to: node_id(NodeKind::Object, module.namespace.raw()),
                });
            }
        }
        out.extend((0..SYSTEM.len() as u32).map(|at| HeapRoot {
            why: "the engine",
            to: node_id(NodeKind::System, at),
        }));
        out
    }

    /// The live objects with `prototype` on their chain, as `Runtime.queryObjects` answers.
    ///
    /// A new array of the running realm, after a major collection.
    ///
    /// # Panics
    /// If `prototype` is not an object of this engine.
    pub fn query_objects(&mut self, prototype: ObjectId) -> ObjectId {
        self.door_object(prototype);
        let held = self.root_object(prototype);
        self.collect_major();
        self.unroot(held);
        let objects: Vec<ObjectId> = self.objects.ids().collect();
        let mut found = Vec::new();
        for object in objects {
            // A chain is never longer than the objects there are. A guard all the same.
            let mut at = self.ordinary_prototype_of(object);
            for _ in 0..100_000 {
                if at.is_none() {
                    break;
                }
                if at == prototype {
                    found.push(Value::object(object.raw()));
                    break;
                }
                at = self.ordinary_prototype_of(at);
            }
        }
        self.new_array(found)
    }

    /// Walks every live thing, handing each to `visit` once.
    ///
    /// Nothing is allocated on the JavaScript heap and no program runs, so the graph a walk
    /// describes is the graph that was there when it started.
    pub fn walk_heap(&mut self, visit: &mut dyn FnMut(&HeapNode)) {
        // What the things of each store weigh, for its unused space and tables ([`SYSTEM`]).
        let mut weighed = [0_usize; SYSTEM.len()];
        let objects: Vec<ObjectId> = self.objects.ids().collect();
        for object in objects {
            weighed[0] += size_of_val(self.objects.get(object));
            let node = self.heap_node(object);
            visit(&node);
        }
        let scopes: Vec<crate::heap::scope::ScopeId> = self.scopes.ids().collect();
        for scope in scopes {
            let held = self.scopes.get(scope);
            let (parent, values) = (held.parent, held.values.to_vec());
            let mut edges = Vec::new();
            if !parent.is_none() {
                edges.push(HeapEdge {
                    name: EdgeName::Internal("parent"),
                    to: node_id(NodeKind::Scope, parent.raw()),
                });
            }
            let names = self.scopes.get(scope).info().names.clone();
            for (slot, &value) in values.iter().enumerate() {
                let Some(to) = value_id(value) else { continue };
                let name = match names.get(slot) {
                    Some(&name) if !name.is_none() => {
                        EdgeName::Property(self.strings.to_rust_string(name))
                    }
                    _ => EdgeName::Index(slot as u32),
                };
                edges.push(HeapEdge { name, to });
            }
            let snapshot_id = u64::from(self.stable_id(SCOPES, scope.raw()));
            weighed[1] += size_of_val(self.scopes.get(scope));
            visit(&HeapNode {
                id: node_id(NodeKind::Scope, scope.raw()),
                snapshot_id,
                kind: NodeKind::Scope,
                name: String::new(),
                size: self.scopes.get(scope).memory(),
                edges,
            });
        }
        let strings: Vec<crate::heap::string::StringId> = self.strings.ids().collect();
        for id in strings {
            // The first characters only, a snapshot that copied every string would be the heap
            // again, and a reader wants to recognize a string rather than read it.
            let text = self.strings.to_rust_string(id);
            let name = text.chars().take(64).collect();
            let snapshot_id = u64::from(self.stable_id(STRINGS, id.raw()));
            let size = self.strings.bytes_of(id);
            weighed[2] += size;
            visit(&HeapNode {
                id: node_id(NodeKind::String, id.raw()),
                snapshot_id,
                kind: NodeKind::String,
                name,
                size,
                edges: Vec::new(),
            });
        }
        // The three non-object kinds an edge can point at, so no edge ends nowhere.
        let symbols: Vec<crate::heap::object::SymbolId> = self.symbols.ids().collect();
        for id in symbols {
            let described = self.symbols.get(id).description;
            let name = described.map_or_else(String::new, |text| self.strings.to_rust_string(text));
            let snapshot_id = u64::from(self.stable_id(SYMBOLS, id.raw()));
            weighed[6] += size_of::<crate::heap::object::Symbol>();
            visit(&HeapNode {
                id: node_id(NodeKind::Symbol, id.raw()),
                snapshot_id,
                kind: NodeKind::Symbol,
                name,
                size: size_of::<crate::heap::object::Symbol>(),
                edges: Vec::new(),
            });
        }
        let bigints: Vec<crate::heap::bigint::BigIntId> = self.bigints.ids().collect();
        for id in bigints {
            let size = self.bigints.cell_bytes(id);
            weighed[3] += size;
            let snapshot_id = u64::from(self.stable_id(BIGINTS, id.raw()));
            visit(&HeapNode {
                id: node_id(NodeKind::BigInt, id.raw()),
                snapshot_id,
                kind: NodeKind::BigInt,
                name: String::new(),
                size,
                edges: Vec::new(),
            });
        }
        // WebAssembly's compact aggregates, named by kind and type number, references as edges.
        let aggregates: Vec<crate::heap::aggregate::AggregateId> = self
            .aggregates
            .as_deref()
            .map_or_else(Vec::new, |cells| cells.ids().collect());
        for id in aggregates {
            let Some(node) = self.aggregate_node(id) else {
                continue;
            };
            visit(&node);
        }
        let codes: Vec<crate::function::CodeId> = self.codes.ids().collect();
        for id in codes {
            let body = std::rc::Rc::clone(self.codes.get(id));
            let mut edges = Vec::new();
            // What a body keeps alive, its source, name and constants, nested bodies among them.
            for (what, value) in [("source", body.source), ("name", body.name)] {
                if !value.is_none() {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal(what),
                        to: node_id(NodeKind::String, value.raw()),
                    });
                }
            }
            for constant in &body.constants {
                match constant {
                    crate::bytecode::Constant::String(text) => edges.push(HeapEdge {
                        name: EdgeName::Internal("constant"),
                        to: node_id(NodeKind::String, text.raw()),
                    }),
                    crate::bytecode::Constant::BigInt(number) => edges.push(HeapEdge {
                        name: EdgeName::Internal("constant"),
                        to: node_id(NodeKind::BigInt, number.raw()),
                    }),
                    crate::bytecode::Constant::Function(nested) => edges.push(HeapEdge {
                        name: EdgeName::Internal("body"),
                        to: node_id(NodeKind::Code, nested.raw()),
                    }),
                    _ => {}
                }
            }
            // The state its closures share, which it keeps for the next one.
            let shared = body.shared_state.get();
            if !shared.is_none() {
                edges.push(HeapEdge {
                    name: EdgeName::Internal("shared_state"),
                    to: node_id(NodeKind::State, shared.raw()),
                });
            }
            let snapshot_id = u64::from(self.stable_id(CODES, id.raw()));
            // Its share of the tables it has in common with its copies, as a collection weighs it.
            visit(&HeapNode {
                id: node_id(NodeKind::Code, id.raw()),
                snapshot_id,
                kind: NodeKind::Code,
                name: self.strings.to_rust_string(body.name),
                size: body.budget_bytes(),
                edges,
            });
        }
        // The layouts, each with its parent, its prototype and the layout its field holds. The
        // objects point at theirs.
        let shapes: Vec<crate::heap::shape::ShapeId> = self.shapes.ids().collect();
        for id in shapes {
            let held = self.shapes.get(id);
            let mut edges = Vec::new();
            for (what, shape) in [
                ("back_pointer", held.parent),
                ("field_type", held.fit().field_type),
            ] {
                if !shape.is_none() {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal(what),
                        to: node_id(NodeKind::Shape, shape.raw()),
                    });
                }
            }
            if !held.proto.is_none() {
                edges.push(HeapEdge {
                    name: EdgeName::Internal("prototype"),
                    to: node_id(NodeKind::Object, held.proto.raw()),
                });
            }
            let snapshot_id = u64::from(self.stable_id(SHAPES, id.raw()));
            weighed[4] += size_of::<crate::heap::shape::Shape>();
            visit(&HeapNode {
                id: node_id(NodeKind::Shape, id.raw()),
                snapshot_id,
                kind: NodeKind::Shape,
                name: "system / Map".to_string(),
                size: size_of::<crate::heap::shape::Shape>(),
                edges,
            });
        }
        // The function states. A closure points at its own, a body at the one its closures share.
        let states: Vec<crate::function::FunctionId> = self.functions.ids().collect();
        for id in states {
            let snapshot_id = u64::from(self.stable_id(STATES, id.raw()));
            weighed[5] += size_of::<crate::function::FunctionState>();
            visit(&HeapNode {
                id: node_id(NodeKind::State, id.raw()),
                snapshot_id,
                kind: NodeKind::State,
                name: "system / FunctionState".to_string(),
                size: size_of::<crate::function::FunctionState>(),
                edges: Vec::new(),
            });
        }
        // What the engine holds beside its things, each store's bytes past what its things weigh,
        // and what no thing holds.
        let held = [
            self.objects.memory(),
            self.scopes.memory(),
            self.strings.memory(),
            self.bigints.memory(),
            self.shapes.memory(),
            self.functions.memory(),
            self.symbols.memory(),
            self.codes.memory(),
            self.cached_bytes(),
            self.table_bytes(),
        ];
        for (at, (name, held)) in SYSTEM.iter().zip(held).enumerate() {
            visit(&HeapNode {
                id: node_id(NodeKind::System, at as u32),
                snapshot_id: u64::from(SYSTEM_IDS) + 2 * at as u64,
                kind: NodeKind::System,
                name: (*name).to_string(),
                size: held.saturating_sub(weighed[at]),
                edges: Vec::new(),
            });
        }
    }

    /// One compact cell's node, its references as edges.
    fn aggregate_node(&mut self, id: crate::heap::aggregate::AggregateId) -> Option<HeapNode> {
        use crate::wasm::runtime::CellPlace;
        let cells = self.aggregates.as_deref()?;
        let aggregate = cells.get(id);
        let (canonical, size) = (
            aggregate.canonical,
            crate::heap::aggregate::HEAD + aggregate.bytes.len(),
        );
        let refs = self
            .wasm
            .as_deref()?
            .gc_cells
            .get(canonical as usize)?
            .as_ref()?;
        let bytes = &aggregate.bytes;
        let word = |at: usize, width: usize| {
            bytes[at..at + width]
                .iter()
                .rev()
                .fold(0u64, |held, &byte| held << 8 | u64::from(byte))
        };
        let reference = |place: CellPlace, offset: usize| match place {
            CellPlace::Handle(at) => value_id(Value::from_bits(
                rockjumper_jit::layout::TAG_AGGREGATE | word(at as usize + offset, 4),
            )),
            CellPlace::Value(at) => value_id(Value::from_bits(word(at as usize + offset, 8))),
            CellPlace::Num(_) => None,
        };
        let mut edges = Vec::new();
        if refs.array {
            let width = match refs.places.first() {
                Some(CellPlace::Handle(_)) => 4,
                _ => 8,
            };
            for index in 0..aggregate.length() {
                if let Some(to) = refs
                    .places
                    .first()
                    .and_then(|&place| reference(place, index as usize * width))
                {
                    edges.push(HeapEdge {
                        name: EdgeName::Index(index),
                        to,
                    });
                }
            }
        } else {
            for (index, &place) in refs.places.iter().enumerate() {
                if let Some(to) = reference(place, 0) {
                    edges.push(HeapEdge {
                        name: EdgeName::Index(index as u32),
                        to,
                    });
                }
            }
        }
        let kind = if refs.array {
            "WebAssembly array"
        } else {
            "WebAssembly struct"
        };
        let snapshot_id = u64::from(self.stable_id(AGGREGATES, id.raw()));
        Some(HeapNode {
            id: AGGREGATE_TAG << 32 | u64::from(id.raw()),
            snapshot_id,
            kind: NodeKind::Object,
            name: format!("{kind} #{canonical}"),
            size,
            edges,
        })
    }

    /// One object, with its edges named.
    fn heap_node(&mut self, object: ObjectId) -> HeapNode {
        let mut edges = Vec::new();
        let (shape, size) = {
            let held = self.objects.get(object);
            (held.shape, held.memory())
        };
        let prototype = self.ordinary_prototype_of(object);
        if !prototype.is_none() {
            edges.push(HeapEdge {
                name: EdgeName::Internal("prototype"),
                to: node_id(NodeKind::Object, prototype.raw()),
            });
        }
        edges.push(HeapEdge {
            name: EdgeName::Internal("map"),
            to: node_id(NodeKind::Shape, shape.raw()),
        });
        // Out of the layout, not through `[[Get]]`, a snapshot describes what is there, and a
        // getter is a program's opinion about what should be.
        for (key, location) in self.shapes.properties_of(shape) {
            let value = self.objects.get(object).slot(location.slot);
            let Some(to) = value_id(value) else { continue };
            let name = match key {
                PropertyKey::Index(index) => EdgeName::Index(index),
                PropertyKey::Name(id) => EdgeName::Property(self.strings.to_rust_string(id)),
                PropertyKey::Symbol(_) | PropertyKey::Private(_) => EdgeName::Internal("symbol"),
            };
            edges.push(HeapEdge { name, to });
        }
        for index in self.objects.get(object).elements.indices() {
            let value = self
                .objects
                .get(object)
                .elements
                .get(index)
                .unwrap_or(Value::EMPTY);
            if let Some(to) = value_id(value) {
                edges.push(HeapEdge {
                    name: EdgeName::Index(index),
                    to,
                });
            }
        }
        let (kind, name) = self.heap_internals(object, &mut edges);
        let snapshot_id = u64::from(self.stable_id(OBJECTS, object.raw()));
        HeapNode {
            id: node_id(NodeKind::Object, object.raw()),
            snapshot_id,
            kind,
            name,
            size,
            edges,
        }
    }

    /// The edges an object has that no program named, and what to call it.
    fn heap_internals(
        &mut self,
        object: ObjectId,
        edges: &mut Vec<HeapEdge>,
    ) -> (NodeKind, String) {
        let internal = |edges: &mut Vec<HeapEdge>, what: &'static str, value: Value| {
            if let Some(to) = value_id(value) {
                edges.push(HeapEdge {
                    name: EdgeName::Internal(what),
                    to,
                });
            }
        };
        match *self.objects.get(object).data() {
            ObjectData::Function {
                state,
                scope: closed_over,
                ..
            } => {
                let held = self.functions.get(state);
                // Named for what each is and skipped where nothing, so no edge points at slot zero.
                let mut held_edges: Vec<(&'static str, Value)> = Vec::new();
                let (code, scope) = match &held.kind {
                    crate::function::FunctionKind::Js { code, home } => {
                        let scope = &closed_over;
                        if !home.is_none() {
                            held_edges.push(("home", Value::object(home.raw())));
                        }
                        (Some(*code), Some(*scope))
                    }
                    crate::function::FunctionKind::Bound { target, this, args } => {
                        held_edges.push(("target", Value::object(target.raw())));
                        held_edges.push(("this", *this));
                        held_edges.extend(args.iter().map(|&value| ("argument", value)));
                        (None, None)
                    }
                    // What a native closes over, where it closes over anything, and the name it was
                    // made with, its own once `name` names another.
                    crate::function::FunctionKind::Native { .. } => {
                        if held.initial_name.is_some() {
                            held_edges
                                .push(("initial name", Value::string(held.initial_name.raw())));
                        }
                        (None, Some(closed_over))
                    }
                };
                let fields = held.fields;
                edges.push(HeapEdge {
                    name: EdgeName::Internal("state"),
                    to: node_id(NodeKind::State, state.raw()),
                });
                if let Some(code) = code {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal("code"),
                        to: node_id(NodeKind::Code, code.raw()),
                    });
                }
                if let Some(scope) = scope
                    && !scope.is_none()
                {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal("scope"),
                        to: node_id(NodeKind::Scope, scope.raw()),
                    });
                }
                // A class constructor's field initializers, which are a program and hold whatever
                // that program closed over.
                if !fields.is_none() {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal("fields"),
                        to: node_id(NodeKind::Object, fields.raw()),
                    });
                }
                for (what, value) in held_edges {
                    internal(edges, what, value);
                }
                let name = self.function_name_text(object);
                (NodeKind::Function, name)
            }
            ObjectData::Primitive(value) => {
                internal(edges, "wrapped", value);
                (NodeKind::Object, "wrapper".to_string())
            }
            ObjectData::Internal(index) => {
                let kind = self.internal_edges(index, edges);
                (NodeKind::Object, kind.to_string())
            }
            ObjectData::Proxy {
                target, handler, ..
            } => {
                internal(edges, "target", Value::object(target.raw()));
                internal(edges, "handler", Value::object(handler.raw()));
                (NodeKind::Object, "Proxy".to_string())
            }
            // What it settled with, or, while it is pending, what is waiting on it.
            ObjectData::Promise { flags, word } => {
                if !crate::builtins::promise::pending(flags) {
                    internal(edges, "value", Value::from_bits(word));
                } else if word != 0 {
                    // SAFETY: a pending promise's word is its live run, and nothing runs while a
                    // snapshot is taken.
                    for &value in unsafe { crate::builtins::promise::run_values(word) } {
                        internal(edges, "reaction", value);
                    }
                }
                (NodeKind::Object, "Promise".to_string())
            }
            // Its function, its receiver, and what its frame holds.
            ObjectData::Generator { frame, .. } => {
                let frame = crate::generator::GeneratorFrame::at(frame);
                internal(edges, "function", frame.function());
                internal(edges, "this", frame.this());
                // SAFETY: nothing runs while a snapshot is taken.
                for &value in unsafe { frame.live() } {
                    internal(edges, "frame", value);
                }
                (NodeKind::Object, "Generator".to_string())
            }
            ObjectData::RegExp(_) => (NodeKind::Object, "RegExp".to_string()),
            // A weak collection's entries are not edges, they keep nothing alive, and drawing them
            // would make a snapshot say the opposite of what is true.
            ObjectData::Table { kind, .. } => {
                let kind = crate::heap::ordered::TableKind::from_bits(kind);
                if !kind.weak() {
                    for (key, value) in self.table_entries(object) {
                        internal(edges, "key", key);
                        if !kind.keys_only() {
                            internal(edges, "value", value);
                        }
                    }
                }
                let name = match kind {
                    crate::heap::ordered::TableKind::Map => "Map",
                    crate::heap::ordered::TableKind::Set => "Set",
                    crate::heap::ordered::TableKind::WeakMap => "WeakMap",
                    crate::heap::ordered::TableKind::WeakSet => "WeakSet",
                };
                (NodeKind::Object, name.to_string())
            }
            ObjectData::TableIterator { state, .. } => {
                let name = if state & rockjumper_jit::layout::ITERATOR_OF_SET != 0 {
                    "Set Iterator"
                } else {
                    "Map Iterator"
                };
                (NodeKind::Object, name.to_string())
            }
            ObjectData::Array { .. } => (NodeKind::Object, "Array".to_string()),
            ObjectData::Error => (NodeKind::Object, "Error".to_string()),
            ObjectData::Date(_) => (NodeKind::Object, "Date".to_string()),
            ObjectData::Namespace => (NodeKind::Object, "Module".to_string()),
            ObjectData::Arguments { .. } => (NodeKind::Object, "Arguments".to_string()),
            ObjectData::Ordinary { class, .. } if class.is_none() => {
                (NodeKind::Object, "Object".to_string())
            }
            // A host object is named for its class, its fields properties, a compact cell's wrapper
            // its cell.
            ObjectData::HostExotic { class, word }
                if self
                    .wasm
                    .as_deref()
                    .is_some_and(|runtime| runtime.wrapper_class == Some(class)) =>
            {
                edges.push(HeapEdge {
                    name: EdgeName::Internal("aggregate"),
                    to: AGGREGATE_TAG << 32 | (word & u64::from(u32::MAX)),
                });
                (NodeKind::Object, self.host_class_name(class).to_string())
            }
            ObjectData::Ordinary { class, .. } | ObjectData::HostExotic { class, .. } => {
                (NodeKind::Object, self.host_class_name(class).to_string())
            }
        }
    }

    /// What a side-table entry points at, and what the object is called because of it.
    fn internal_edges(&self, index: u32, edges: &mut Vec<HeapEdge>) -> &'static str {
        // Copied out first, naming an edge reads a string, which needs the engine.
        enum Held {
            One(&'static str, Value),
            Buffer(&'static str, usize),
            Plain(&'static str),
        }
        let held = match self.internals.get(index as usize) {
            Some(Internal::Buffer(buffer)) => Held::Buffer(
                if buffer.shared {
                    "SharedArrayBuffer"
                } else {
                    "ArrayBuffer"
                },
                buffer.bytes.len(),
            ),
            Some(Internal::View(view)) => {
                let owner = self
                    .buffer(view.buffer)
                    .filter(|buffer| buffer.owner.is_some())
                    .map_or(Value::EMPTY, |buffer| Value::object(buffer.owner.raw()));
                Held::One("TypedArray", owner)
            }
            // Its bytes are its own, with no `ArrayBuffer` object to point at yet.
            Some(Internal::OwnView(_)) => Held::One("TypedArray", Value::EMPTY),
            Some(Internal::Sandbox(sandbox)) => Held::One("Global", Value::object(sandbox.raw())),
            Some(Internal::External(_)) => Held::Plain("External"),
            // A group's wrappers, by their place in the list, what a snapshot of a page shows as
            // keeping a wrapper nothing else reaches alive. Indices, not names, nothing to read.
            Some(Internal::Members(members)) => {
                let held = members.iter().enumerate();
                edges.extend(held.map(|(at, member)| HeapEdge {
                    name: EdgeName::Index(at as u32),
                    to: node_id(NodeKind::Object, member.raw()),
                }));
                Held::Plain("MemberList")
            }
            _ => Held::Plain("Object"),
        };
        match held {
            Held::One(what, value) => {
                if let Some(to) = value_id(value) {
                    edges.push(HeapEdge {
                        name: EdgeName::Internal("held"),
                        to,
                    });
                }
                what
            }
            Held::Buffer(what, bytes) => {
                // The bytes are not a node, nothing points at them but this, so they are counted
                // here, where a reader looking for the megabyte will find it.
                edges.push(HeapEdge {
                    name: EdgeName::Internal("bytes"),
                    to: bytes as u64 | BYTES,
                });
                what
            }
            Held::Plain(what) => what,
        }
    }

    /// The numbers an object holds, named as [`Self::walk_heap`] names its edges.
    ///
    /// A walk's edges go to things on the heap, and a number is none. A snapshot that shows numbers
    /// as nodes, node's `exposeNumericValues`, asks for them here. Read from the layout and the
    /// elements, with no getter run, and empty for a dead id.
    #[must_use]
    pub fn heap_number_edges(&mut self, object: ObjectId) -> Vec<(EdgeName, f64)> {
        let Some(held) = self.objects.try_get(object) else {
            return Vec::new();
        };
        // Gathered first, since naming a key reads a string, which needs the engine.
        let mut keyed = Vec::new();
        for (key, location) in self.shapes.properties_of(held.shape) {
            let value = held.slot(location.slot);
            if value.is_number() {
                keyed.push((key, value.as_number()));
            }
        }
        let mut out: Vec<(EdgeName, f64)> = Vec::new();
        for index in held.elements.indices() {
            if let Some(value) = held.elements.get(index)
                && value.is_number()
            {
                out.push((EdgeName::Index(index), value.as_number()));
            }
        }
        let named = keyed.into_iter().map(|(key, number)| {
            let name = match key {
                PropertyKey::Index(index) => EdgeName::Index(index),
                PropertyKey::Name(id) => EdgeName::Property(self.strings.to_rust_string(id)),
                PropertyKey::Symbol(_) | PropertyKey::Private(_) => EdgeName::Internal("symbol"),
            };
            (name, number)
        });
        let mut all: Vec<(EdgeName, f64)> = named.collect();
        all.append(&mut out);
        all
    }

    /// A function object's `name`, read from its layout, empty for a dead id.
    pub(crate) fn function_name_text(&mut self, object: ObjectId) -> String {
        let Some(held) = self.objects.try_get(object) else {
            return String::new();
        };
        let key = self.realm.keys.name;
        let Some(location) = self.shapes.lookup(held.shape, key) else {
            return String::new();
        };
        let value = held.slot(location.slot);
        if !value.is_string() {
            return String::new();
        }
        self.strings
            .to_rust_string(crate::heap::string::StringId::from_raw(value.as_handle()))
    }
}

/// One step of the allocation timeline ([`Engine::heap_stats_update`]).
///
/// [`Engine::heap_stats_update`]: crate::Engine::heap_stats_update
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeapStatsUpdate {
    /// The changed intervals since the last step, each `[index, count, size]`.
    pub changed: Vec<HeapStatsInterval>,
    /// The last id given, `HeapProfiler.lastSeenObjectId`'s.
    pub last_seen_object_id: u64,
}

/// One timeline interval's live things, its number, count and bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeapStatsInterval {
    /// The interval's number, from the first.
    pub index: u32,
    /// How many of its things live.
    pub count: u32,
    /// Their bytes.
    pub size: u64,
}

/// The stores ids are kept by, the four cages, then the two arenas.
const OBJECTS: usize = 0;
const SCOPES: usize = 1;
const STRINGS: usize = 2;
const BIGINTS: usize = 3;
const SYMBOLS: usize = 4;
const CODES: usize = 5;
const SHAPES: usize = 6;
const STATES: usize = 7;
/// The compact WebAssembly cells, whose ids a collection forgets by their marks.
const AGGREGATES: usize = 8;
const CAGES: usize = 4;
const STORES: usize = 9;

/// The tag of a compact cell's node id, shown as an object.
const AGGREGATE_TAG: u64 = 10;

/// The engine's [`NodeKind::System`] nodes, by index, as [`Engine::walk_heap`] weighs them.
///
/// [`Engine::walk_heap`]: crate::Engine::walk_heap
const SYSTEM: [&str; 10] = [
    "system / unused space (objects)",
    "system / unused space (scopes)",
    "system / unused space and table (strings)",
    "system / unused space (big integers)",
    "system / unused space and copy plans (layouts)",
    "system / unused space (function states)",
    "system / unused space (symbols)",
    "system / bodies' slab",
    "system / CompilationCache and dead bodies",
    "system / engine stacks and inline cache tables",
];

/// The snapshot id of the first of them. The rest follow, odd, below [`FIRST_ID`].
const SYSTEM_IDS: u32 = 901;

/// The first id given, odd, the numbers below for a host's own nodes.
const FIRST_ID: u32 = 1001;

/// The ids snapshots give the heap's things, kept for the engine's life.
///
/// A dead thing's handle is reused, so ids are forgotten after marking and before the sweep.
#[derive(Default)]
pub(crate) struct HeapIds {
    /// Each store's things given an id, by handle, with the bytes counted.
    known: [rustc_hash::FxHashMap<u32, (u32, u32)>; STORES],
    /// The cage handles given ids while young, by cage.
    young: [Vec<u32>; CAGES],
    /// The next id to give, zero before the first.
    next: u32,
    /// The allocation timeline, while a host tracks the heap.
    tracking: Option<Tracking>,
    /// The cells young as the collection under way began, by cage, while tracking.
    pending: [Vec<u32>; CAGES],
}

/// The allocation timeline.
struct Tracking {
    /// The first id past each interval closed, interval `i` holds the ids from `bounds[i - 1]` on.
    bounds: Vec<u32>,
    /// Each interval's live things and bytes, the open one last.
    now: Vec<(u32, u64)>,
    /// Each closed interval's as the last step reported them.
    sent: Vec<(u32, u64)>,
}

impl HeapIds {
    /// Gives a thing its id.
    fn give(&mut self, store: usize, raw: u32, size: u32, young: bool) -> u32 {
        let id = self.next.max(FIRST_ID);
        self.next = id + 2;
        self.known[store].insert(raw, (id, size));
        if young {
            self.young[store].push(raw);
        }
        if let Some(open) = self
            .tracking
            .as_mut()
            .and_then(|tracking| tracking.now.last_mut())
        {
            open.0 += 1;
            open.1 += u64::from(size);
        }
        id
    }

    /// Forgets the ids of a store's things `live` says are dead.
    fn retain(&mut self, store: usize, live: impl Fn(u32) -> bool) {
        let dead: Vec<u32> = self.known[store]
            .keys()
            .copied()
            .filter(|&raw| !live(raw))
            .collect();
        for raw in dead {
            self.forget(store, raw);
        }
    }

    /// Forgets a dead thing's id, and takes it out of its interval.
    fn forget(&mut self, store: usize, raw: u32) {
        let Some((id, size)) = self.known[store].remove(&raw) else {
            return;
        };
        if let Some(tracking) = self.tracking.as_mut() {
            let at = tracking.bounds.partition_point(|&bound| bound <= id);
            if let Some(interval) = tracking.now.get_mut(at) {
                interval.0 = interval.0.saturating_sub(1);
                interval.1 = interval.1.saturating_sub(u64::from(size));
            }
        }
    }
}

/// The bit marking an id as a byte count rather than a node.
///
/// An `ArrayBuffer`'s bytes have no identity, so they weigh the edge.
pub const BYTES: u64 = 1 << 63;

/// The id a kind and an arena index make.
const fn node_id(kind: NodeKind, index: u32) -> u64 {
    (kind.tag() << 32) | index as u64
}

/// Which node a value is, or `None` for one that is not on the heap.
fn value_id(value: Value) -> Option<u64> {
    if value.is_empty() {
        return None;
    }
    if value.is_object() {
        return Some(node_id(NodeKind::Object, value.as_handle()));
    }
    if value.is_string() {
        return Some(node_id(NodeKind::String, value.as_handle()));
    }
    if value.is_symbol() {
        return Some(node_id(NodeKind::Symbol, value.as_handle()));
    }
    if value.is_bigint() {
        return Some(node_id(NodeKind::BigInt, value.as_handle()));
    }
    if let Some(handle) = value.as_aggregate() {
        return Some(AGGREGATE_TAG << 32 | u64::from(handle));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{CAGES, OBJECTS};

    #[test]
    fn a_minor_collection_forgets_the_young_dead_ones_ids() {
        let mut engine = crate::Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
        if crate::switches::incremental_stress() != 0 {
            return;
        }
        let old = engine.new_object(crate::heap::object::ObjectId::NONE);
        let held = engine.root_object(old);
        engine.collect_major();
        let old_id = engine.heap_snapshot_id(old);
        let collections = engine.collections();
        let young: Vec<u32> = (0..1000)
            .map(|_| engine.new_object(crate::heap::object::ObjectId::NONE).raw())
            .collect();
        for &raw in &young {
            engine.stable_id(OBJECTS, raw);
        }
        assert_eq!(engine.collections(), collections, "no collection between");
        let ids = engine.incremental.heap_ids.as_deref().expect("ids kept");
        assert!(
            young.iter().all(|raw| ids.young[OBJECTS].contains(raw)),
            "given while young"
        );
        engine.collect();
        assert!(engine.collections() > collections);
        let ids = engine.incremental.heap_ids.as_deref().expect("ids kept");
        let kept = young
            .iter()
            .filter(|raw| ids.known[OBJECTS].contains_key(raw))
            .count();
        // The machine stack is scanned for roots, a handle or two left in a register may live.
        assert!(kept < 10, "{kept} of the dead young ones' ids kept");
        assert!(ids.young.iter().take(CAGES).all(|list| list.len() < 10));
        assert_eq!(
            engine.heap_snapshot_id(old),
            old_id,
            "the old one keeps its id"
        );
        engine.unroot(held);
    }
}
