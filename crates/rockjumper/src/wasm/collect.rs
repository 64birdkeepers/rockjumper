// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Wasm store is collected, an entry goes when nothing can reach it.
//!
//! An entry lives while an object standing for it, another entry naming it or its memory's buffer
//! does. Each marking round of a major collection marks what was reached since the last
//! ([`Engine::trace_reached_wasm`]), and while Wasm code runs, and in minor collections, the
//! whole store is a root. A dead entry's slot is reused.
//!
//! [`Engine::trace_reached_wasm`]: crate::Engine::trace_reached_wasm

use std::rc::Rc;

use super::runtime::{
    Compiled, ExceptionData, FuncEntry, FuncKind, Global, Instance, Memory, Runtime, Table, Tag,
};
use crate::engine::Tracer;
use crate::heap::object::ObjectId;
use crate::value::Value;

/// How many major collections in a row may wait for wasm to stop.
const DEFERRED_MOST: u32 = 2;

/// The eight kinds of entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Func,
    Instance,
    Memory,
    Table,
    Global,
    Tag,
    Exception,
    Module,
}

const KINDS: usize = 8;

impl Kind {
    const ALL: [Self; KINDS] = [
        Self::Func,
        Self::Instance,
        Self::Memory,
        Self::Table,
        Self::Global,
        Self::Tag,
        Self::Exception,
        Self::Module,
    ];

    /// An entry reached as a tracer notes it, kind above index in one word.
    #[inline]
    pub(crate) fn note(self, index: u32) -> u64 {
        ((self as u64) << 32) | u64::from(index)
    }

    /// The entry a note names.
    fn of(noted: u64) -> (Self, u32) {
        (Self::ALL[(noted >> 32) as usize % KINDS], noted as u32)
    }
}

/// One bit per entry.
#[derive(Debug, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn get(&self, at: u32) -> bool {
        self.0
            .get(at as usize / 64)
            .is_some_and(|word| word & (1 << (at % 64)) != 0)
    }

    /// Sets a bit, answering whether it was clear.
    fn set(&mut self, at: u32) -> bool {
        let (word, bit) = (at as usize / 64, at % 64);
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        let clear = self.0[word] & (1 << bit) == 0;
        self.0[word] |= 1 << bit;
        clear
    }

    fn clear(&mut self, at: u32) {
        if let Some(word) = self.0.get_mut(at as usize / 64) {
            *word &= !(1 << (at % 64));
        }
    }
}

/// What the collector keeps of the store.
#[derive(Debug, Default)]
pub(crate) struct Collected {
    /// Whether the collection under way collects the store, rather than treating it as a root.
    on: bool,
    /// A major collection waits for wasm to stop running, one due meanwhile taken as minor.
    ///
    /// The next way out of wasm takes it with the store ([`Engine::repay_wasm_collection`]).
    ///
    /// [`Engine::repay_wasm_collection`]: crate::Engine::repay_wasm_collection
    owed: bool,
    deferred: u32,
    /// The entries this collection's marking has reached, by kind.
    marked: [Bits; KINDS],
    /// The parked runs it has traced, by slot ([`crate::wasm::jspi::Parked`]).
    parked: Bits,
    /// The empty entries by kind, and again as lists to make the next one in.
    vacant: [Bits; KINDS],
    free: [Vec<u32>; KINDS],
    /// How many entries of each kind have died, for the report.
    freed: [u64; KINDS],
    /// What an emptied instance or module slot holds, a module with nothing in it.
    nothing: Option<Rc<Compiled>>,
}

impl Collected {
    /// How many entries of a kind are alive, of `len` slots.
    pub(crate) fn live(&self, kind: Kind, len: usize) -> usize {
        len - self.free[kind as usize].len()
    }

    /// The slots of a kind holding an entry, of `len`, empty words skipped at once.
    pub(crate) fn occupied(&self, kind: Kind, len: usize) -> impl Iterator<Item = u32> + '_ {
        let vacant = &self.vacant[kind as usize].0;
        (0..len.div_ceil(64)).flat_map(move |word| {
            let mut held = !vacant.get(word).copied().unwrap_or(0);
            if (word + 1) * 64 > len {
                held &= (1u64 << (len % 64)) - 1;
            }
            std::iter::from_fn(move || {
                (held != 0).then(|| {
                    let bit = held.trailing_zeros();
                    held &= held - 1;
                    (word * 64) as u32 + bit
                })
            })
        })
    }

    /// How many entries of a kind have died.
    pub(crate) fn freed(&self, kind: Kind) -> u64 {
        self.freed[kind as usize]
    }

    fn nothing(&mut self) -> Rc<Compiled> {
        Rc::clone(self.nothing.get_or_insert_with(|| {
            Rc::new(Compiled {
                lowered: std::sync::Arc::new(super::runtime::Lowered {
                    module: super::decode::Module::default(),
                    codes: Vec::new(),
                    layouts: Vec::new(),
                    func_types: Vec::new(),
                    canonical: Vec::new(),
                    imported: 0,
                    call_sites: vec![0],
                    memory_kinds: Box::new([]),
                    tables_wide: Box::new([]),
                    global_types: Box::new([]),
                    tag_types: Box::new([]),
                    placed: Box::new([]),
                    hot: Box::new([]),
                }),
                options: super::strings::CompileOptions::default(),
                wire: std::sync::Arc::from(&[][..]),
                hashed: std::cell::OnceCell::new(),
                streamed_from: std::cell::OnceCell::new(),
                tiered: std::cell::RefCell::default(),
                direct_sites: std::cell::RefCell::default(),
                feedback: std::cell::RefCell::default(),
                budgets: Box::new([]),
                tiering: Box::new([]),
            })
        }))
    }
}

/// Puts `value` in a free slot of `list`, or at its end. Answers the index.
fn put<T>(list: &mut Vec<T>, reused: Option<u32>, value: T) -> u32 {
    if let Some(index) = reused {
        list[index as usize] = value;
        index
    } else {
        list.push(value);
        list.len() as u32 - 1
    }
}

impl Runtime {
    /// The slot the next entry of a kind is made in, if one is empty.
    fn reuse(&mut self, kind: Kind) -> Option<u32> {
        let index = self.collected.free[kind as usize].pop()?;
        self.collected.vacant[kind as usize].clear(index);
        Some(index)
    }

    pub(crate) fn add_func(&mut self, entry: FuncEntry) -> u32 {
        let reused = self.reuse(Kind::Func);
        let at = put(&mut self.funcs, reused, entry);
        self.young_funcs.push(at);
        at
    }

    pub(crate) fn add_instance(&mut self, instance: Instance) -> u32 {
        let reused = self.reuse(Kind::Instance);
        put(&mut self.instances, reused, instance)
    }

    pub(crate) fn add_memory(&mut self, memory: Memory) -> u32 {
        let reused = self.reuse(Kind::Memory);
        put(&mut self.memories, reused, memory)
    }

    pub(crate) fn add_table(&mut self, table: Table) -> u32 {
        let reused = self.reuse(Kind::Table);
        let index = put(&mut self.tables, reused, table);
        self.table_written(index);
        index
    }

    /// A global keeps its box, whose address compiled code holds.
    ///
    /// And its written byte set, since what it holds may be young.
    pub(crate) fn add_global(&mut self, mut global: Global) -> u32 {
        let reused = self.reuse(Kind::Global);
        let index = reused.unwrap_or(self.globals.len() as u32);
        global.written = self.written_globals.byte(index);
        global.set_reference(global.reference);
        match reused {
            Some(index) => *self.globals[index as usize] = global,
            None => self.globals.push(Box::new(global)),
        }
        index
    }

    pub(crate) fn add_tag(&mut self, tag: Tag) -> u32 {
        let reused = self.reuse(Kind::Tag);
        put(&mut self.tags, reused, tag)
    }

    pub(crate) fn add_exception(&mut self, exception: ExceptionData) -> u32 {
        let reused = self.reuse(Kind::Exception);
        put(&mut self.exceptions, reused, exception)
    }

    pub(crate) fn add_module(&mut self, module: Rc<Compiled>) -> u32 {
        let reused = self.reuse(Kind::Module);
        put(&mut self.modules, reused, module)
    }

    /// How many slots of a kind there are, alive or empty.
    fn slots(&self, kind: Kind) -> usize {
        match kind {
            Kind::Func => self.funcs.len(),
            Kind::Instance => self.instances.len(),
            Kind::Memory => self.memories.len(),
            Kind::Table => self.tables.len(),
            Kind::Global => self.globals.len(),
            Kind::Tag => self.tags.len(),
            Kind::Exception => self.exceptions.len(),
            Kind::Module => self.modules.len(),
        }
    }

    /// Empties an entry that died, keeping its slot for the next one of its kind.
    fn empty(&mut self, kind: Kind, index: u32) {
        let at = index as usize;
        match kind {
            Kind::Func => {
                let entry = &mut self.funcs[at];
                entry.kind = FuncKind::Host {
                    callable: Value::UNDEFINED,
                };
                entry.signature = super::types::FuncType::default();
                entry.object = ObjectId::NONE;
                entry.builtin = 0;
                // Its machine code, which is what keeps the code memory mapped.
                if let Some(entry) = self.tier.get_mut(at) {
                    *entry = super::tier::Entry::default();
                }
                // Who imported it and the crossing into it, which the next function in the slot
                // would take for its own, the callee's own entry made a crossing into itself. An
                // import keeps a function alive, so each importer died with it.
                self.importers.remove(&index);
                if let Some((stub, _, _, len)) = self.crossings.remove(&index)
                    && let Some(backend) = self.backend.as_ref()
                {
                    // SAFETY: the crossing `cross` made for this function alone, only its dead
                    // importers were pointed at it, and nothing runs while the store is collected.
                    unsafe { backend.give_back_crossing(stub, len) };
                }
            }
            Kind::Instance => {
                // Its records among the importers of what it imported, which grew by one at every
                // instance made.
                for func in std::mem::take(&mut self.instances[at].funcs) {
                    if let Some(list) = self.importers.get_mut(&func) {
                        list.retain(|&(importer, _)| importer != index);
                        if list.is_empty() {
                            self.importers.remove(&func);
                        }
                    }
                }
                let nothing = self.collected.nothing();
                let instance = &mut self.instances[at];
                instance.module = nothing;
                instance.funcs = Vec::new();
                instance.tags = Vec::new();
                instance.tables = Vec::new();
                instance.memories = Vec::new();
                instance.globals = Vec::new();
                instance.elems = Vec::new();
                instance.datas = Vec::new();
                instance.exports = ObjectId::NONE;
                *instance.span = super::runtime::Span::NONE;
                instance.entries = Box::new([]);
                instance.global_cells = Box::new([]);
                instance.table_views = Box::new([]);
                instance.call_cache = Box::new([]);
                instance.context.call_cache = std::ptr::null_mut();
                instance.context.entries = std::ptr::null();
                instance.context.globals = std::ptr::null();
                instance.context.tables = std::ptr::null();
            }
            Kind::Memory => {
                let memory = &mut self.memories[at];
                memory.buffer = ObjectId::NONE;
                memory.internal = u32::MAX;
                memory.object = ObjectId::NONE;
                // Its address space goes now. Reusing the slot would make the next memory first,
                // which a system out of address space refuses while the dead still hold theirs.
                memory.shared = None;
                memory.guard = None;
            }
            Kind::Table => {
                self.table_slots = None;
                self.tables[at].entries = Vec::new();
                self.tables[at].sync();
                self.tables[at].object = ObjectId::NONE;
            }
            Kind::Global => {
                let global = &mut self.globals[at];
                global.value = 0;
                global.reference = Value::UNDEFINED;
                global.object = ObjectId::NONE;
            }
            Kind::Tag => {
                let tag = &mut self.tags[at];
                tag.signature = super::types::FuncType::default();
                tag.object = ObjectId::NONE;
            }
            Kind::Exception => {
                let exception = &mut self.exceptions[at];
                exception.nums = Vec::new();
                exception.refs = Vec::new();
                exception.stack = Value::UNDEFINED;
            }
            Kind::Module => self.modules[at] = self.collected.nothing(),
        }
        self.collected.vacant[kind as usize].set(index);
        self.collected.free[kind as usize].push(index);
        self.collected.freed[kind as usize] += 1;
    }
}

impl crate::Engine {
    /// Says whether the collection about to start collects the store.
    ///
    /// A major one, with no wasm code running and no module being instantiated.
    pub(crate) fn begin_wasm_collection(&mut self, major: bool) {
        let Some(store) = self.wasm.as_deref_mut() else {
            return;
        };
        let on = major && store.running == 0 && store.instantiating == 0;
        store.collected.on = on;
        if major {
            store.collected.owed = !on;
            store.collected.deferred = 0;
        }
        if on {
            for bits in &mut store.collected.marked {
                bits.0.fill(0);
            }
            store.collected.parked.0.fill(0);
        }
    }

    /// A cycle's finish marks the store by reach where no wasm runs, so what gone programs left goes.
    ///
    /// The cycle held it whole, as wasm writes pass no barrier, and nothing runs beside a finish.
    pub(crate) fn finish_wasm_collection(&mut self) {
        let Some(store) = self.wasm.as_deref_mut() else {
            return;
        };
        if store.running == 0 && store.instantiating == 0 {
            store.collected.on = true;
            for bits in &mut store.collected.marked {
                bits.0.fill(0);
            }
            store.collected.parked.0.fill(0);
        }
    }

    /// Whether a major collection due now waits for the way out of wasm.
    ///
    /// One taken while wasm runs frees nothing of the store, so a program always in wasm takes it
    /// inside after a few waits.
    pub(crate) fn defers_major(&mut self) -> bool {
        let Some(store) = self.wasm.as_deref_mut() else {
            return false;
        };
        if (store.running == 0 && store.instantiating == 0)
            || store.collected.deferred >= DEFERRED_MOST
        {
            return false;
        }
        store.collected.deferred += 1;
        store.collected.owed = true;
        true
    }

    /// The major collection that waited for wasm ([`Engine::defers_major`]), taken now.
    ///
    /// Where none runs any more, the outermost call back, `held` its answer, or a checkpoint.
    ///
    /// [`Engine::defers_major`]: crate::Engine::defers_major
    pub(crate) fn repay_wasm_collection(&mut self, held: &[Value]) {
        if !self.wasm.as_deref().is_some_and(|store| {
            store.collected.owed && store.running == 0 && store.instantiating == 0
        }) {
            return;
        }
        let depth = self.roots.len();
        self.roots.extend_from_slice(held);
        self.collect_major_because("owed while wasm ran");
        self.roots.truncate(depth);
    }

    /// The store's marks, taken out where this collection collects the store.
    ///
    /// For a heap verifier marking again, put back by [`Engine::restore_wasm_marks`].
    ///
    /// [`Engine::restore_wasm_marks`]: crate::Engine::restore_wasm_marks
    pub(crate) fn take_wasm_marks(&mut self) -> Option<Vec<Vec<u64>>> {
        let store = self.wasm.as_deref_mut()?;
        store.collected.on.then(|| {
            let collected = &mut store.collected;
            collected
                .marked
                .iter_mut()
                .chain(std::iter::once(&mut collected.parked))
                .map(|bits| std::mem::take(&mut bits.0))
                .collect()
        })
    }

    /// Puts back what [`Engine::take_wasm_marks`] took.
    ///
    /// [`Engine::take_wasm_marks`]: crate::Engine::take_wasm_marks
    pub(crate) fn restore_wasm_marks(&mut self, marks: Option<Vec<Vec<u64>>>) {
        let (Some(store), Some(marks)) = (self.wasm.as_deref_mut(), marks) else {
            return;
        };
        let collected = &mut store.collected;
        for (bits, kept) in collected
            .marked
            .iter_mut()
            .chain(std::iter::once(&mut collected.parked))
            .zip(marks)
        {
            bits.0 = kept;
        }
    }

    /// Whether the collection under way treats the store as a root as a whole.
    pub(crate) fn wasm_store_is_root(&self) -> bool {
        self.wasm.as_ref().is_some_and(|store| !store.collected.on)
    }

    /// Marks the entries reached since the last round and traces what they hold.
    ///
    /// One round of a major collection's fixpoint. Answers whether anything was newly marked.
    pub(crate) fn trace_reached_wasm(&mut self, tracer: &mut Tracer) -> bool {
        let Some(store) = self.wasm.as_deref_mut() else {
            return false;
        };
        // While the store is held whole, what was reached waits for a finish that marks by reach.
        if !store.collected.on {
            return false;
        }
        let reached = tracer.take_wasm();
        let mut work: Vec<(Kind, u32)> = reached.into_iter().map(Kind::of).collect();
        // The JS tag is the engine's for life, but the object a realm made for it goes with that
        // realm (`free_dead_wasm`).
        if let Some(tag) = store.js_tag {
            store.collected.marked[Kind::Tag as usize].set(tag);
        }
        // A function whose object is marked, of those that were given one.
        let collected = &store.collected;
        let marked = &collected.marked[Kind::Func as usize];
        for &at in &store.with_objects {
            let Some(entry) = store.funcs.get(at as usize) else {
                continue;
            };
            if entry.object.is_some() && !marked.get(at) && self.objects.is_marked(entry.object) {
                work.push((Kind::Func, at));
            }
        }
        // A memory whose buffer is marked.
        let marked = &collected.marked[Kind::Memory as usize];
        for at in collected.occupied(Kind::Memory, store.memories.len()) {
            let buffer = store.memories[at as usize].buffer;
            if buffer.is_some() && !marked.get(at) && self.objects.is_marked(buffer) {
                work.push((Kind::Memory, at));
            }
        }
        tracer.from(19);
        let mut any = false;
        // A run waiting on a promise lives while a reaction that resumes it does, and then holds
        // its promise, its references and the instances it runs in.
        for (at, parked) in store.suspended.iter().enumerate() {
            let Some(parked) = parked else {
                continue;
            };
            if !parked.awaited(&self.objects) || !store.collected.parked.set(at as u32) {
                continue;
            }
            any = true;
            tracer.object(parked.promise);
            for &value in &parked.refs {
                tracer.wasm_value(value);
            }
            work.extend(
                parked
                    .frames
                    .iter()
                    .map(|frame| (Kind::Instance, frame.instance)),
            );
        }
        while let Some((kind, index)) = work.pop() {
            if (index as usize) >= store.slots(kind)
                || !store.collected.marked[kind as usize].set(index)
            {
                continue;
            }
            any = true;
            let at = index as usize;
            match kind {
                Kind::Func => {
                    let entry = &store.funcs[at];
                    tracer.object(entry.object);
                    match &entry.kind {
                        FuncKind::Wasm { instance, .. } => work.push((Kind::Instance, *instance)),
                        FuncKind::Host { callable } => tracer.value(*callable),
                    }
                }
                Kind::Instance => {
                    let instance = &store.instances[at];
                    tracer.object(instance.exports);
                    for held in instance.elems.iter().flatten() {
                        for &value in held {
                            tracer.wasm_value(value);
                        }
                    }
                    work.extend(instance.funcs.iter().map(|&func| (Kind::Func, func)));
                    work.extend(instance.tables.iter().map(|&table| (Kind::Table, table)));
                    work.extend(
                        instance
                            .memories
                            .iter()
                            .map(|&memory| (Kind::Memory, memory)),
                    );
                    work.extend(
                        instance
                            .globals
                            .iter()
                            .map(|&global| (Kind::Global, global)),
                    );
                    work.extend(instance.tags.iter().map(|&tag| (Kind::Tag, tag)));
                }
                Kind::Memory => {
                    tracer.object(store.memories[at].buffer);
                    tracer.object(store.memories[at].object);
                }
                Kind::Table => {
                    tracer.object(store.tables[at].object);
                    for slot in &store.tables[at].entries {
                        tracer.wasm_value(slot.value);
                        if slot.func != u32::MAX {
                            work.push((Kind::Func, slot.func));
                        }
                    }
                }
                Kind::Global => {
                    let global = &store.globals[at];
                    tracer.object(global.object);
                    if global.kind.content.is_ref() {
                        tracer.wasm_value(global.reference);
                    }
                }
                Kind::Tag => tracer.object(store.tags[at].object),
                Kind::Exception => {
                    let exception = &store.exceptions[at];
                    tracer.value(exception.stack);
                    for &value in &exception.refs {
                        tracer.wasm_value(value);
                    }
                    work.push((Kind::Tag, exception.tag));
                }
                Kind::Module => {}
            }
        }
        any
    }

    /// Empties the `call_ref` caches whose callee marking missed (`compile::CallCache`).
    ///
    /// Its handle may be another object's after the sweep. The rest stand, as the heap does not
    /// move.
    pub(crate) fn forget_dead_callees(&mut self) {
        let objects = &self.objects;
        let Some(store) = self.wasm.as_deref_mut() else {
            return;
        };
        for instance in &mut store.instances {
            for cached in &mut instance.call_cache {
                let callee = Value::from_bits(cached.callee);
                if cached.callee != 0
                    && !(callee.is_object()
                        && objects.is_marked(ObjectId::from_raw(callee.as_handle())))
                {
                    *cached = super::compile::CallCache::default();
                }
            }
        }
    }

    /// Empties every entry marking missed, once a store-collecting collection has marked.
    pub(crate) fn free_dead_wasm(&mut self) {
        let objects = &self.objects;
        let Some(store) = self.wasm.as_deref_mut() else {
            return;
        };
        if !std::mem::take(&mut store.collected.on) {
            return;
        }
        // A parked run whose reactions are gone, which nothing can resume.
        for at in 0..store.suspended.len() {
            if store.suspended[at].is_some() && !store.collected.parked.get(at as u32) {
                if let Some(run) = store.suspended[at].take() {
                    store.parked_bytes -= run.held;
                }
                store.suspended_free.push(at as u32);
            }
        }
        if let Some(tag) = store.js_tag
            && store.tags[tag as usize].object.is_some()
            && !objects.is_marked(store.tags[tag as usize].object)
        {
            store.tags[tag as usize].object = ObjectId::NONE;
        }
        for kind in Kind::ALL {
            let collected = &store.collected;
            let dead: Vec<u32> = collected
                .occupied(kind, store.slots(kind))
                .filter(|&index| !collected.marked[kind as usize].get(index))
                .collect();
            for index in dead {
                store.empty(kind, index);
            }
        }
        let funcs = &store.funcs;
        store.with_objects.retain(|&at| {
            funcs
                .get(at as usize)
                .is_some_and(|entry| entry.object.is_some())
        });
    }
}
