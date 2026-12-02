// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What compiled code reads and writes, and how Rust and generated code call each other.

/// What a body returns when something threw, the engine holding the error.
///
/// No value has every bit set.
pub const THREW: u64 = u64::MAX;

/// What a body entered at a loop returns when it handed its activation back to the interpreter.
pub const HANDED_BACK: u64 = u64::MAX - 1;

/// What a `for…of` or `for…in` step returns when finished.
pub const DONE: u64 = u64::MAX - 1;

/// [`World::resume_mode`] of a resume by `return(v)`, where zero is `next(v)`.
pub const RESUME_RETURN: u32 = 1;
/// [`World::resume_mode`] of a resume by `throw(e)`.
pub const RESUME_THROW: u32 = 2;

/// One callable's way in.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Entry {
    /// What a call jumps to, the compiled body, or the thunk that runs the interpreter.
    pub address: usize,
    /// How many parameters the body declares, for a caller that knows its callee and pads.
    pub formals: u32,
    /// [`Entry::COMPILED`] and friends.
    pub flags: u32,
}

impl Entry {
    /// The address is compiled code rather than the interpreter's thunk.
    pub const COMPILED: u32 = 1;
}

/// The world with the engine's doorbell in front, in one allocation.
///
/// The doorbell sits in front, since threads that ring it never touch the world.
#[derive(Debug)]
#[repr(C)]
pub struct WorldCell {
    /// Nonzero to ask every compiled loop to call the engine at its next poll.
    pub doorbell: core::sync::atomic::AtomicU32,
    pub(super) world: core::cell::UnsafeCell<World>,
    /// The constants compiled code loads, one load past the world.
    pub constants: Constants,
}

/// How many constants [`Constants`] holds, as far as one scaled load reaches.
// The world and a word of alignment before the table. The reach itself is asserted below.
pub(crate) const CONSTANT_SLOTS: usize = 4095 - (size_of::<World>() + 8).div_ceil(8);

/// The 64-bit constants an engine's compiled JavaScript loads, in one place (`load64`).
#[derive(Debug)]
#[repr(C)]
pub struct Constants {
    pub(super) slots: [core::sync::atomic::AtomicU64; CONSTANT_SLOTS],
    /// Which slot holds which value, and how many are given.
    pub(super) given: std::sync::Mutex<(rustc_hash::FxHashMap<u64, u16>, u16)>,
}

impl Default for Constants {
    #[expect(
        clippy::large_stack_arrays,
        reason = "once an engine, moved into its world's allocation as it is made"
    )]
    fn default() -> Self {
        Self {
            slots: [const { core::sync::atomic::AtomicU64::new(0) }; CONSTANT_SLOTS],
            given: std::sync::Mutex::default(),
        }
    }
}

impl Constants {
    /// The slot holding `value`, assigned now if new, `None` when all are taken.
    pub(crate) fn slot(&self, value: u64) -> Option<u16> {
        let mut given = self
            .given
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (by_value, count) = &mut *given;
        if let Some(&slot) = by_value.get(&value) {
            return Some(slot);
        }
        if usize::from(*count) >= CONSTANT_SLOTS {
            return None;
        }
        let slot = *count;
        self.slots[usize::from(slot)].store(value, core::sync::atomic::Ordering::Release);
        by_value.insert(value, slot);
        *count += 1;
        Some(slot)
    }

    /// What slot `slot` holds.
    #[cfg(test)]
    fn value(&self, slot: u16) -> u64 {
        self.slots[usize::from(slot)].load(core::sync::atomic::Ordering::Acquire)
    }
}

// SAFETY: the world is reached only through `WorldCell::world`, by the one holder its caller
// promises to be. Every other holder reads and writes the doorbell, which is atomic.
unsafe impl Send for WorldCell {}
// SAFETY: as above.
unsafe impl Sync for WorldCell {}

impl WorldCell {
    /// A world behind a doorbell that is not rung, its constants empty.
    #[must_use]
    pub fn new(world: World) -> Self {
        Self {
            doorbell: core::sync::atomic::AtomicU32::new(0),
            world: core::cell::UnsafeCell::new(world),
            constants: Constants::default(),
        }
    }

    /// The world, for the engine that owns it.
    #[must_use]
    pub fn world(&self) -> *mut World {
        self.world.get()
    }
}

/// The engine as compiled code sees it, reached through the `WORLD` register.
///
/// Everything else is behind a runtime call, whose first argument is [`World::engine`].
#[derive(Debug)]
#[repr(C)]
pub struct World {
    /// The engine, for runtime calls.
    pub engine: *mut core::ffi::c_void,
    /// The object slab's base, which is also in the `OBJECTS` register.
    pub objects: usize,
    /// The scope slab's base.
    pub scopes: usize,
    /// The runs' cage's base, what an array literal bumps its run from.
    pub runs: usize,
    /// The strings' cage's base, which string handles count from.
    pub strings: usize,
    /// Where a rope's or view's cell is bumped from ([`layout::ROPE_WINDOW`]).
    ///
    /// [`layout::ROPE_WINDOW`]: crate::layout::ROPE_WINDOW
    pub ropes: usize,
    /// Every body's [`Entry`], by its code number.
    pub entries: *const Entry,
    /// Below this the stack pointer may not go, every prologue comparing against it.
    pub stack_limit: usize,
    /// Every string's length, by id, at `string_lengths + id * 8`.
    pub string_lengths: *const u32,
    /// The one-unit string of every Latin-1 unit, as values.
    pub single_strings: *const u64,
    /// How many times a prototype's layout has changed, guarding inherited answers.
    pub protos: u32,
    /// Set where a fast host call refused ([`Op::CallFast`]).
    ///
    /// [`Op::CallFast`]: crate::opt::graph::Op::CallFast
    pub fast_refused: u32,
    /// For a loop-header entry, the interpreter frame's locals.
    pub osr: *const u64,
    /// For a loop-header entry inside opened scopes, the frame's innermost, tagged.
    pub osr_scope: u64,
    /// For a resume, its generator object.
    pub osr_generator: u64,
    /// For a loop entry or resume, the frame's `arguments` object, or the hole.
    pub osr_arguments: u64,
    /// What a fresh object's runs are, the empty spilled run and elements.
    pub empty_values: u64,
    /// The empty elements, a pointer past a static header of the engine's.
    pub empty_elements: u64,
    /// One while no realm's `Array.prototype` or `Object.prototype` has an element.
    pub no_elements: u32,
    /// One while a debugger is attached ([`Op::CheckNotDebugging`]).
    ///
    /// [`Op::CheckNotDebugging`]: crate::opt::graph::Op::CheckNotDebugging
    pub debugging: u32,
    /// How many times a direct `eval` gave a scope a name (`Engine::name_epoch`).
    pub name_epoch: u32,
    /// The receiver of a compiled `f()`'s last scope-chain lookup (`RuntimeCall::GetName`).
    pub name_receiver: u64,
    /// Every string's units word, by id, [`TWO_BYTE`] where sixteen bits, zero for a rope.
    pub string_units: *const u64,
    /// Every side-table slot's typed array window (`layout::WINDOW_*`).
    pub windows: *const [u64; 2],
    /// Every string's content-hash word, by id, [`INTERNED`] where canonical.
    pub string_hashes: *const u32,
    /// Every suspendable body's resume dispatcher, by code id, zero where none.
    pub resumes: *const usize,
    /// What the running `for…in` walk may assume, its names, subject and layout.
    pub for_in: [u32; 3],
    /// The canonical joins the engine has looked up, direct-mapped ([`JOINED_SLOTS`]).
    pub joined: *const [u32; 4],
    /// Every host class's ancestors by depth, for fast host calls.
    pub host_displays: *const u32,
    /// The reaction handler the jobs thunk calls next ([`Jobs`]).
    ///
    /// [`Jobs`]: crate::backend::Jobs
    pub job_callee: u64,
    /// What the reaction handler is to be called with.
    pub job_argument: u64,
    /// The running realm's index, compared by each body's way in.
    pub realm: u32,
    /// Compiled heat by code id. Zero disables promotion and -1 means refused.
    pub tier_heat: *mut i32,
    /// Every pattern's [`Fast`] pair, by the index a regular expression holds.
    ///
    /// [`Fast`]: crate::regexp::Fast
    pub regexp_cells: *const *const [crate::regexp::Fast; 2],
    /// The search compiled code fills and hands a pattern's code.
    pub regexp_search: *mut crate::regexp::Search,
    /// The receiver, subject, `lastIndex` place and replacement of compiled code's last search.
    pub regexp_values: [u64; 4],
    /// What the resume under way delivers ([`RESUME_RETURN`], [`RESUME_THROW`]).
    pub resume_mode: u32,
    /// The microtask queue's ring of [`JobRecord`]s, its mask, and first and end counts.
    pub jobs: *mut JobRecord,
    /// The mask of the queue's capacity, a power of two less one.
    pub jobs_mask: u32,
    /// The count of the first job, wrapping.
    pub jobs_head: u32,
    /// The count of the job past the last, wrapping.
    pub jobs_tail: u32,
    /// Whether something is owed between jobs, which the engine's walk pays first.
    pub jobs_owed: u32,
    /// The host's context value, which each job carries and restores here as it runs.
    ///
    /// A new reaction, job or noted rejection keeps the current one ([`JOB_CONTEXT`],
    /// [`PROMISE_RECORD`]).
    pub context: u64,
    /// The realm's promise layout, for the jobs thunk's untouched-`Promise` check.
    pub promise_shape: u32,
    /// The watches' `settled` count at which `Promise` was last untouched, or `u32::MAX`.
    pub promise_plain_at: u32,
    /// The layout of the realm's async generator objects, while `promise_plain_at` holds.
    pub async_shape: u32,
    /// The realm's own `Promise.prototype.then` while `promise_plain_at` holds.
    pub promise_then: u64,
    /// Where the watches' `settled` count is.
    pub watch_settled: *const u32,
    /// Where the thread's ASCII collation weights are named, or null.
    pub ascii_collation: *const *const u64,
    /// Where the engine's running-job record is.
    pub task: *mut u8,
    /// What a `yield` the jobs thunk answers reads ([`YIELD_HEAD`]).
    pub yield_realm: u32,
    /// The realm's `{value, done}` layout.
    pub iter_result_shape: u32,
    /// The realm's `Object.prototype`.
    pub object_prototype: u32,
    /// The layout of `Object.prototype` at which it had no `then`.
    pub thenless_shape: u32,
    /// The time value last taken apart in the host's zone.
    pub date_time: u64,
    /// The fields of [`World::date_time`] in the host's zone, year first.
    pub date_fields: [i32; 8],
    /// The engine's recently printed numbers ([`NumberString`]) and small integers' strings.
    pub number_strings: *const NumberString,
    /// The strings of the smallest integers, a string's id each.
    pub printed: *const u32,
    /// The big integers' cage, whose cells never move.
    pub bigints: usize,
    /// Every layout's base, by id.
    pub shape_bases: *const u32,
    /// Where the running realm keeps its last match ([`LastMatch`]).
    ///
    /// [`LastMatch`]: crate::regexp::LastMatch
    pub regexp_last: *mut crate::regexp::LastMatch,
    /// The empty string, a value.
    pub empty_string: u64,
}

/// One entry of [`World::number_strings`], a number's bits and its string's id (`u32::MAX` none).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NumberString {
    /// The number's bits.
    pub bits: u64,
    /// Its string's id, or `u32::MAX` for none.
    pub id: u32,
}

/// How many entries [`World::number_strings`] has, a power of two.
pub const NUMBER_STRINGS: usize = 4096;

/// How many of the smallest non-negative integers [`World::printed`] holds the strings of.
pub const PRINTED_INTEGERS: usize = 1024;

/// What [`number_slot`] multiplies by.
pub(crate) const NUMBER_SLOT_MIX: u64 = 0x9e37_79b9_7f4a_7c15;

/// Where a number's bits are kept in [`World::number_strings`].
#[inline]
#[must_use]
pub const fn number_slot(bits: u64) -> usize {
    ((bits ^ (bits >> 32)).wrapping_mul(NUMBER_SLOT_MIX) >> (64 - NUMBER_STRINGS.trailing_zeros()))
        as usize
}

/// [`World::date_time`] holding nothing, bits no time value has.
pub const DATE_NONE: u64 = u64::MAX;

/// One job of the microtask queue, as compiled code reads it.
///
/// Its kind in the low byte of `head` ([`JOB_REACTION`], [`JOB_ADOPT`], [`JOB_CALL`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobRecord {
    /// The kind, the reaction's own kind and its rejecting, and the promise it settles.
    pub head: u64,
    /// The values the job carries.
    pub words: [u64; 7],
}

/// A promise's reaction, the handler, the value, the two resolvers ([`JobRecord::words`] 0 to 3).
pub const JOB_REACTION: u64 = 1;
/// A thenable adopted, its `then` and itself (words 0 to 1).
pub const JOB_ADOPT: u64 = 2;
/// A function called, the function (word 0), its arguments beside the ring.
pub const JOB_CALL: u64 = 3;

/// The head of an `await`'s resume, the engine's own `Resume` reaction.
pub const RESUME_HEAD: u64 = JOB_REACTION | 1 << 8 | (u32::MAX as u64) << 32;
/// The head of an async generator's resume after an `await`.
pub(crate) const GENERATOR_RESUME_HEAD: u64 = JOB_REACTION | 3 << 8 | (u32::MAX as u64) << 32;
/// The head of an async generator's resume after a `yield`'s `await`.
pub const YIELD_HEAD: u64 = JOB_REACTION | 3 << 8 | 1 << 24 | (u32::MAX as u64) << 32;
// The task bytes the jobs thunk writes into `World::task`.
/// The task byte of an `await`'s resume.
pub const TASK_RESUME: u32 = 1;
/// The task byte of an async generator's resume.
pub const TASK_GENERATOR_RESUME: u32 = 3;
/// The task byte of no job a trace follows from.
pub const TASK_NONE: u32 = 0xff;
/// Where a record's handler, value and resolvers are.
pub(crate) const JOB_HANDLER: i32 = 8;
pub(crate) const JOB_VALUE: i32 = 16;
pub(crate) const JOB_RESOLVE: i32 = 24;
pub(crate) const JOB_REJECT: i32 = 32;
/// Where a record's context is, the same word for every kind ([`World::context`]).
pub const JOB_CONTEXT: i32 = 40;
/// Values in one `then`'s record in a pending promise's run.
///
/// `[on_ok, on_err, kinds, resolve, reject, promise, context]`, the context the one in
/// [`World::context`] as the `then` was made.
pub const PROMISE_RECORD: usize = 7;
/// The low half of the head of a reaction whose handler is a program's function.
pub const HANDLER_HEAD: u32 = JOB_REACTION as u32;
// Where the fields of the engine's running-job record are.
/// Where the reaction's `resolve` is.
pub const TASK_RESOLVE: i32 = 16;
/// Where the promise a reaction settles is.
pub const TASK_TARGET: i32 = 24;
/// Where the reaction's `reject` is.
pub const TASK_REJECT: i32 = 32;
/// Where the count of roots before the job is.
pub const TASK_DEPTH: i32 = 40;
/// The task byte of a reaction of a program's function.
pub const TASK_PLAIN: u32 = 0;
/// A record's size as a shift.
pub(crate) const JOB_SHIFT: u32 = 6;

/// In a [`World::string_units`] word, the units are two bytes each.
pub const TWO_BYTE: u64 = 1 << 63;

/// In a [`World::string_hashes`] word, the string is the canonical one for its contents.
pub const INTERNED: u32 = 1 << 31;

/// In a [`World::string_hashes`] word of a canonical string, its hash's bits.
pub(crate) const HASH_BITS: u32 = (1 << 30) - 1;

/// What a collection's table mixes into a string's hash before the seed.
pub const TABLE_STRING_TAG: u64 = 0x9e37_79b9_7f4a_7c15;

/// Without [`INTERNED`], the string forwards to the twin in its low thirty bits ([`TWIN`]).
pub const FORWARD: u32 = 1 << 30;

/// In a [`FORWARD`] word, the canonical twin's id.
pub const TWIN: u32 = FORWARD - 1;

/// A string's cell as generated code makes one, written whole before anything looks.
pub const STRING_HEAD_GRANULES: u32 = 3;
/// The second word of a narrow one-byte flat string.
pub const STRING_NARROW_WORD: u64 = 1 << STRING_ONE_BYTE_BIT;
/// The second word of a rope.
pub const STRING_ROPE_WORD: u64 = 2 << 32;
/// The one-byte flag's bit in the second word.
pub const STRING_ONE_BYTE_BIT: u32 = 40;
/// A join this long or longer is a rope rather than a copy.
pub const ROPE_THRESHOLD: u32 = 24;
/// The tip flag's bit in the second word, a join appending in place.
pub const STRING_TIP_BIT: u32 = 41;
/// The largest buffer a tip has, in bytes, its granules are sixteen bits.
pub const STRING_TIP_MOST: u32 = u16::MAX as u32 * 8;
/// The second word of a tip view at a buffer's start.
pub const STRING_TIP_VIEW_WORD: u64 = 3 << 32 | 3 << STRING_ONE_BYTE_BIT;

/// A canonical join at most this long is looked up as a known name.
pub const NAME_JOIN: u32 = 64;
/// Entries in [`World::joined`], a power of two.
pub const JOINED_SLOTS: u32 = 16384;
/// Where [`World::joined`]'s epoch is, before the first entry.
///
/// A sweep moves the epoch rather than clearing the table.
pub(crate) const JOINED_EPOCH: i32 = -16;
/// Where an entry of [`World::joined`] keeps the epoch it was written in.
pub(crate) const JOINED_ENTRY_EPOCH: i32 = 12;
/// A pair's slot in [`World::joined`], from the products' high bits.
pub const JOIN_MIX_LEFT: u32 = 0x9e37_79b9;
/// The multiplier of the right half's id.
pub const JOIN_MIX_RIGHT: u32 = 0x85eb_ca6b;
/// The shift that keeps the products' high bits, one per slot.
pub const JOIN_MIX_SHIFT: u32 = 32 - JOINED_SLOTS.trailing_zeros();
/// A piece this long or longer may be a view of its string.
pub const SLICE_VIEW: u32 = 64;
/// The longest answer a template's parts are copied into as one flat string.
pub const CONCAT_FLAT: u32 = 256;
/// The longest string there may be, in units.
pub const MAX_STRING_LENGTH: u32 = (1 << 29) - 24;

impl World {
    /// Where the world keeps the engine.
    pub(crate) const ENGINE: i32 = core::mem::offset_of!(Self, engine) as i32;
    /// Where the world keeps the object slab's base.
    pub(crate) const OBJECTS: i32 = core::mem::offset_of!(Self, objects) as i32;
    /// Where the world keeps the scope slab's base.
    pub(crate) const SCOPES: i32 = core::mem::offset_of!(Self, scopes) as i32;
    /// Where the world keeps the strings' cage's base.
    pub(crate) const STRINGS: i32 = core::mem::offset_of!(Self, strings) as i32;
    pub(crate) const ROPES: i32 = core::mem::offset_of!(Self, ropes) as i32;
    /// Where the world keeps the runs' cage's base.
    pub(crate) const RUNS: i32 = core::mem::offset_of!(Self, runs) as i32;
    /// Where the world keeps the entry table.
    pub(crate) const ENTRIES: i32 = core::mem::offset_of!(Self, entries) as i32;
    pub(crate) const STACK_LIMIT: i32 = core::mem::offset_of!(Self, stack_limit) as i32;
    pub(crate) const STRING_LENGTHS: i32 = core::mem::offset_of!(Self, string_lengths) as i32;
    pub(crate) const SHAPE_BASES: i32 = core::mem::offset_of!(Self, shape_bases) as i32;
    pub(crate) const SINGLE_STRINGS: i32 = core::mem::offset_of!(Self, single_strings) as i32;
    pub(crate) const PROTOS: i32 = core::mem::offset_of!(Self, protos) as i32;
    pub(crate) const FAST_REFUSED: i32 = core::mem::offset_of!(Self, fast_refused) as i32;
    /// Where the world keeps the running realm.
    pub(crate) const REALM: i32 = core::mem::offset_of!(Self, realm) as i32;
    /// Where the world keeps the interpreter frame's locals a loop entry reads.
    pub(crate) const OSR: i32 = core::mem::offset_of!(Self, osr) as i32;
    pub(crate) const OSR_SCOPE: i32 = core::mem::offset_of!(Self, osr_scope) as i32;
    pub(crate) const OSR_GENERATOR: i32 = core::mem::offset_of!(Self, osr_generator) as i32;
    pub(crate) const OSR_ARGUMENTS: i32 = core::mem::offset_of!(Self, osr_arguments) as i32;
    pub(crate) const EMPTY_VALUES: i32 = core::mem::offset_of!(Self, empty_values) as i32;
    pub(crate) const EMPTY_ELEMENTS: i32 = core::mem::offset_of!(Self, empty_elements) as i32;
    /// Where the world keeps [`World::no_elements`].
    pub(crate) const NO_ELEMENTS: i32 = core::mem::offset_of!(Self, no_elements) as i32;
    pub(crate) const DEBUGGING: i32 = core::mem::offset_of!(Self, debugging) as i32;
    pub(crate) const NAME_EPOCH: i32 = core::mem::offset_of!(Self, name_epoch) as i32;
    pub(crate) const NAME_RECEIVER: i32 = core::mem::offset_of!(Self, name_receiver) as i32;
    pub(crate) const STRING_UNITS: i32 = core::mem::offset_of!(Self, string_units) as i32;
    /// Where the world keeps [`World::windows`].
    pub(crate) const WINDOWS: i32 = core::mem::offset_of!(Self, windows) as i32;
    /// [`WorldCell::doorbell`], from the world, just in front of it.
    pub(crate) const DOORBELL: i32 = core::mem::offset_of!(WorldCell, doorbell) as i32
        - core::mem::offset_of!(WorldCell, world) as i32;
    /// The first slot of [`WorldCell::constants`], from the world. Slot `n` is `8 × n` further on.
    pub(crate) const CONSTANTS: i32 = (core::mem::offset_of!(WorldCell, constants)
        + core::mem::offset_of!(Constants, slots)) as i32
        - core::mem::offset_of!(WorldCell, world) as i32;
    pub(crate) const TIER_HEAT: i32 = core::mem::offset_of!(Self, tier_heat) as i32;
    pub(crate) const REGEXP_CELLS: i32 = core::mem::offset_of!(Self, regexp_cells) as i32;
    pub(crate) const REGEXP_SEARCH: i32 = core::mem::offset_of!(Self, regexp_search) as i32;
    pub(crate) const REGEXP_VALUES: i32 = core::mem::offset_of!(Self, regexp_values) as i32;
    pub(crate) const REGEXP_LAST: i32 = core::mem::offset_of!(Self, regexp_last) as i32;
    pub(crate) const EMPTY_STRING: i32 = core::mem::offset_of!(Self, empty_string) as i32;
    pub(crate) const STRING_HASHES: i32 = core::mem::offset_of!(Self, string_hashes) as i32;
    pub(crate) const RESUMES: i32 = core::mem::offset_of!(Self, resumes) as i32;
    pub(crate) const FOR_IN: i32 = core::mem::offset_of!(Self, for_in) as i32;
    /// Where the world keeps [`World::joined`].
    pub(crate) const JOINED: i32 = core::mem::offset_of!(Self, joined) as i32;
    pub(crate) const HOST_DISPLAYS: i32 = core::mem::offset_of!(Self, host_displays) as i32;
    pub(crate) const JOB_CALLEE: i32 = core::mem::offset_of!(Self, job_callee) as i32;
    pub(crate) const RESUME_MODE: i32 = core::mem::offset_of!(Self, resume_mode) as i32;
    pub(crate) const JOBS: i32 = core::mem::offset_of!(Self, jobs) as i32;
    pub(crate) const JOBS_MASK: i32 = core::mem::offset_of!(Self, jobs_mask) as i32;
    pub(crate) const JOBS_HEAD: i32 = core::mem::offset_of!(Self, jobs_head) as i32;
    pub(crate) const JOBS_TAIL: i32 = core::mem::offset_of!(Self, jobs_tail) as i32;
    pub(crate) const JOBS_OWED: i32 = core::mem::offset_of!(Self, jobs_owed) as i32;
    pub(crate) const CONTEXT: i32 = core::mem::offset_of!(Self, context) as i32;
    pub(crate) const PROMISE_SHAPE: i32 = core::mem::offset_of!(Self, promise_shape) as i32;
    pub(crate) const PROMISE_PLAIN_AT: i32 = core::mem::offset_of!(Self, promise_plain_at) as i32;
    pub(crate) const ASYNC_SHAPE: i32 = core::mem::offset_of!(Self, async_shape) as i32;
    pub(crate) const PROMISE_THEN: i32 = core::mem::offset_of!(Self, promise_then) as i32;
    pub(crate) const WATCH_SETTLED: i32 = core::mem::offset_of!(Self, watch_settled) as i32;
    /// Where the world keeps [`World::ascii_collation`].
    pub(crate) const ASCII_COLLATION: i32 = core::mem::offset_of!(Self, ascii_collation) as i32;
    pub(crate) const TASK: i32 = core::mem::offset_of!(Self, task) as i32;
    pub(crate) const YIELD_REALM: i32 = core::mem::offset_of!(Self, yield_realm) as i32;
    pub(crate) const ITER_RESULT_SHAPE: i32 = core::mem::offset_of!(Self, iter_result_shape) as i32;
    pub(crate) const OBJECT_PROTOTYPE: i32 = core::mem::offset_of!(Self, object_prototype) as i32;
    pub(crate) const THENLESS_SHAPE: i32 = core::mem::offset_of!(Self, thenless_shape) as i32;
    pub(crate) const DATE_TIME: i32 = core::mem::offset_of!(Self, date_time) as i32;
    /// Where the world keeps [`World::date_fields`].
    pub(crate) const DATE_FIELDS: i32 = core::mem::offset_of!(Self, date_fields) as i32;
    /// Where the world keeps [`World::number_strings`].
    pub(crate) const NUMBER_STRINGS: i32 = core::mem::offset_of!(Self, number_strings) as i32;
    /// Where the world keeps [`World::printed`].
    pub(crate) const PRINTED: i32 = core::mem::offset_of!(Self, printed) as i32;
    /// Where the world keeps [`World::bigints`].
    pub(crate) const BIGINTS: i32 = core::mem::offset_of!(Self, bigints) as i32;
    pub(crate) const JOB_ARGUMENT: i32 = core::mem::offset_of!(Self, job_argument) as i32;
}

/// Where a WebAssembly instance's context keeps the engine.
///
/// What compiled JavaScript writes before entering an export directly
/// ([`Op::CallWasm`]).
///
/// [`Op::CallWasm`]: crate::opt::graph::Op::CallWasm
pub const WASM_CONTEXT_ENGINE: i32 = 0;
/// Where the context keeps the lowest stack address a body may run at.
pub const WASM_CONTEXT_FLOOR: i32 = 32;

/// A poll's answer to leave for the interpreter at the loop's header.
pub const POLL_LEAVE: u64 = 1;
/// A Fast back edge with a matching Peak entry, entered at once.
pub const POLL_HANDOVER: u64 = 2;

/// Frame words a deopt rebuilds that are not slots of the interpreter's frame.
///
/// Numbered far above any real slot
/// ([`Graph::deopt_frame`](crate::opt::graph::Graph::deopt_frame)).
pub mod special {
    /// The function that is running.
    pub const CALLEE: u32 = u32::MAX;
    /// `new.target`.
    pub const NEW_TARGET: u32 = u32::MAX - 1;
    /// How many arguments the caller passed.
    pub const ARGC: u32 = u32::MAX - 2;
    /// The innermost scope the body pushed, where it pushed any, the interpreter frame's scope.
    pub const SCOPE: u32 = u32::MAX - 3;
    /// How many scopes the body has pushed, the interpreter frame's scope depth.
    pub const SCOPE_DEPTH: u32 = u32::MAX - 4;
    /// Where one interpreter frame's words end and an inlined callee's begin.
    pub const INLINED: u32 = u32::MAX - 5;
    /// The generator a suspendable activation belongs to.
    pub const GENERATOR: u32 = u32::MAX - 6;
    /// The activation's `arguments` object, where the body made one.
    pub const ARGUMENTS: u32 = u32::MAX - 7;
    /// The activation's `this`, where the caller did not pass it.
    pub const THIS: u32 = u32::MAX - 8;
    /// The end of a derived constructor's words and the start of its inlined parent's.
    pub const SUPER: u32 = u32::MAX - 9;
    /// The end of a caller's words and the start of an inlined never-awaiting async function's.
    pub const SETTLES: u32 = u32::MAX - 10;
    /// The end of a derived constructor's words and the start of its class's inlined field
    /// initializer's, whose answer is dropped, the instance staying on the caller's stack.
    pub const INITIALIZER: u32 = u32::MAX - 11;
    /// The end of a caller's words and the start of the global getter its `GetGlobalPropForCall`
    /// wrote out, the method still to be read of the getter's answer.
    pub const FUSED: u32 = u32::MAX - 12;
    /// A frame handed back halfway through its `GetGlobalPropForCall`, the global's value on its
    /// stack and the method still to be read of it.
    pub const HALFWAY: u32 = u32::MAX - 13;
    /// Whether a slot is one of these rather than a slot of the frame.
    #[must_use]
    pub const fn is(slot: u32) -> bool {
        slot >= HALFWAY
    }
}

/// Where a compiled frame keeps what it keeps, from the frame pointer.
pub mod frame {
    /// The caller's frame pointer.
    pub const SAVED_FP: i32 = 0;
    /// The return address.
    pub const RETURN_ADDRESS: i32 = 8;
    /// The receiver the caller passed, and argument `i` eight bytes on from it.
    pub const RECEIVER: i32 = 16;
    /// Argument `index`, past the receiver.
    #[must_use]
    pub const fn argument(index: u32) -> i32 {
        RECEIVER + 8 + 8 * index as i32
    }
}

// Every slot one scaled load from the world's register away, twelve bits of eight-byte words.
const _: () = assert!(
    World::CONSTANTS > 0 && World::CONSTANTS % 8 == 0,
    "every constant slot is one scaled load from the world's register"
);
const _: () = assert!(
    World::CONSTANTS as usize + 8 * CONSTANT_SLOTS <= 8 * 4095,
    "the last constant slot is within a load's twelve-bit scaled offset"
);

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn a_constant_has_one_slot_and_a_full_table_gives_none() {
        let constants = super::Constants::default();
        let first = constants.slot(0xfffb_0000_0000_1234).expect("a slot");
        assert_eq!(
            constants.slot(0xfffb_0000_0000_1234),
            Some(first),
            "the same value, the same slot"
        );
        let second = constants.slot(0x0000_0001_0000_0040).expect("a slot");
        assert_ne!(first, second);
        assert_eq!(constants.value(first), 0xfffb_0000_0000_1234);
        assert_eq!(constants.value(second), 0x0000_0001_0000_0040);
        for value in 0..super::CONSTANT_SLOTS as u64 - 2 {
            let slot = constants.slot(value << 20 | 1).expect("room left");
            assert_eq!(constants.value(slot), value << 20 | 1);
        }
        assert_eq!(constants.slot(u64::MAX), None, "every slot given");
        assert_eq!(
            constants.slot(0xfffb_0000_0000_1234),
            Some(first),
            "and the given ones still answer"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no file system to ask")]
    fn nothing_generated_code_calls_is_extern_c() {
        // Files that use the C convention on purpose, called by C, signals or the loader, never by
        // generated code.
        const C: [&str; 9] = [
            "rockjumper_cli/src/cpu.rs",
            "rockjumper_cli/src/crash.rs",
            "rockjumper_cli/src/prof.rs",
            "rockjumper/src/wasm/guard.rs",
            "rockjumper/src/wasm/compile.rs",
            "rockjumper/src/os/sampler.rs",
            "rockjumper/src/heap/stack.rs",
            "rockjumper/src/heap/stack_arm64.rs",
            "rockjumper/src/heap/stack_x64.rs",
        ];
        fn walk(at: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(at)
                .expect("a directory of the workspace")
                .flatten()
            {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let text = std::fs::read_to_string(&path).expect("a source file");
                    let shown = path.to_string_lossy().replace('\\', "/");
                    for (number, line) in text.lines().enumerate() {
                        let code = line.trim_start();
                        if !code.starts_with("//")
                            && code.contains("extern \"C\" fn")
                            && !C.iter().any(|file| shown.ends_with(file))
                        {
                            found.push(format!("{shown}:{}: {code}", number + 1));
                        }
                    }
                }
            }
        }
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = Vec::new();
        for member in [
            "rockjumper_cli",
            "rockjumper_jit",
            "rockjumper",
            "rockjumper_syntax",
        ] {
            walk(&crates.join(member).join("src"), &mut found);
        }
        // The macros' own definitions are the one place the convention is spelled out.
        found.retain(|line| !line.contains("rockjumper_jit/src/abi/calling.rs"));
        assert!(
            found.is_empty(),
            "written `extern \"C\"` where it is `#[jit_abi]` or `jit_fn!`:\n{}",
            found.join("\n")
        );
    }
}
