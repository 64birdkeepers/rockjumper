// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A cycle's marking on helper threads while the program runs.
//!
//! A major collection becomes a minor one and a cycle (`engine::cycle`) the helpers mark, finished
//! by the next collection due. Helpers read only old cells (`Cage::is_old`) by atomic loads, and
//! what they cannot walk they leave the finish in a [`Found`]. Plain slot stores race with those
//! loads by design, sound since both targets write an aligned word whole.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64};
use std::sync::{Mutex, PoisonError};

use rockjumper_jit::layout as contract;

use super::{Item, Pool};
use crate::heap::cage::CycleView;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::scope::ScopeId;
use crate::heap::string::StringId;

/// Items a helper walks between two looks at whether the finish wants it to stop.
const LOOK_EVERY: u32 = 256;

/// A worklist's length before a waiting helper gets half, and the most given at once.
const SHARED_FROM: usize = 64;
const SHARED_MOST: usize = 4096;

/// Ids of an arena found, a bit each, for the finish to mark.
///
/// An arena grows while marking runs and only the engine's thread reads it. An id made since the
/// cycle began is kept beside the bits, unless a round made its maker old (`Engine::cycle_round`).
pub(super) struct Seen(Box<[AtomicU64]>, Mutex<Vec<u32>>);

impl Seen {
    fn new(ids: usize) -> Self {
        Self(
            (0..ids.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            Mutex::new(Vec::new()),
        )
    }

    #[inline]
    fn note(&self, id: u32) {
        let Some(word) = self.0.get(id as usize / 64) else {
            self.1
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(id);
            return;
        };
        let bit = 1 << (id % 64);
        if word.load(Relaxed) & bit == 0 {
            word.fetch_or(bit, Relaxed);
        }
    }

    /// Every id found.
    pub(super) fn each(&self, mut found: impl FnMut(u32)) {
        for (at, word) in self.0.iter().enumerate() {
            let mut bits = word.load(Relaxed);
            while bits != 0 {
                found(at as u32 * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        for &id in self.1.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            found(id);
        }
    }
}

/// Why a helper left an old marked cell for the finish ([`Found::deferred`]).
///
/// Counted for `--trace-gc` (`cycle::Counts`).
#[derive(Clone, Copy)]
pub(super) enum Left {
    /// An object whose data points into the engine's tables.
    Tables,
    /// An object holding a run made since the collection before the cycle.
    YoungRun,
    /// An object holding something outside the runs' cage, a sparse map or an engine box.
    NoRun,
    /// A scope with a rare part.
    RareScope,
}

impl Left {
    /// The reasons, as [`Found::left`] counts them and a trace names them.
    pub(super) const NAMES: [&str; 4] = ["tables", "young runs", "no runs", "rare scopes"];
}

/// What the helpers hand the finish, see the module.
#[derive(Default)]
pub(super) struct Found {
    pub(super) deferred: Vec<Item>,
    pub(super) later: Vec<Item>,
    /// Objects the marking marked first, and what they hold outside their cells.
    ///
    /// The tracer's counts (`Tracer::counted`, `Tracer::outside`).
    pub(super) counted: usize,
    pub(super) outside: usize,
    /// How many of `deferred` were left for each reason ([`Left`]), and young cells passed over.
    ///
    /// Each an edge the marking stops at, and when the last helper left the marking.
    pub(super) left: [usize; Left::NAMES.len()],
    pub(super) passed: usize,
    pub(super) ended: Option<crate::os::time::Instant>,
}

impl Found {
    fn join(&mut self, other: Self) {
        self.deferred.extend(other.deferred);
        self.later.extend(other.later);
        self.counted += other.counted;
        self.outside += other.outside;
        for (mine, theirs) in self.left.iter_mut().zip(other.left) {
            *mine += theirs;
        }
        self.passed += other.passed;
        self.ended = self.ended.max(other.ended);
    }

    /// An old cell marked and left for the finish to walk, and why.
    fn defer(&mut self, item: Item, why: Left) {
        self.deferred.push(item);
        self.left[why as usize] += 1;
    }
}

/// The marking the helpers do, shared with the engine, which joins it at the finish.
pub(super) struct Marking {
    objects: CycleView,
    scopes: CycleView,
    strings: CycleView,
    runs: CycleView,
    /// How far each of the four cages reaches now, in handles.
    ///
    /// A view's own limit is the cycle's start, and a round moves these on ([`Marking::release`]).
    limits: [AtomicU32; 4],
    pub(super) shapes: Seen,
    pub(super) functions: Seen,
    pub(super) infos: Seen,
    pool: Pool,
    stop: AtomicBool,
    found: Mutex<Found>,
    /// The engine's interrupt, rung for the finish once the marking is through.
    ///
    /// So the finish comes as soon as it can, not at the planned collection.
    pub(super) interrupt: std::sync::OnceLock<crate::host::interrupt::Interrupt>,
}

impl Marking {
    /// A marking of the cages these views see, from `work`, the roots' cells.
    ///
    /// With room for every arena id, `ids` of layouts, function states and scope descriptions.
    pub(super) fn new(views: [CycleView; 4], ids: [usize; 3], work: &[Item]) -> Self {
        let [objects, scopes, strings, runs] = views;
        let chunks = work.chunks(SHARED_MOST).map(<[Item]>::to_vec).collect();
        Self {
            objects,
            scopes,
            strings,
            runs,
            limits: views.map(|view| AtomicU32::new(view.limit())),
            shapes: Seen::new(ids[0]),
            functions: Seen::new(ids[1]),
            infos: Seen::new(ids[2]),
            pool: Pool::background(chunks),
            stop: AtomicBool::new(false),
            found: Mutex::new(Found::default()),
            interrupt: std::sync::OnceLock::new(),
        }
    }

    /// One helper's part, pool chunks walked until none are left or the finish stops it.
    ///
    /// What it had left then is the finish's.
    pub(super) fn help(&self) {
        if !self.pool.join() {
            return;
        }
        let mut found = Found::default();
        let mut work: Vec<Item> = Vec::new();
        let mut look = LOOK_EVERY;
        'walk: loop {
            while let Some(item) = work.pop() {
                self.item(item, &mut work, &mut found);
                look -= 1;
                if look == 0 {
                    look = LOOK_EVERY;
                    if self.stop.load(Relaxed) {
                        break 'walk;
                    }
                    if self.pool.held() {
                        self.pool.park();
                    }
                }
                if work.len() >= SHARED_FROM && self.pool.wanted() {
                    let given = (work.len() / 2).min(SHARED_MOST);
                    self.pool.give(work.drain(..given).collect());
                }
            }
            match self.pool.take() {
                Some(chunk) => work = chunk,
                None => break,
            }
        }
        found.later.extend(work);
        found.ended = Some(crate::os::time::Instant::now());
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .join(found);
        // The marking is through where no helper stopped it, the finish is owed now, or the next
        // round of it.
        if !self.stop.load(Relaxed)
            && self.pool.over()
            && let Some(interrupt) = self.interrupt.get()
        {
            interrupt.collect();
        }
    }

    /// A slice of marking on the engine's thread, for a cycle no helper marks.
    ///
    /// Chunks walked to `deadline` or for `budget` items, the rest given back to the pool.
    pub(super) fn slice(
        &self,
        deadline: Option<crate::os::time::Instant>,
        mut budget: usize,
    ) -> bool {
        if !self.pool.join() {
            return self.pool.over();
        }
        let mut found = Found::default();
        let mut work: Vec<Item> = Vec::new();
        let mut look = LOOK_EVERY;
        loop {
            while let Some(item) = work.pop() {
                self.item(item, &mut work, &mut found);
                budget = budget.saturating_sub(1);
                look -= 1;
                let late = look == 0 && {
                    look = LOOK_EVERY;
                    deadline.is_some_and(|deadline| crate::os::time::Instant::now() >= deadline)
                };
                if budget == 0 || late {
                    self.pool.leave(work);
                    self.found
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .join(found);
                    return false;
                }
            }
            match self.pool.take() {
                Some(chunk) => work = chunk,
                None => break,
            }
        }
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .join(found);
        self.pool.over()
    }

    /// Whether every helper has run out of work and the marking is done.
    ///
    /// A finish then walks only what was left and written since.
    pub(super) fn done(&self) -> bool {
        self.pool.over()
    }

    /// How many objects the helpers that are through were the first to mark, so far.
    pub(super) fn counted(&self) -> usize {
        self.found
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .counted
    }

    /// A round holds the marking ([`Pool::hold`]), answers once no helper is walking.
    pub(super) fn hold(&self) {
        self.pool.hold();
    }

    /// The round releases the marking with `work` more and the cages as far as `limits`.
    pub(super) fn release(&self, work: &[Item], limits: [u32; 4]) {
        for (held, limit) in self.limits.iter().zip(limits) {
            held.store(limit, Relaxed);
        }
        self.pool
            .release(work.chunks(SHARED_MOST).map(<[Item]>::to_vec).collect());
    }

    /// The cage numbered `which`, objects, scopes, strings, runs, as far as it reaches now.
    #[inline]
    fn view(&self, which: usize) -> CycleView {
        [self.objects, self.scopes, self.strings, self.runs][which]
            .until(self.limits[which].load(Relaxed))
    }

    /// Asks every helper to stop at its next look, the finish is here.
    pub(super) fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.pool.stop();
    }

    /// What the marking found once every helper left it, with the chunks no helper took.
    pub(super) fn take(&self) -> Found {
        let mut found =
            std::mem::take(&mut *self.found.lock().unwrap_or_else(PoisonError::into_inner));
        found.later.extend(self.pool.take_leftover());
        found
    }

    fn item(&self, item: Item, work: &mut Vec<Item>, found: &mut Found) {
        match item {
            Item::Object(id) => self.object(id.raw(), work, found),
            Item::Scope(id) => self.scope(id.raw(), work, found),
            Item::String(id) => self.string(id.raw(), work, found),
            other => found.later.push(other),
        }
    }

    /// Whether a cell is the marking's to walk, an old one.
    ///
    /// A young one, made since the cycle's collection, is passed over for the finish.
    #[inline]
    fn old(view: CycleView, handle: u32) -> bool {
        view.holds(handle) && view.is_old(handle)
    }

    fn object(&self, handle: u32, work: &mut Vec<Item>, found: &mut Found) {
        let item = Item::Object(ObjectId::from_raw(handle));
        let view = self.view(0);
        if !Self::old(view, handle) {
            found.passed += 1;
            return;
        }
        let at = view.address(handle);
        // The form's compact bit and the capacity are a record's for its life. The form byte's
        // other bit is written as this reads, so the byte is read as `load_u8` reads.
        let slots = load_u8(at, contract::OBJECT_CAPACITY);
        let capacity =
            if load_u8(at, contract::OBJECT_FORM) & 1 << contract::OBJECT_COMPACT_BIT != 0 {
                contract::Capacity::compact(slots)
            } else {
                contract::Capacity::full(slots)
            };
        if view.mark(handle, capacity.granules()) {
            return;
        }
        found.counted += 1;
        // The data, by its tag, a function's state and scope stay what they were made with, and a
        // wrapper's primitive. Everything else points into the engine's tables.
        match load_u32(at, contract::OBJECT_DATA) {
            ObjectData::ORDINARY_TAG
            | ObjectData::ARRAY_TAG
            | ObjectData::DATE_TAG
            | ObjectData::ERROR_TAG
            | ObjectData::NAMESPACE_TAG => {}
            ObjectData::FUNCTION_TAG => {
                self.functions
                    .note(load_u32(at, contract::OBJECT_FUNCTION_STATE));
                let scope = load_u32(at, contract::OBJECT_FUNCTION_SCOPE);
                if scope != u32::MAX {
                    work.push(Item::Scope(ScopeId::from_raw(scope)));
                }
            }
            ObjectData::PRIMITIVE_TAG => {
                self.value(load_u64(at, contract::OBJECT_DATA_PAYLOAD), work, found);
            }
            _ => {
                found.defer(item, Left::Tables);
                return;
            }
        }
        // Its runs, where they are old. A young one is the finish's, with the object.
        let (spilled, elements) = match (
            self.run(load_u64(at, capacity.spilled_at())),
            self.run(load_u64(at, contract::OBJECT_ELEMENTS)),
        ) {
            (Ok(spilled), Ok(elements)) => (spilled, elements),
            (Err(why), _) | (_, Err(why)) => {
                found.defer(item, why);
                return;
            }
        };
        self.shapes.note(load_u32(at, contract::OBJECT_SHAPE));
        for run in [spilled, elements].into_iter().flatten() {
            found.outside += run.bytes;
            for value in 0..run.values {
                self.value(load_u64(run.first, value * 8), work, found);
            }
        }
        for slot in 0..usize::from(capacity.slots()) {
            self.value(load_u64(at, capacity.inline_at() + slot * 8), work, found);
        }
    }

    /// A run an object holds, marked, `Ok(None)` for a static empty run.
    ///
    /// And why not, for a sparse map or engine box ([`Left::NoRun`]) or a young run.
    fn run(&self, pointer: u64) -> Result<Option<Run>, Left> {
        if pointer as usize == crate::heap::object::Elements::NONE.address()
            || pointer as usize == crate::heap::values::Values::EMPTY.address()
        {
            return Ok(None);
        }
        let header = (pointer as usize).wrapping_sub(8);
        let runs = self.view(3);
        let Some(handle) = runs.handle_at(header) else {
            // In a block handed out since the cycle began it is a young run all the same.
            return Err(if runs.caged(header) {
                Left::YoungRun
            } else {
                Left::NoRun
            });
        };
        if !runs.is_old(handle) {
            return Err(Left::YoungRun);
        }
        let first = pointer as usize as *const u8;
        let word = load_u64(header as *const u8, 0);
        runs.mark(handle, crate::heap::runs::granules(word));
        let (length, capacity) = (word as u32, (word >> 32) as u32);
        if capacity & contract::ELEMENTS_NOT_DENSE != 0 {
            return Ok(None);
        }
        // A spilled run's capacity half is zero, its length its room. A dense one's carries what
        // kind of run it is above its room (`Elements::capacity`).
        let room = (capacity & (contract::ELEMENTS_SHARED - 1)).max(length) as usize;
        let holds_values = capacity & (contract::ELEMENTS_DOUBLE | contract::ELEMENTS_RAW) == 0;
        Ok(Some(Run {
            first,
            values: if holds_values { length as usize } else { 0 },
            bytes: (room + 1) * 8,
        }))
    }

    fn scope(&self, handle: u32, work: &mut Vec<Item>, found: &mut Found) {
        let item = Item::Scope(ScopeId::from_raw(handle));
        let view = self.view(1);
        if !Self::old(view, handle) {
            found.passed += 1;
            return;
        }
        let at = view.address(handle);
        let count = load_u32(at, contract::SCOPE_COUNT) & !contract::SCOPE_VARIABLE_ENVIRONMENT;
        if view.mark(handle, contract::SCOPE_HEAD_GRANULES + count) {
            return;
        }
        // What a direct `eval` added and a module's forwarding addresses are a box of the engine's.
        if load_u64(at, contract::SCOPE_RARE) != 0 {
            found.defer(item, Left::RareScope);
            return;
        }
        self.infos.note(load_u32(at, contract::SCOPE_INFO_ID));
        let (parent, object) = (
            load_u32(at, contract::SCOPE_PARENT),
            load_u32(at, contract::SCOPE_OBJECT),
        );
        if parent != u32::MAX {
            work.push(Item::Scope(ScopeId::from_raw(parent)));
        }
        if object != u32::MAX {
            work.push(Item::Object(ObjectId::from_raw(object)));
        }
        for value in 0..count as usize {
            self.value(
                load_u64(at, contract::SCOPE_VALUES + value * 8),
                work,
                found,
            );
        }
    }

    /// A string marked, and the strings it points at pushed.
    ///
    /// As [`string::linked_at`] reads them beside a program laying a rope out.
    ///
    /// [`string::linked_at`]: crate::heap::string::linked_at
    fn string(&self, handle: u32, work: &mut Vec<Item>, found: &mut Found) {
        let view = self.view(2);
        if !Self::old(view, handle) {
            found.passed += 1;
            return;
        }
        // SAFETY: an old string's cell, mapped while the cycle runs.
        let (granules, linked) = unsafe { crate::heap::string::linked_at(view.address(handle)) };
        if view.mark(handle, granules) {
            return;
        }
        work.extend(
            linked
                .into_iter()
                .filter(|&held| held != 0)
                .map(|held| Item::String(StringId::from_raw(held))),
        );
    }

    /// A value a cell holds, an object pushed or a string marked.
    ///
    /// A symbol or a number is left for the finish. Anything else holds nothing.
    #[inline]
    fn value(&self, bits: u64, work: &mut Vec<Item>, found: &mut Found) {
        let handle = bits as u32;
        match bits & contract::TAG_MASK {
            contract::TAG_OBJECT => work.push(Item::Object(ObjectId::from_raw(handle))),
            contract::TAG_STRING => self.string(handle, work, found),
            contract::TAG_SYMBOL => {
                found
                    .later
                    .push(Item::Symbol(crate::heap::object::SymbolId::from_raw(
                        handle,
                    )));
            }
            contract::TAG_BIGINT => {
                found
                    .later
                    .push(Item::BigInt(crate::heap::bigint::BigIntId::from_raw(
                        handle,
                    )));
            }
            _ => {}
        }
    }
}

/// An old run's values as the marking reads them, start, value count and byte size.
#[derive(Clone, Copy)]
struct Run {
    first: *const u8,
    values: usize,
    bytes: usize,
}

/// A word of a cell, read as another thread may be writing it.
#[inline]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "every cell and run starts on a granule, and its words are eight-aligned"
)]
fn load_u64(at: *const u8, offset: usize) -> u64 {
    // SAFETY: an old cell's word, or an old run's (see the module), mapped while the cycle runs and
    // eight-aligned, every cell and run starting on a granule.
    unsafe { AtomicU64::from_ptr(at.wrapping_add(offset).cast::<u64>().cast_mut()) }.load(Relaxed)
}

#[inline]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "a record's `u32` fields are four-aligned in a granule-aligned cell"
)]
fn load_u32(at: *const u8, offset: usize) -> u32 {
    // SAFETY: as in `load_u64`, a field of a record laid out by `rockjumper_jit::layout`.
    unsafe { AtomicU32::from_ptr(at.wrapping_add(offset).cast::<u32>().cast_mut()) }.load(Relaxed)
}

#[inline]
fn load_u8(at: *const u8, offset: usize) -> u8 {
    // SAFETY: as in `load_u32`.
    unsafe { AtomicU8::from_ptr(at.wrapping_add(offset).cast_mut()) }.load(Relaxed)
}

/// How many helpers a cycle's marking is lent, half a pause's, at least one.
///
/// The program runs beside them, and so may another engine's pause.
pub(super) fn threads() -> usize {
    crate::heap::helper_threads::threads().div_ceil(2)
}
