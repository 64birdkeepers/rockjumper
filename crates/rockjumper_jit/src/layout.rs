// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The heap as generated code sees it.
//!
//! Generated code reads the engine's `#[repr(C)]` records at these offsets. The engine checks at
//! compile time that its records match.

/// Below this a value is its own double, so unboxing one is a bit move.
pub const TAG_BASE: u64 = 0xfff8_0000_0000_0000;
/// The bits above a payload.
pub const TAG_MASK: u64 = 0xffff_0000_0000_0000;
/// A thirty-two-bit integer, in the low word.
pub const TAG_INT: u64 = 0xfff9_0000_0000_0000;
/// `undefined`, `null`, the two booleans and the hole, the values that are nothing but themselves.
pub const TAG_SINGLETON: u64 = 0xfffa_0000_0000_0000;
/// An object, whose low word is its id in the object slab.
pub const TAG_OBJECT: u64 = 0xfffb_0000_0000_0000;
/// A string, whose low word is its id in the string heap.
pub const TAG_STRING: u64 = 0xfffc_0000_0000_0000;
/// A symbol, whose id says nothing generated code reads.
pub const TAG_SYMBOL: u64 = 0xfffd_0000_0000_0000;
/// A bigint, which only the engine reads.
pub const TAG_BIGINT: u64 = 0xfffe_0000_0000_0000;

/// A scope as compiled code holds one, its id in the low word.
///
/// Never a value a program sees, tagged so the stack scan finds it.
pub const TAG_SCOPE: u64 = 0xffff_0000_0000_0000;

/// The scope a word names, the scope tag over a 32-bit id.
#[must_use]
pub const fn scope_of(bits: u64) -> Option<u32> {
    if bits >> 32 == TAG_SCOPE >> 32 {
        Some(bits as u32)
    } else {
        None
    }
}

/// A WebAssembly struct or array in the aggregates' cage, null's tag over the handle.
pub const TAG_AGGREGATE: u64 = TAG_SINGLETON;

/// The granules of a compact array's cell before its elements.
pub(crate) const CELL_ARRAY_HEAD: u32 = 2;

/// The least aggregate handle, past every singleton and below every cell.
pub const AGGREGATE_FIRST: u32 = 1 << 20;

/// The refill shim's bit asking room in the cells' cage.
pub const CELLS_ROOM: u32 = 1 << 31;

/// The aggregate a word names, where it names one.
#[must_use]
pub const fn aggregate_of(bits: u64) -> Option<u32> {
    if bits >> 32 == TAG_AGGREGATE >> 32 && bits as u32 >= AGGREGATE_FIRST {
        Some(bits as u32)
    } else {
        None
    }
}

/// `undefined`.
pub const UNDEFINED: u64 = TAG_SINGLETON;
/// `null`, one past `undefined`, which makes `x == null` a subtract and one unsigned compare.
pub const NULL: u64 = TAG_SINGLETON | 1;
/// `false`, one below `true`, so `FALSE | b` boxes a `b` of 0 or 1.
pub const FALSE: u64 = TAG_SINGLETON | 2;
/// `true`, one past `false`.
pub const TRUE: u64 = TAG_SINGLETON | 3;
/// The hole, a `let` before its declaration or an absent element.
pub const EMPTY_BITS: u64 = TAG_SINGLETON | 4;
/// The answer of a stop that saw to its own resume.
pub const ANSWER_COMING: u64 = TAG_SINGLETON | 8;
/// A rest parameter's array compiled code did not make.
///
/// The low half is where the rest begins, only in a frame a hand-back rebuilds.
pub const REST_FORWARDED: u64 = TAG_SINGLETON | 0x1_0000;

/// An `arguments` object compiled code did not make.
///
/// The body only reads its length and elements, the caller's words.
pub const ARGUMENTS_UNMADE: u64 = TAG_SINGLETON | 0x2_0000;

/// Where the rest begins, for a word that is a [`REST_FORWARDED`].
#[must_use]
pub const fn rest_forwarded(bits: u64) -> Option<u32> {
    if bits & !0xffff == REST_FORWARDED {
        Some(bits as u16 as u32)
    } else {
        None
    }
}

/// The one `NaN` a boxed double may be, since `===` compares bits.
pub const CANONICAL_NAN: u64 = 0x7ff8_0000_0000_0000;
/// Negative zero, always a double, as no integer can hold it.
pub(crate) const NEGATIVE_ZERO: u64 = 0x8000_0000_0000_0000;

// Objects, a forty-byte head and then the layout's capacity of slots.

/// A handle is a granule offset, the address its base plus the handle shifted.
pub const HANDLE_SHIFT: u32 = 3;
/// Granules a record takes besides its slots.
pub const OBJECT_HEAD_GRANULES: u32 = 5;
/// Where the cage's first window's cursor is, from the cage's base.
///
/// Cursor and limit are handles, a `u32` each ([`window_of`]).
pub const OBJECT_CURSOR: i32 = 0;
/// Where the first window's limit is, from the cage's base.
pub const OBJECT_LIMIT: i32 = 4;
/// Nonzero while a cycle's helpers mark the cage, a word of its header.
///
/// Generated code asks it before trimming a run's front.
pub const CAGE_CYCLING: i32 = WINDOWS as i32 * WINDOW_BYTES + 16;
const _: () = assert!(
    CAGE_CYCLING == 1016,
    "the cycling word sits past the windows and the header's two pointers"
);
/// Nonzero while a major in part counts on every old cell written being marked so, the word after
/// [`CAGE_CYCLING`].
///
/// The write barrier reads the two as one and lets no old value through where either is set.
pub const CAGE_KEEPING: i32 = CAGE_CYCLING + 4;
/// How long a run is before `shift` trims its front rather than moving the rest.
pub const TRIM_FROM: u32 = 16;
/// A window for each cell size up to this many granules, 512 bytes.
pub const WINDOW_CLASSES: u32 = 64;
/// The bytes one window takes in the allocator's header, its cursor, then its limit.
pub const WINDOW_BYTES: i32 = 8;
/// The window a cell of `granules` is made in, for the collector and generated code.
#[must_use]
pub const fn window_of(granules: u32) -> u32 {
    if granules <= WINDOW_CLASSES {
        granules
    } else {
        0
    }
}
/// The size of a rope's or view's cell, a header and a granule.
pub const STRING_WINDOW_GRANULES: u32 = crate::abi::STRING_HEAD_GRANULES + 1;
/// The strings' window for ropes and views while the engine keeps one (`World::ropes`).
///
/// Window zero otherwise.
pub const ROPE_WINDOW: u32 = window_of(STRING_WINDOW_GRANULES);
const _: () = assert!(ROPE_WINDOW != 0, "a rope's size has a window");
/// The first of the compact records' windows, apart from other cells of their size.
pub const COMPACT_WINDOWS: u32 = WINDOW_CLASSES + 1;
/// How many windows a cage has.
pub const WINDOWS: u32 = COMPACT_WINDOWS + WINDOW_CLASSES - COMPACT_HEAD_GRANULES;
/// The window a record of `capacity` is made in.
#[must_use]
pub const fn window_of_record(capacity: Capacity) -> u32 {
    let granules = capacity.granules();
    if capacity.is_compact() && granules < WINDOW_CLASSES {
        COMPACT_WINDOWS + granules - COMPACT_HEAD_GRANULES
    } else {
        window_of(granules)
    }
}
/// How big every cell of `window` is in granules, zero for window zero.
#[must_use]
pub const fn window_granules(window: u32) -> u32 {
    if window >= COMPACT_WINDOWS {
        window - COMPACT_WINDOWS + COMPACT_HEAD_GRANULES
    } else {
        window
    }
}
const _: () = assert!(
    window_granules(window_of_record(Capacity::compact(0))) == COMPACT_HEAD_GRANULES
        && window_of_record(Capacity::compact(59)) == WINDOWS - 1,
    "the window arithmetic covers every compact record size from empty to the largest"
);
/// Where window `window`'s cursor and limit are, from the cage's base.
#[must_use]
pub const fn window_cursor(window: u32) -> i32 {
    OBJECT_CURSOR + window as i32 * WINDOW_BYTES
}
/// Where window `window`'s limit is, from the cage's base.
#[must_use]
pub const fn window_limit(window: u32) -> i32 {
    OBJECT_LIMIT + window as i32 * WINDOW_BYTES
}
/// A cage's size and alignment, eight gigabytes.
#[cfg(all(target_pointer_width = "64", not(miri), not(rockjumper_small_cage)))]
pub const CAGE: usize = 8 << 30;
/// See the 64-bit definition.
#[cfg(all(target_pointer_width = "64", not(miri), rockjumper_small_cage))]
pub const CAGE: usize = 512 << 20;
/// See the 64-bit definition.
#[cfg(miri)]
pub const CAGE: usize = 16 << 20;
/// See the 64-bit definition.
#[cfg(all(not(target_pointer_width = "64"), not(miri)))]
pub const CAGE: usize = 256 << 20;
/// The cage's mark bitmap, from its base, a bit per granule.
///
/// The write barrier tests the written cell's mark bit, only an old cell is remembered, and sets
/// its written bit ([`CAGE_WRITTEN`]) where it is set.
pub const CAGE_MARKS: usize = 16 << 10;
/// From the cage's base, its written bitmap, a bit per granule.
pub const CAGE_WRITTEN: usize = CAGE_MARKS + 3 * (CAGE / 64);
/// The cage's dirty map, a byte per block set by the write barrier.
pub const CAGE_DIRTY: usize = (CAGE_WRITTEN + CAGE / 64 + CAGE / 128).next_multiple_of(8);
/// A handle's block in the dirty map, as a shift, 32 KB of granules.
pub const CAGE_BLOCK_SHIFT: u32 = 12;
/// The record's layout, a `u32`.
pub const OBJECT_SHAPE: usize = 0;
/// The record's form byte, extensible and compact bits.
pub const OBJECT_FORM: usize = 4;
/// The form byte's bit saying properties may still be added.
pub const OBJECT_EXTENSIBLE_BIT: u32 = 0;
/// The bit of the form byte that says the record is compact.
///
/// An ordinary object without a host class, whose record has no payload, its spilled run where a
/// full record's payload begins, and its slots a word earlier.
pub const OBJECT_COMPACT_BIT: u32 = 3;
/// The record's flags byte ([`OBJECT_PROTOTYPE_BIT`] and the rest).
pub const OBJECT_FLAGS: usize = 5;
/// The bit of the flags that says something has had the object as its prototype.
pub const OBJECT_PROTOTYPE_BIT: u32 = 0;
/// The flags' bit saying the object is `[[IsHTMLDDA]]`.
pub const OBJECT_UNDETECTABLE_BIT: u32 = 3;
/// The flags' bit saying a non-function object is callable, a proxy over a function.
pub const OBJECT_CALLABLE_EXOTIC_BIT: u32 = 4;
/// The elements' kind byte, one of the `ELEMENTS_*` kinds.
pub const OBJECT_ELEMENTS_KIND: usize = 6;
/// The slots the record holds itself, a byte, its layout's capacity.
pub const OBJECT_CAPACITY: usize = 7;
/// The elements, a pointer just past their header.
pub const OBJECT_ELEMENTS: usize = 8;
/// The data tag, a `u32`, what the object is, one of the `DATA_*` tags.
pub const OBJECT_DATA: usize = 16;
/// The data word, an array's length, a function's body, or what the tag says.
pub const OBJECT_DATA_WORD: usize = 20;
/// The data payload, a `u64`, a primitive wrapper's value, a date's time, a function's state.
pub const OBJECT_DATA_PAYLOAD: usize = 24;
/// A WebAssembly type's supertypes by depth, Cohen's display.
///
/// So a cast to a shallow type is one load and a compare.
pub const WASM_DISPLAY: usize = 8;
/// A row's size in bytes, as a shift.
pub const WASM_DISPLAY_SHIFT: u32 = 5;
const _: () = assert!(
    WASM_DISPLAY * 4 == 1 << WASM_DISPLAY_SHIFT,
    "a display row is as large as the shift compiled code scales by"
);
/// A function's body in the data word, compared with the tag as one word.
pub const OBJECT_FUNCTION_CODE: usize = 20;
/// A function's record in the function arena.
pub const OBJECT_FUNCTION_STATE: usize = 24;
/// The scope a function closed over, a scope id.
pub const OBJECT_FUNCTION_SCOPE: usize = 28;
/// The run holding the slots at and past the capacity.
pub const OBJECT_SPILLED: usize = 32;
/// The first of the record's own slots, later slots spilling into the run.
pub const OBJECT_INLINE: usize = 40;
/// A run's count, the word before its first value.
pub const RUN_LENGTH: i32 = -8;
/// A run's length and capacity before the elements, or [`ELEMENTS_NOT_DENSE`].
pub const ELEMENTS_LENGTH: i32 = -8;
/// From the elements' pointer, the run's capacity, a `u32`.
pub const ELEMENTS_CAPACITY: i32 = -4;
/// Where the capacity word stands in the run's header read whole from [`ELEMENTS_LENGTH`].
pub const ELEMENTS_CAPACITY_SHIFT: u32 = 32;
const _: () = assert!(
    ELEMENTS_CAPACITY - ELEMENTS_LENGTH == 4 && ELEMENTS_CAPACITY_SHIFT == 32,
    "the capacity word is the upper half of the header word the length begins"
);

/// A compact record's spilled run, where a full record's payload begins.
pub const COMPACT_SPILLED: usize = 24;
/// A compact record's first slot.
pub const COMPACT_INLINE: usize = 32;
/// Granules a compact record takes besides its slots.
pub const COMPACT_HEAD_GRANULES: u32 = 4;
const _: () = assert!(
    COMPACT_INLINE == COMPACT_SPILLED + 8 && COMPACT_INLINE == 8 * COMPACT_HEAD_GRANULES as usize,
    "a compact record's slots follow its spilled pointer at the end of its head"
);
const _: () = assert!(
    OBJECT_INLINE == OBJECT_SPILLED + 8 && OBJECT_INLINE == 8 * OBJECT_HEAD_GRANULES as usize,
    "a full record's slots follow its spilled pointer at the end of its head"
);
// A compact record is a full one less its payload's word, and code that meets either reads its run
// and slots from its address less the form byte's compact bit, which is that word's size.
const _: () = assert!(
    OBJECT_INLINE - COMPACT_INLINE == 1 << OBJECT_COMPACT_BIT
        && OBJECT_SPILLED - COMPACT_SPILLED == 1 << OBJECT_COMPACT_BIT,
    "the compact form moves the slots by the bit compiled code tests"
);
// A record's words are written a pair at a time, so pairs sit together.
const _: () = assert!(
    OBJECT_ELEMENTS == OBJECT_SHAPE + 8
        && COMPACT_SPILLED == OBJECT_DATA + 8
        && OBJECT_SPILLED == OBJECT_DATA_PAYLOAD + 8,
    "a record's words follow each other in the order compiled code reads them"
);

/// How many slots a record holds itself, and in which form ([`slot_place`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Capacity {
    slots: u8,
    compact: bool,
}

impl Capacity {
    /// A full record of `slots` slots.
    #[must_use]
    pub const fn full(slots: u8) -> Self {
        Self {
            slots,
            compact: false,
        }
    }

    /// A compact record of `slots` slots.
    #[must_use]
    pub const fn compact(slots: u8) -> Self {
        Self {
            slots,
            compact: true,
        }
    }

    /// The capacity a record's form and capacity bytes say ([`OBJECT_FORM`], [`OBJECT_CAPACITY`]).
    #[must_use]
    pub const fn of_bytes(form: u8, slots: u8) -> Self {
        Self {
            slots,
            compact: form >> OBJECT_COMPACT_BIT & 1 != 0,
        }
    }

    /// The same form with `slots` slots, what a layout's tree settles to.
    #[must_use]
    pub const fn with_slots(self, slots: u8) -> Self {
        Self {
            slots,
            compact: self.compact,
        }
    }

    /// How many slots the record holds itself.
    #[must_use]
    pub const fn slots(self) -> u8 {
        self.slots
    }

    /// Whether the record is compact.
    #[must_use]
    pub const fn is_compact(self) -> bool {
        self.compact
    }

    /// Where the record's first slot is.
    #[must_use]
    pub const fn inline_at(self) -> usize {
        OBJECT_INLINE - ((self.compact as usize) << OBJECT_COMPACT_BIT)
    }

    /// Where the record's spilled run is.
    #[must_use]
    pub const fn spilled_at(self) -> usize {
        OBJECT_SPILLED - ((self.compact as usize) << OBJECT_COMPACT_BIT)
    }

    /// Granules the record takes before its slots.
    #[must_use]
    pub const fn head_granules(self) -> u32 {
        OBJECT_HEAD_GRANULES - self.compact as u32
    }

    /// Granules the whole record takes.
    #[must_use]
    pub const fn granules(self) -> u32 {
        self.head_granules() + self.slots as u32
    }

    /// The form byte of a fresh record of this form ([`OBJECT_FORM`]), extensible.
    #[must_use]
    pub const fn form_byte(self) -> u8 {
        1 << OBJECT_EXTENSIBLE_BIT | (self.compact as u8) << OBJECT_COMPACT_BIT
    }

    /// The first word of a fresh record of layout `shape` and this form.
    #[must_use]
    pub const fn head_word(self, shape: u32) -> u64 {
        shape as u64
            | (self.form_byte() as u64) << (8 * OBJECT_FORM)
            | (self.slots as u64) << (8 * OBJECT_CAPACITY)
    }
}

// The arithmetic above against the layout it stands for.
const _: () = {
    let (full, compact) = (Capacity::full(3), Capacity::compact(3));
    assert!(
        full.inline_at() == OBJECT_INLINE && compact.inline_at() == COMPACT_INLINE,
        "the capacity arithmetic finds the first slot where the layout puts it"
    );
    assert!(
        full.spilled_at() == OBJECT_SPILLED && compact.spilled_at() == COMPACT_SPILLED,
        "the capacity arithmetic finds the spilled pointer where the layout puts it"
    );
    assert!(
        full.head_granules() == OBJECT_HEAD_GRANULES
            && compact.head_granules() == COMPACT_HEAD_GRANULES,
        "the capacity arithmetic counts the head granules the layout has"
    );
    assert!(
        Capacity::of_bytes(compact.form_byte(), 3).is_compact()
            && !Capacity::of_bytes(full.form_byte(), 3).is_compact(),
        "the form byte says which form a record has"
    );
};

impl core::fmt::Debug for Capacity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.compact {
            write!(f, "{} compact", self.slots)
        } else {
            write!(f, "{}", self.slots)
        }
    }
}

impl core::fmt::Display for Capacity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self, f)
    }
}

/// Where slot `slot` of a record of `capacity` is.
#[must_use]
pub const fn slot_place(slot: u32, capacity: Capacity) -> SlotPlace {
    if slot < capacity.slots as u32 {
        SlotPlace::Record(capacity.inline_at() as i32 + 8 * slot as i32)
    } else {
        SlotPlace::Spilled {
            index: slot - capacity.slots as u32,
            run: capacity.spilled_at() as i32,
        }
    }
}

/// Where one slot of a record is ([`slot_place`]).
///
/// Two places are one where one access reads both.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SlotPlace {
    /// At this offset from the record.
    Record(i32),
    /// At `index` of the spilled run, whose address the record keeps at `run`.
    Spilled {
        /// The slot's index in the spilled run.
        index: u32,
        /// Where the record keeps the run's address.
        run: i32,
    },
}

/// The longest `new Array(length)` generated code makes itself, within a cage hole.
pub const ARRAY_OF_LENGTH_ROOM: u32 = 1000;

/// Set in the elements capacity of anything but a dense run.
pub const ELEMENTS_NOT_DENSE: u32 = 1 << 31;
/// Set beside [`ELEMENTS_NOT_DENSE`] when the elements are a sparse map.
pub const ELEMENTS_SPARSE: u32 = 1 << 30;
/// Set beside [`ELEMENTS_NOT_DENSE`] on a WebAssembly struct's or array's run.
///
/// `length` values the collector reads, the references, and then raw words up to the capacity,
/// which it does not. No JavaScript elements, to everything but the collector the object has none.
pub const ELEMENTS_RAW: u32 = 1 << 29;
/// Set in a dense run's capacity when its words are doubles' bits, holes `HOLE_NAN`.
pub const ELEMENTS_DOUBLE: u32 = 1 << 28;
/// Set in a dense run's capacity when the run is a literal's shared one.
pub const ELEMENTS_SHARED: u32 = 1 << 27;
/// A hole in a double run, a quiet NaN neither canonical nor a tag.
pub const HOLE_NAN: u64 = 0x7ff8_0000_0000_0001;

// What an object's elements may hold, a byte of the record. A dense kind is
// `ELEMENTS_DENSE + 2 × class + holey`.
/// No elements yet.
pub const ELEMENTS_NONE: u32 = 0;
/// The first dense kind, packed int32s.
pub const ELEMENTS_DENSE: u32 = 2;
/// Packed int32s.
pub const ELEMENTS_PACKED_SMI: u32 = 2;
/// Int32s, and maybe the hole.
pub const ELEMENTS_HOLEY_SMI: u32 = 3;
/// Numbers, each word a value's, the run of words included ([`is_word`]).
pub const ELEMENTS_PACKED_NUMBER: u32 = 4;
/// Numbers held as values, and maybe the hole.
pub const ELEMENTS_HOLEY_NUMBER: u32 = 5;
/// Numbers as doubles' bits ([`ELEMENTS_DOUBLE`]), where `Config::raw_doubles` allows.
pub const ELEMENTS_PACKED_DOUBLE: u32 = 6;
/// Numbers held as doubles' own bits, and maybe the hole.
pub const ELEMENTS_HOLEY_DOUBLE: u32 = 7;
/// Packed values of any kind.
pub const ELEMENTS_PACKED: u32 = 8;
/// Values of any kind, and maybe the hole.
pub const ELEMENTS_HOLEY: u32 = 9;
/// The elements are a sparse map.
pub const ELEMENTS_DICTIONARY: u32 = 10;
/// A mapped `arguments` object's run.
pub const ELEMENTS_MAPPED: u32 = 11;

/// `Config::raw_doubles` for the whole process.
static RAW_DOUBLES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Says whether runs of numbers may hold doubles' own bits from here on.
pub fn set_raw_doubles(on: bool) {
    RAW_DOUBLES.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether runs of numbers may hold doubles' own bits ([`set_raw_doubles`]).
#[inline]
#[must_use]
pub fn raw_doubles() -> bool {
    RAW_DOUBLES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether a number that is no int32 is a word, whole and finite.
#[must_use]
pub fn is_word(number: f64) -> bool {
    number.is_finite() && number.trunc() == number && number != 0.0
}
/// The bit of a dense kind that says the run may hold the hole.
pub const ELEMENTS_HOLEY_BIT: u32 = 1;
/// Beside a packed kind, a shared run ([`ELEMENTS_SHARED`]), readable but not writable.
pub const ELEMENTS_COW: u32 = 16;

// The data tags generated code tests.
/// An ordinary object.
pub const DATA_ORDINARY: u32 = 0;
/// An array, its length is the data word.
pub const DATA_ARRAY: u32 = 1;
/// A function, its body is the data word.
pub const DATA_FUNCTION: u32 = 2;
/// A primitive wrapper, its value in the payload.
pub const DATA_PRIMITIVE: u32 = 3;
/// A `Date`, its time value, a double, in the payload.
pub const DATA_DATE: u32 = 4;
/// An object with `[[ErrorData]]`.
pub const DATA_ERROR: u32 = 5;
/// An `arguments` object, whose run is its elements unless mapped.
pub const DATA_ARGUMENTS: u32 = 6;
/// An object with a side-table slot, whose index is the data word.
pub const DATA_INTERNAL: u32 = 8;
/// A proxy, its target at [`OBJECT_PROXY_TARGET`], its handler next.
pub const DATA_PROXY: u32 = 15;
/// A proxy's target, an object handle.
pub const OBJECT_PROXY_TARGET: usize = 20;
/// A proxy's handler, an object handle.
pub const OBJECT_PROXY_HANDLER: usize = 24;
/// A generator, its flags the data word and its frame the payload ([`GENERATOR_WINDOW`]).
pub const DATA_GENERATOR: u32 = 10;
/// A promise, its status in the low two bits of its flags.
pub const DATA_PROMISE: u32 = 9;
pub(crate) const PROMISE_STATUS: u32 = 0b11;
/// The status of a fulfilled promise.
pub const PROMISE_FULFILLED: u32 = 1;
/// The bit that says a handler is known to be there.
pub const PROMISE_HANDLED: u32 = 1 << 2;
/// A `Map`, `Set`, `WeakMap` or `WeakSet`, its kind and its table's first word.
pub const DATA_TABLE: u32 = 11;
/// An iterator over one, its next entry in the data word, its table the payload.
pub const DATA_TABLE_ITERATOR: u32 = 12;
/// A regular expression, its pattern's index ([`World::regexp_cells`]).
///
/// [`World::regexp_cells`]: crate::abi::World::regexp_cells
pub const DATA_REGEXP: u32 = 13;
/// A host object whose internal methods are the host's.
///
/// Its class in the data word and the host's word in the payload, as an ordinary object's
/// ([`DATA_ORDINARY`]), which carries a class of zero, or the host's.
pub const DATA_HOST_EXOTIC: u32 = 14;

// Host classes, what a fast host call checks of its receiver.

/// The bits of a class's word that are its index.
pub(crate) const HOST_CLASS_INDEX: u32 = (1 << 24) - 1;
/// The class word's bit marking host exotic instances.
pub const HOST_CLASS_EXOTIC: u32 = 1 << 31;
/// The depths a class's ancestors are kept to in the world's table.
///
/// So an `instanceof` of a host class is one load and one compare.
pub const HOST_DISPLAY_DEPTH: u32 = 16;

// Map and Set tables, one run of buckets and ordered entries.

/// A table's entries not deleted, a `u32`, what `size` answers.
pub const TABLE_LIVE: i32 = 0;
/// A table's entries appended, the deleted among them, a `u32`, where the next one goes.
pub const TABLE_USED: i32 = 4;
/// The entries a table has room for, a `u32`.
pub const TABLE_CAPACITY: i32 = 8;
/// A table's kind, a `u32`, [`TABLE_MAP`] and the rest.
pub const TABLE_KIND: i32 = 12;
/// The table that took this one's place once it was rebuilt, or zero.
pub const TABLE_NEXT: i32 = 16;
/// The first entry that may be live, a `u32`, where a walk begins.
///
/// So a walk steps over none of the entries a queue already deleted.
pub const TABLE_FIRST: i32 = 24;
/// A table's buckets, and its entries after them.
pub const TABLE_BUCKETS: i32 = 32;
/// The fewest entries a table has room for.
pub const TABLE_MIN_CAPACITY: u32 = 4;
/// The most entries a table holds. Past it an insertion is a `RangeError`.
pub const TABLE_MAX_CAPACITY: u32 = 1 << 26;
/// Buckets per entry of room, so a full table's chains average half an entry.
pub const TABLE_BUCKETS_PER_ENTRY: u32 = 2;
/// A `Map`.
pub const TABLE_MAP: u32 = 0;
/// A `Set`.
pub const TABLE_SET: u32 = 1;
/// A `WeakMap`.
pub const TABLE_WEAK_MAP: u32 = 2;
/// A `WeakSet`.
pub const TABLE_WEAK_SET: u32 = 3;
/// Words a map entry takes, key, value and hash-and-chain, a set's no value.
pub const TABLE_MAP_STRIDE: u32 = 3;
/// Words a set's entry takes, a key and the hash-and-chain word.
pub const TABLE_SET_STRIDE: u32 = 2;

/// In an iterator's data word, what it hands out and whether it walks a set.
pub const ITERATOR_KIND: u32 = 0b11;
/// The kind of an iterator handing out `[key, value]` entries. Keys are zero and values one.
pub const ITERATOR_ENTRIES: u32 = 2;
/// The bit of an iterator's data word that says it walks a set.
pub const ITERATOR_OF_SET: u32 = 1 << 2;
/// The shift of the next entry to look at in an iterator's data word.
pub const ITERATOR_ENTRY_SHIFT: u32 = 3;

// Generators, the payload its frame's address.

/// In a generator's flags, where it has got to, the low two bits.
pub const GENERATOR_RUNNING: u32 = 0b11;
/// Made, not yet run.
pub const GENERATOR_START: u32 = 0;
/// Stopped, waiting for a resume.
pub const GENERATOR_SUSPENDED: u32 = 1;
/// Running.
pub const GENERATOR_EXECUTING: u32 = 2;
/// Finished.
pub const GENERATOR_DONE: u32 = 3;
/// In a generator's flags, why it last stopped.
pub const GENERATOR_STOP_SHIFT: u32 = 2;
/// Stopped at a `yield`.
pub const GENERATOR_STOP_YIELD: u32 = 0;
/// Stopped at a `yield*` handing out its inner iterator's result as it is.
pub const GENERATOR_STOP_RESULT: u32 = 1;
/// Stopped at an `await`.
pub const GENERATOR_STOP_AWAIT: u32 = 2;
/// In a generator's flags, an async generator at an `await`.
pub const GENERATOR_AWAITING: u32 = 1 << 4;
/// In a generator's flags, its body is async, an async function's or an async generator's.
pub const GENERATOR_ASYNC: u32 = 1 << 6;
/// The frame's body, a `u32`.
pub const GENERATOR_CODE: i32 = 0;
/// Where the frame resumes, a `u32`.
pub const GENERATOR_PC: i32 = 4;
/// The innermost scope the frame had opened, a `u32`.
pub const GENERATOR_SCOPE: i32 = 8;
/// How many scopes the frame had opened, a `u32`.
pub const GENERATOR_OPENED: i32 = 12;
/// The scope the frame began in, a `u32`.
pub const GENERATOR_BASE: i32 = 16;
/// The frame's realm, a `u32`.
pub const GENERATOR_REALM: i32 = 24;
/// How many arguments the generator was called with, a `u32`.
pub const GENERATOR_ARGC: i32 = 28;
/// The words of the window that are live, a `u32`.
pub const GENERATOR_TOP: i32 = 32;
/// The generator's function, a value.
pub const GENERATOR_FUNCTION: i32 = 40;
/// The generator's `this`, a value.
pub const GENERATOR_THIS: i32 = 48;
/// The frame's `arguments` object, or the hole.
pub const GENERATOR_ARGUMENTS: i32 = 56;
/// An async function's promise, a value.
pub const GENERATOR_PROMISE: i32 = 64;
/// An async generator's requests, a run of them, or zero.
pub const GENERATOR_QUEUE: i32 = 72;
/// Values in one request of an async generator's queue.
pub const ASYNC_REQUEST: u32 = 3;
/// The interpreter's frame as it stood, from here on.
pub const GENERATOR_WINDOW: i32 = 80;
/// The most arguments a compiled generator keeps (`Op::MakeGenerator`).
pub const GENERATOR_ARGUMENTS_MOST: u32 = 64;

// Typed array windows, 16 bytes per side-table slot, first element, count and kind.

pub(crate) const WINDOW_SIZE: usize = 16;
pub(crate) const WINDOW_BASE: usize = 0;
pub(crate) const WINDOW_LENGTH: usize = 8;
pub(crate) const WINDOW_KIND: usize = 12;
/// The kind byte of a slot no compiled code reads through.
pub const WINDOW_NONE: u8 = 0xff;
/// The kind byte of a `DataView`'s window, whose count is of bytes.
pub const WINDOW_RAW: u8 = 9;

// Function records, a function's state being its record's id in the function arena.

/// How far apart two function records are.
pub const FUNCTION_SIZE: usize = 80;
/// The kind's tag, a `u32`, [`FUNCTION_JS`] for a function of bytecode.
pub const FUNCTION_KIND: usize = 0;
/// The kind's tag of a function of bytecode.
pub const FUNCTION_JS: u32 = 0;
/// A function of bytecode's code id, a `u32`.
pub const FUNCTION_CODE: usize = 4;
/// The kind tag of a bound function, with its target, `this` and bound arguments.
pub const FUNCTION_BOUND: u32 = 2;
/// A bound function's target, an object id.
pub const FUNCTION_BOUND_TARGET: usize = 4;
/// The `this` a bound function was bound with, a value.
pub const FUNCTION_BOUND_THIS: usize = 8;
/// Where the arguments a bound function puts in front of the caller's are, a pointer to values.
pub const FUNCTION_BOUND_VALUES: usize = 16;
/// How many arguments a bound function puts in front of the caller's.
pub const FUNCTION_BOUND_ARGS: usize = 24;
/// The kind tag of a native, with the Rust function its calls run.
pub const FUNCTION_NATIVE: u32 = 1;
/// The Rust function a native runs, a pointer.
pub const FUNCTION_NATIVE_CALL: usize = 8;
/// The realm that made it.
pub const FUNCTION_REALM: usize = 56;
/// A class constructor's field initializer, an object id, none where it has no fields.
pub const FUNCTION_INITIALIZER: usize = 64;
/// Whether `new` may be used on it, and how, a byte ([`CONSTRUCTOR_BASE`] and the rest).
pub const FUNCTION_CONSTRUCTOR: usize = 69;
/// An ordinary function's construct, its `this` made before the body runs.
pub const CONSTRUCTOR_BASE: u8 = 1;
/// A base class's construct, its `this` made before the body runs.
pub const CONSTRUCTOR_CLASS_BASE: u8 = 2;
/// A derived class's construct, its `this` what its `super()` makes.
pub const CONSTRUCTOR_DERIVED: u8 = 4;
/// Whether its instances get private methods before its body runs, a byte.
pub const FUNCTION_PRIVATE_METHODS: usize = 70;

// The creation table, what `new` of a constructor makes, found by the constructor's id.

/// How many records the creation table has.
pub const CREATIONS: usize = 64;

// The instanceof table, answers by right side and left layout ([`INSTANCES`] records).

/// How many records the `instanceof` table has.
pub const INSTANCES: usize = 16384;
/// The multiplier that spreads the right side over the table.
pub const INSTANCE_HASH_RIGHT: u32 = 0x9e37_79b9;
/// The multiplier that spreads the left side's layout over the table.
pub const INSTANCE_HASH_LAYOUT: u32 = 0x85eb_ca6b;
/// The shift of the mixed hash before it is masked.
pub const INSTANCE_SHIFT: u32 = 7;
/// How far apart two records are.
pub const INSTANCE_SIZE: usize = 28;
/// The right side, an object id.
pub const INSTANCE_RIGHT: usize = 0;
/// The right side's layout when the record was learned.
pub const INSTANCE_RIGHT_SHAPE: usize = 4;
/// The right side's slot holding `prototype`.
pub const INSTANCE_PROTOTYPE_SLOT: usize = 8;
/// What that slot held, an object id.
pub const INSTANCE_PROTOTYPE: usize = 12;
/// The left side's layout, or `NONE_ID` for one that is no object.
pub const INSTANCE_LAYOUT: usize = 16;
/// The prototypes' generation when the record was learned.
pub const INSTANCE_GENERATION: usize = 20;
/// The answer, a byte.
pub const INSTANCE_ANSWER: usize = 24;
/// The multiplier that spreads a constructor's id over the creation table.
pub const CREATION_HASH: u64 = 0x9e37_79b9;
/// The shift of the mixed id before it is masked.
pub const CREATION_SHIFT: u32 = 7;
/// How far apart two records are.
pub const CREATION_SIZE: usize = 28;
/// The constructor, an object id.
pub const CREATION_CONSTRUCTOR: usize = 0;
/// The constructor's layout when the record was learned.
pub const CREATION_CONSTRUCTOR_SHAPE: usize = 4;
/// The constructor's slot holding `prototype`.
pub const CREATION_PROTOTYPE_SLOT: usize = 8;
/// What that slot held, an object id.
pub const CREATION_PROTOTYPE: usize = 12;
/// The instance's first layout, empty, over that prototype.
pub const CREATION_SHAPE: usize = 16;
/// The upper half of a fresh instance's first word.
pub const CREATION_HEAD: usize = 20;
/// How many granules the instance's record takes, a byte.
pub const CREATION_GRANULES: usize = 24;
/// The window it is bumped from, a byte ([`window_of_record`]).
pub const CREATION_WINDOW: usize = 25;

/// A scope's count, the first word of its cell in the scopes' cage.
pub const SCOPE_COUNT: usize = 0;
/// The count's top bit, a function's or script's own scope.
pub const SCOPE_VARIABLE_ENVIRONMENT: u32 = 1 << 31;
/// The scope this one was opened in, a scope id.
pub const SCOPE_PARENT: usize = 4;
/// A `with`'s object, an object id, or none.
pub const SCOPE_OBJECT: usize = 8;
/// The description's entry in the engine's registry, or none.
pub const SCOPE_INFO_ID: usize = 12;
/// The description of the scope's slots, a pointer.
pub const SCOPE_INFO: usize = 16;
/// What a direct `eval` added, or a module's links, null for almost every scope.
pub const SCOPE_RARE: usize = 24;
/// Its variables, in the scope itself, from here on, variable `i` is at `SCOPE_VALUES + 8 * i`.
pub const SCOPE_VALUES: usize = 32;
/// Granules a scope takes before its variables, a cell is this and one per variable.
pub const SCOPE_HEAD_GRANULES: u32 = 4;
/// The most variables a compiled scope has.
pub const SCOPE_INLINE_LIMIT: u32 = 16;

// The shared table of layout-and-name answers, direct-mapped, the engine's `Known`.

/// How many entries the shared table has, a power of two.
pub const KNOWN_SIZE: usize = 32768;
/// How far what stores learn of a layout and name is kept from what reads learn of them.
///
/// A read up the chain and the addition that follows it on the same layout would otherwise take
/// one entry in turn, each pushing the other out.
pub const KNOWN_STORE_SALT: u32 = (KNOWN_SIZE / 2) as u32;
/// How far apart two entries are, an index shifted by five.
pub const KNOWN_SHIFT: u32 = 5;
/// The kind bit setting a name's word apart in the table's key (`PropertyKey::word`).
pub const KNOWN_NAME_KIND: u64 = 1 << 32;
/// The same for a symbol's word, so keyed probes by symbol work too.
pub const KNOWN_SYMBOL_KIND: u64 = 2 << 32;
/// The kind keys a primitive is filed under in place of a layout (`Known::PRIMITIVE`).
pub const KNOWN_PRIMITIVE: [u32; 5] = [
    u32::MAX - 2,
    u32::MAX - 3,
    u32::MAX - 4,
    u32::MAX - 5,
    u32::MAX - 6,
];
/// The multiplier spreading a name's word over the table (`Engine::probe_of_name`).
pub const KNOWN_NAME_MIX: u64 = 0xbf58_476d_1ce4_e5b9;
/// An entry's name, the one word [`KNOWN_NAME_KIND`] marks.
pub const KNOWN_KEY: usize = 0;
/// An entry's receiver layout, a `u32`.
pub const KNOWN_SHAPE: usize = 8;
/// The prototype the property was found on, or none for the receiver's own.
pub const KNOWN_HOLDER: usize = 12;
/// The property's slot, in whichever object the holder names.
pub const KNOWN_SLOT: usize = 16;
/// The prototypes' generation when the entry was learned.
pub const KNOWN_GENERATION: usize = 20;
/// The layout an addition leads to, or none.
pub const KNOWN_NEXT: usize = 24;
/// What a read alone cannot say about the slot, a `u32` ([`KNOWN_OWN_WRITABLE`] and the rest).
pub const KNOWN_FLAGS: usize = 28;
/// In the flags, the slot is the receiver's own writable data property.
pub const KNOWN_OWN_WRITABLE: u32 = 1;
/// In the flags, the name is in an inline slot of the receiver's own.
///
/// `flags >> KNOWN_WORD_SHIFT` is which word of the record.
pub const KNOWN_OWN_INLINE: u32 = 2;
/// The shift of the record's word in the flags of an inline own slot.
pub const KNOWN_WORD_SHIFT: u32 = 8;
/// In the flags, the three bits at this shift, what a direct store may write.
pub const KNOWN_STORE_SHIFT: u32 = 2;
/// The three bits of the store's code.
pub const KNOWN_STORE_MASK: u32 = 7 << KNOWN_STORE_SHIFT;
/// Any value fits.
pub const KNOWN_STORE_ANY: u32 = 0;
/// An int32 fits.
pub const KNOWN_STORE_INT: u32 = 1;
/// A number fits.
pub const KNOWN_STORE_NUMBER: u32 = 2;
/// An object fits.
pub const KNOWN_STORE_OBJECT: u32 = 3;
/// An object fits whose layout an own slot's entry keeps in its generation.
pub const KNOWN_STORE_TYPED: u32 = 4;
/// Nothing fits but what the nullish bit lets through.
pub const KNOWN_STORE_NEVER: u32 = 5;
/// An object fits whose layout an addition's entry keeps in its holder.
pub const KNOWN_STORE_TYPED_ADDITION: u32 = 6;
/// In the flags, `null` and `undefined` fit the field too.
pub const KNOWN_STORE_NULLISH: u32 = 1 << 5;
/// In the flags, a read finds nothing on or above the receiver.
pub const KNOWN_ABSENT: u32 = 1 << 6;
/// What `next` reads as for a getter's entry.
pub const KNOWN_ACCESSOR: u32 = u32::MAX - 1;
/// What an empty id reads as.
pub const NONE_ID: u32 = u32::MAX;
