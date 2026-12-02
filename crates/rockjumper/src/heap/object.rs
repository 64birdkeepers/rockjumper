// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Objects, a shape, a run of values, and whatever exotic behavior the object has.
//!
//! Named properties live in a layout shared with objects of their kind, indexed ones in
//! [`Elements`], dense until a program writes far past the end or gives an element attributes.
//! [`Value::EMPTY`] is the hole of `[1, , 3]`, a value no program sees.

use std::ptr::NonNull;

use rockjumper_jit::layout as contract;
const _: () = assert!(
    ObjectData::PROMISE_TAG == contract::DATA_PROMISE,
    "compiled code relies on the contract's `DATA_PROMISE`"
);

use crate::host::class::HostClass;
use crate::value::Value;

use super::arena::Id;
use super::shape::{Attributes, ShapeId};
use super::string::StringId;
use super::values::Values;

/// A handle to an object.
pub type ObjectId = Id<Object>;

/// A handle to a symbol.
pub type SymbolId = Id<Symbol>;

/// A handle to a function's state. The state itself lives with the interpreter.
pub(crate) type FunctionId = Id<crate::function::FunctionState>;

/// A symbol, an identity, and a description that is only ever shown to a person.
#[derive(Debug)]
#[non_exhaustive]
pub struct Symbol {
    /// What `Symbol.prototype.description` returns, or `None` for `Symbol()`.
    pub description: Option<StringId>,
    /// Whether this is one of the well-known symbols, which changes only how it is printed.
    pub(crate) well_known: bool,
    /// Whether this is the identity behind a private name.
    pub private: bool,
    /// Whether it came from `Symbol.for`, and so may not be used as a `WeakMap` key.
    pub registered: bool,
}

/// A property name.
///
/// An array index is its own case, as the specification's canonical numeric strings are.
/// `repr(u32)`, the kind first and the id next ([`PropertyKey::word`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u32)]
pub enum PropertyKey {
    /// `0` through `2^32 - 2`. `2^32 - 1` is *not* an array index and arrives as a name.
    Index(u32),
    /// Any other string key, interned so that comparing two is comparing two `u32`s.
    Name(StringId),
    /// A symbol key, which never appears in `for…in` or `Object.keys`.
    Symbol(SymbolId),
    /// A private name, `#x`, a symbol underneath that no enumeration or proxy sees.
    Private(SymbolId),
}

impl PropertyKey {
    /// The largest [`PropertyKey::Index`], since `2^32 - 1` is a name, not an index.
    pub const MAX_INDEX: u32 = u32::MAX - 1;

    /// The name as one word, the id with its kind above it.
    ///
    /// The shared table's key, so a constant name folds its side of the hash at compile time.
    #[inline]
    #[must_use]
    pub fn word(self) -> u64 {
        match self {
            Self::Index(index) => u64::from(index),
            Self::Name(id) => u64::from(id.raw()) | rockjumper_jit::layout::KNOWN_NAME_KIND,
            Self::Symbol(id) => u64::from(id.raw()) | rockjumper_jit::layout::KNOWN_SYMBOL_KIND,
            Self::Private(id) => u64::from(id.raw()) | (3 << 32),
        }
    }

    /// Whether this is an array index.
    #[inline]
    #[must_use]
    pub const fn is_index(self) -> bool {
        matches!(self, Self::Index(_))
    }

    /// Whether this is a symbol.
    #[inline]
    #[must_use]
    pub const fn is_symbol(self) -> bool {
        matches!(self, Self::Symbol(_))
    }

    /// Whether this is a private name, which no enumeration may ever report.
    #[inline]
    #[must_use]
    pub(crate) const fn is_private(self) -> bool {
        matches!(self, Self::Private(_))
    }
}

/// One element of a sparse array, a value or an accessor pair, and its attributes.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SparseElement {
    /// The value, or the getter when this is an accessor.
    pub value: Value,
    /// The setter, when this is an accessor. [`Value::EMPTY`] otherwise.
    pub setter: Value,
    /// What the element is allowed to do.
    pub attributes: Attributes,
}

/// A sparse array's elements by index, sorted when enumerated.
pub(crate) type SparseMap = rustc_hash::FxHashMap<u32, SparseElement>;

/// The indexed properties of an object, one word pointing just past a header.
///
/// None, a dense run with [`Value::EMPTY`] holes, or a sparse map, told apart by the header that
/// generated code reads ([`contract::ELEMENTS_LENGTH`], [`contract::ELEMENTS_CAPACITY`]).
#[repr(C)]
#[cfg_attr(target_pointer_width = "32", repr(align(8)))]
pub struct Elements {
    /// The first element, one value past the header.
    pointer: NonNull<Value>,
}

/// The header of every object without elements.
static NO_ELEMENTS: u64 = (contract::ELEMENTS_NOT_DENSE as u64) << 32;

/// A sparse map behind its header, which says what it is.
#[repr(C)]
struct SparseCell {
    header: u64,
    map: SparseMap,
}

/// The elements, borrowed as what they are.
#[derive(Debug)]
#[non_exhaustive]
pub enum ElementsRef<'a> {
    None,
    Dense(&'a [Value]),
    /// A double run's words, each a double's bits, [`HOLE_NAN`] for a hole.
    Doubles(&'a [u64]),
    Sparse(&'a SparseMap),
}

/// The elements borrowed to write in place, a dense run's length fixed.
#[derive(Debug)]
#[non_exhaustive]
pub(crate) enum ElementsMut<'a> {
    None,
    Dense(&'a mut [Value]),
    Doubles,
    Sparse(&'a mut SparseMap),
}

/// A hole in a double run ([`contract::HOLE_NAN`]).
pub(crate) const HOLE_NAN: u64 = contract::HOLE_NAN;

/// A double run's word as a value, integers as integers, a hole empty.
#[inline]
pub(crate) fn double_value(word: u64) -> Value {
    if word == HOLE_NAN {
        Value::EMPTY
    } else {
        Value::number(f64::from_bits(word))
    }
}

/// A value as a double run holds it, NaNs canonical, the hole empty.
#[inline]
pub(crate) fn double_word(value: Value) -> u64 {
    if value.is_empty() {
        return HOLE_NAN;
    }
    debug_assert!(value.is_number(), "a double run holds numbers");
    let number = value.as_number();
    if number.is_nan() {
        contract::CANONICAL_NAN
    } else {
        number.to_bits()
    }
}

/// Sets [`Config::raw_doubles`] for the whole process.
///
/// [`Config::raw_doubles`]: crate::host::Config::raw_doubles
pub(crate) fn set_raw_doubles(on: bool) {
    contract::set_raw_doubles(on);
}

#[inline]
pub(crate) fn raw_doubles() -> bool {
    contract::raw_doubles()
}

/// [`Config::compact_records`], for the whole process.
///
/// [`Config::compact_records`]: crate::host::Config::compact_records
static COMPACT_RECORDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Says whether the objects that stay ordinary are made in compact records from here on.
pub(crate) fn set_compact_records(on: bool) {
    COMPACT_RECORDS.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn compact_records() -> bool {
    COMPACT_RECORDS.load(std::sync::atomic::Ordering::Relaxed)
}

/// [`Config::cow_literals`], for the whole process.
///
/// [`Config::cow_literals`]: crate::host::Config::cow_literals
static COW_LITERALS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says whether a literal's arrays may share one run from here on.
pub(crate) fn set_cow_literals(on: bool) {
    COW_LITERALS.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn cow_literals() -> bool {
    COW_LITERALS.load(std::sync::atomic::Ordering::Relaxed)
}

impl Elements {
    /// No elements at all.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub const NONE: Self = Self {
        // SAFETY: one word past the static header, the end of its allocation, aligned for a value,
        // where nothing is ever read but the header before it.
        pointer: unsafe {
            NonNull::new_unchecked((&raw const NO_ELEMENTS).cast_mut().add(1).cast::<Value>())
        },
    };

    /// Where [`Elements::NONE`]'s word points, which a concurrent marking compares against.
    #[must_use]
    pub(crate) fn address(&self) -> usize {
        self.pointer.as_ptr() as usize
    }

    /// The word a fresh object's elements hold, for generated code writing whole records.
    #[must_use]
    pub fn word(&self) -> u64 {
        self.pointer.as_ptr() as u64
    }

    /// The header word, length in the low half, capacity or kind in the high half.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn header(&self) -> u64 {
        // SAFETY: the pointer is always one word past a header, the static one, a sparse cell's or
        // a run vector's first value.
        unsafe { self.pointer.as_ptr().cast::<u64>().sub(1).read() }
    }

    /// The header's high half, a run's capacity or the other kinds' marks.
    #[inline]
    fn capacity_word(&self) -> u32 {
        (self.header() >> 32) as u32
    }

    /// A run's length, holes counted, the low half of the header.
    #[inline]
    fn length(&self) -> usize {
        (self.header() as u32) as usize
    }

    /// The header of a run of `length` values with room for `capacity`.
    fn run_header(length: usize, capacity: usize) -> Value {
        // The capacity must stay below the kind's lowest bit, `ELEMENTS_SHARED`.
        debug_assert!(
            capacity < contract::ELEMENTS_SHARED as usize,
            "a run's capacity reaches the kind's bits"
        );
        Value::from_bits(length as u64 | (capacity as u64) << 32)
    }

    /// Whether this is a WebAssembly aggregate's run (`Elements::raw_for`).
    #[inline]
    #[must_use]
    pub(crate) fn is_raw(&self) -> bool {
        self.capacity_word() & contract::ELEMENTS_RAW != 0
    }

    /// What the collector reads of the elements, values or aggregate references.
    #[inline]
    pub(crate) fn traced(&self) -> ElementsRef<'_> {
        if self.is_raw() {
            // SAFETY: an aggregate's run holds `length` initialized references at its head.
            return ElementsRef::Dense(unsafe {
                std::slice::from_raw_parts(self.pointer.as_ptr(), self.length())
            });
        }
        self.view()
    }

    /// A dense run of `values` with room for `capacity`, in the runs' cage `place` finds.
    fn dense_for(place: *const u8, values: &[Value], capacity: usize) -> Self {
        let capacity = capacity.max(values.len());
        assert!(
            capacity < contract::ELEMENTS_SHARED as usize,
            "a run's capacity reaches the kind's bits"
        );
        // SAFETY: the runs the object's cage names, borrowed for this allocation alone.
        let runs = unsafe { super::runs::runs_of(place).as_mut() };
        let pointer = runs.alloc(Self::run_header(values.len(), capacity).bits());
        // SAFETY: a fresh run with room for `capacity >= values.len()`, which cannot overlap them.
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), pointer.as_ptr(), values.len()) };
        Self { pointer }
    }

    /// A run of exactly `values`, written in place.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn dense_from(place: *const u8, values: impl ExactSizeIterator<Item = Value>) -> Self {
        let length = values.len();
        assert!(
            length < contract::ELEMENTS_SHARED as usize,
            "a run's capacity reaches the kind's bits"
        );
        // SAFETY: the runs the object's cage names, borrowed for this allocation alone.
        let runs = unsafe { super::runs::runs_of(place).as_mut() };
        let pointer = runs.alloc(Self::run_header(length, length).bits());
        let mut written = 0;
        for value in values.take(length) {
            // SAFETY: a fresh run with room for `length` values, and `written < length`.
            unsafe { pointer.as_ptr().add(written).write(value) };
            written += 1;
        }
        assert_eq!(
            written, length,
            "an iterator yielded fewer values than it said it would"
        );
        Self { pointer }
    }

    /// A run of `length` holes, written in place.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn holes_for(place: *const u8, length: usize) -> Self {
        assert!(
            length < contract::ELEMENTS_SHARED as usize,
            "a run's capacity reaches the kind's bits"
        );
        // SAFETY: the runs the object's cage names, borrowed for this allocation alone.
        let runs = unsafe { super::runs::runs_of(place).as_mut() };
        let pointer = runs.alloc(Self::run_header(length, length).bits());
        for at in 0..length {
            // SAFETY: a fresh run with room for `length` values, each written before any is read.
            unsafe { pointer.as_ptr().add(at).write(Value::EMPTY) };
        }
        Self { pointer }
    }

    /// A sparse map, taking it.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub fn sparse(map: SparseMap) -> Self {
        let header = (u64::from(contract::ELEMENTS_NOT_DENSE | contract::ELEMENTS_SPARSE)) << 32;
        // Projected from the box's own pointer, so the header before the map may be read.
        let cell = Box::into_raw(Box::new(SparseCell { header, map }));
        Self {
            // SAFETY: a fresh, live allocation. The projection reads nothing.
            pointer: unsafe { NonNull::new_unchecked(&raw mut (*cell).map).cast() },
        }
    }

    /// Where the elements' first value is, for the collector to mark a run by.
    #[inline]
    #[must_use]
    pub(crate) fn first_value(&self) -> *const Value {
        self.pointer.as_ptr()
    }

    /// Whether there is a dense run.
    #[inline]
    #[must_use]
    pub(crate) fn is_dense(&self) -> bool {
        self.capacity_word() & contract::ELEMENTS_NOT_DENSE == 0
    }

    /// Whether the elements are a sparse map.
    #[inline]
    #[must_use]
    pub(crate) fn is_sparse(&self) -> bool {
        self.capacity_word() & contract::ELEMENTS_SPARSE != 0
    }

    /// Whether there are no elements of either kind.
    #[inline]
    #[must_use]
    pub fn is_none(&self) -> bool {
        !self.is_dense() && !self.is_sparse()
    }

    /// A dense run's room, holes and all.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        if self.is_dense() {
            (self.capacity_word() & !(contract::ELEMENTS_DOUBLE | contract::ELEMENTS_SHARED))
                as usize
        } else {
            0
        }
    }

    /// Whether this is a dense run other arrays share ([`contract::ELEMENTS_SHARED`]).
    #[inline]
    #[must_use]
    pub(crate) fn is_shared(&self) -> bool {
        self.capacity_word() & (contract::ELEMENTS_NOT_DENSE | contract::ELEMENTS_SHARED)
            == contract::ELEMENTS_SHARED
    }

    /// A run every array of a literal shares, marked shared, a copy of `values`.
    ///
    /// An append grows into a run of its own.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn shared_for(place: *const u8, values: &[Value]) -> Self {
        let made = Self::dense_for(place, values, values.len());
        let header = made.header() | u64::from(contract::ELEMENTS_SHARED) << 32;
        // SAFETY: the fresh run's header, the word before its first value.
        unsafe { made.pointer.as_ptr().cast::<u64>().sub(1).write(header) };
        made
    }

    /// A shared run made this array's own before it is written.
    #[cold]
    fn unshare_run(&mut self) {
        let length = self.length();
        let double = u64::from(self.capacity_word() & contract::ELEMENTS_DOUBLE) << 32;
        // SAFETY: the runs the object's cage names, borrowed for this allocation alone.
        let runs = unsafe { super::runs::runs_of(std::ptr::from_ref(self).cast()).as_mut() };
        let pointer = runs.alloc(Self::run_header(length, length).bits() | double);
        // SAFETY: two runs of `length` words each, the fresh one overlapping nothing.
        unsafe { std::ptr::copy_nonoverlapping(self.pointer.as_ptr(), pointer.as_ptr(), length) };
        self.pointer = pointer;
    }

    /// A descriptor of the shared run at `word`, for the next array of a literal.
    ///
    /// # Safety
    /// `word` is the word of a shared run no sweep has freed since it was taken.
    pub(crate) unsafe fn shared_at(word: u64) -> Self {
        let pointer = NonNull::new(word as *mut Value).expect("a shared run's word is no null");
        let made = Self { pointer };
        debug_assert!(made.is_shared(), "only a shared run is held twice");
        made
    }

    /// [`Elements::unshare_run`] where the run is shared, what every write of a run asks first.
    #[inline]
    fn unshare(&mut self) {
        if self.is_shared() {
            self.unshare_run();
        }
    }

    /// Whether this is a dense run of doubles' own bits ([`contract::ELEMENTS_DOUBLE`]).
    #[inline]
    #[must_use]
    pub(crate) fn is_double(&self) -> bool {
        self.capacity_word() & (contract::ELEMENTS_NOT_DENSE | contract::ELEMENTS_DOUBLE)
            == contract::ELEMENTS_DOUBLE
    }

    /// What the elements are.
    #[inline]
    #[must_use]
    pub fn view(&self) -> ElementsRef<'_> {
        if let Some(values) = self.dense_values() {
            ElementsRef::Dense(values)
        } else if self.is_double() {
            // SAFETY: a dense descriptor owns `length` initialized words at `pointer`.
            ElementsRef::Doubles(unsafe {
                std::slice::from_raw_parts(self.pointer.as_ptr().cast::<u64>(), self.length())
            })
        } else if self.is_sparse() {
            // SAFETY: a sparse descriptor's pointer is the map inside the cell `Elements::sparse`
            // leaked, owned by this descriptor and borrowed here for as long as it is.
            ElementsRef::Sparse(unsafe { self.pointer.cast::<SparseMap>().as_ref() })
        } else {
            ElementsRef::None
        }
    }

    /// The elements to write in place, a shared run made this array's own first.
    #[inline]
    pub(crate) fn view_mut(&mut self) -> ElementsMut<'_> {
        self.unshare();
        if self.is_double() {
            ElementsMut::Doubles
        } else if self.is_dense() {
            let length = self.length();
            // SAFETY: a dense descriptor owns `length` initialized values at `pointer`, borrowed
            // exclusively for as long as `self` is.
            ElementsMut::Dense(unsafe {
                std::slice::from_raw_parts_mut(self.pointer.as_ptr(), length)
            })
        } else if self.is_sparse() {
            // SAFETY: as in `view`, exclusively.
            ElementsMut::Sparse(unsafe { self.pointer.cast::<SparseMap>().as_mut() })
        } else {
            ElementsMut::None
        }
    }

    /// The dense run, if there is one.
    #[inline]
    #[must_use]
    pub(crate) fn dense_values(&self) -> Option<&[Value]> {
        // SAFETY: a dense descriptor owns `length` initialized values at `pointer`. A double run's
        // words are no values, `view` hands them out as what they are.
        (self.is_dense() && !self.is_double())
            .then(|| unsafe { std::slice::from_raw_parts(self.pointer.as_ptr(), self.length()) })
    }

    /// The sparse map, to change, if that is what the elements are.
    #[inline]
    pub(crate) fn sparse_mut(&mut self) -> Option<&mut SparseMap> {
        match self.view_mut() {
            ElementsMut::Sparse(map) => Some(map),
            _ => None,
        }
    }

    /// The dense run's cells, to write in place, if there is a run.
    #[inline]
    fn cells(&mut self) -> Option<&mut [Value]> {
        match self.view_mut() {
            ElementsMut::Dense(values) => Some(values),
            _ => None,
        }
    }

    /// Appends to a dense run with room, without reallocating, `false` otherwise.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn push_within_capacity(&mut self, value: Value) -> bool {
        let (length, capacity) = (self.length(), self.capacity());
        if !self.is_dense() || length == capacity {
            return false;
        }
        let double = self.is_double();
        let value = if double {
            Value::from_bits(double_word(value))
        } else {
            value
        };
        // SAFETY: a dense run with `length < capacity` owns the uninitialized cell at `length`, and
        // its header is the word before its first value.
        unsafe {
            self.pointer.as_ptr().add(length).write(value);
            self.pointer
                .as_ptr()
                .sub(1)
                .write(Self::run_header(length + 1, capacity));
        }
        if double {
            self.mark_double(true);
        }
        true
    }

    /// The dense run, for a length change, asked only by [`Object`].
    #[inline]
    fn run(&mut self) -> Option<Run<'_>> {
        self.unshare();
        self.is_dense().then_some(Run { elements: self })
    }

    /// How many elements there are, counting holes in the dense case.
    #[must_use]
    pub fn len(&self) -> u32 {
        match self.view() {
            ElementsRef::None => 0,
            ElementsRef::Dense(values) => values.len() as u32,
            ElementsRef::Doubles(words) => words.len() as u32,
            ElementsRef::Sparse(map) => map.len() as u32,
        }
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The value at an index, or `None` if there is a hole or nothing there.
    ///
    /// An accessor answers `None` too, for the caller's slow way.
    #[inline]
    #[must_use]
    pub fn get(&self, index: u32) -> Option<Value> {
        match self.view() {
            ElementsRef::None => None,
            ElementsRef::Dense(values) => match values.get(index as usize) {
                Some(&value) if !value.is_empty() => Some(value),
                _ => None,
            },
            ElementsRef::Doubles(words) => words
                .get(index as usize)
                .filter(|&&word| word != HOLE_NAN)
                .map(|&word| double_value(word)),
            ElementsRef::Sparse(map) => match map.get(&index) {
                Some(element) if !element.attributes.is_accessor() => Some(element.value),
                _ => None,
            },
        }
    }

    /// Every index that holds something, in ascending order.
    #[must_use]
    pub fn indices(&self) -> Vec<u32> {
        match self.view() {
            ElementsRef::None => Vec::new(),
            ElementsRef::Dense(values) => (0..values.len() as u32)
                .filter(|&i| !values[i as usize].is_empty())
                .collect(),
            ElementsRef::Doubles(words) => (0..words.len() as u32)
                .filter(|&i| words[i as usize] != HOLE_NAN)
                .collect(),
            ElementsRef::Sparse(map) => {
                let mut indices: Vec<u32> = map.keys().copied().collect();
                indices.sort_unstable();
                indices
            }
        }
    }

    /// Makes the run's words doubles' bits in place, its header saying so.
    fn make_doubles(&mut self) {
        debug_assert!(
            self.is_dense() && !self.is_double(),
            "only a run of values becomes a double one"
        );
        self.unshare();
        let length = self.length();
        // SAFETY: a dense run of `length` initialized words, borrowed exclusively through `self`.
        let words =
            unsafe { std::slice::from_raw_parts_mut(self.pointer.as_ptr().cast::<u64>(), length) };
        // A double run holds only numbers and holes, the hole its NaN, chosen without branching.
        let empty = Value::EMPTY.bits();
        for word in words {
            let bits = *word;
            debug_assert!(
                bits == empty || Value::from_bits(bits).is_number(),
                "a double run holds numbers"
            );
            let integer = f64::from(bits as u32 as i32).to_bits();
            let number = if bits & contract::TAG_MASK == contract::TAG_INT {
                integer
            } else {
                bits
            };
            *word = if bits == empty { HOLE_NAN } else { number };
        }
        self.mark_double(true);
    }

    /// Makes the run's words values again in place, needing no card.
    fn make_values(&mut self) {
        debug_assert!(self.is_double(), "only a double run becomes one of values");
        self.unshare();
        let length = self.length();
        // SAFETY: as in `make_doubles`.
        let words =
            unsafe { std::slice::from_raw_parts_mut(self.pointer.as_ptr().cast::<u64>(), length) };
        for word in words {
            *word = double_value(*word).bits();
        }
        self.mark_double(false);
    }

    /// Sets or clears [`contract::ELEMENTS_DOUBLE`] in a run's header.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn mark_double(&mut self, double: bool) {
        self.unshare();
        let header = self.header();
        let bit = u64::from(contract::ELEMENTS_DOUBLE) << 32;
        let header = if double { header | bit } else { header & !bit };
        // SAFETY: the run's header, the word before its first value.
        unsafe { self.pointer.as_ptr().cast::<u64>().sub(1).write(header) };
    }

    /// Whether the run has a present element at `index`, `Some(false)` for a hole.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn present(&self, index: usize) -> Option<bool> {
        if !self.is_dense() || index >= self.length() {
            return None;
        }
        // SAFETY: inside the run's initialized words.
        let word = unsafe { self.pointer.as_ptr().cast::<u64>().add(index).read() };
        Some(if self.is_double() {
            word != HOLE_NAN
        } else {
            word != Value::EMPTY.bits()
        })
    }

    /// Writes the run's cell at `index`, inside it, as the run holds a value.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn put(&mut self, index: usize, value: Value) {
        debug_assert!(
            self.is_dense() && index < self.length(),
            "a cell inside the run"
        );
        self.unshare();
        let word = if self.is_double() {
            double_word(value)
        } else {
            value.bits()
        };
        // SAFETY: inside the run's initialized words, borrowed exclusively through `self`.
        unsafe { self.pointer.as_ptr().cast::<u64>().add(index).write(word) };
    }

    /// Turns a dense run into a map, for attributes or a far write.
    pub(crate) fn make_sparse(&mut self) {
        if self.is_sparse() {
            return;
        }
        let dense = match self.view() {
            ElementsRef::Dense(values) => values.to_vec(),
            ElementsRef::Doubles(words) => words.iter().map(|&word| double_value(word)).collect(),
            ElementsRef::None | ElementsRef::Sparse(_) => Vec::new(),
        };
        let mut map = SparseMap::default();
        for (index, value) in dense.into_iter().enumerate() {
            if value.is_empty() {
                continue;
            }
            let element = SparseElement {
                value,
                setter: Value::EMPTY,
                attributes: Attributes::DEFAULT,
            };
            map.insert(index as u32, element);
        }
        *self = Self::sparse(map);
    }

    /// How much memory the elements occupy.
    #[must_use]
    pub fn memory(&self) -> usize {
        match self.view() {
            ElementsRef::None => 0,
            ElementsRef::Dense(_) | ElementsRef::Doubles(_) => {
                (self.capacity() + 1) * size_of::<Value>()
            }
            ElementsRef::Sparse(map) => {
                map.len() * (size_of::<SparseElement>() + size_of::<u32>() + 32)
            }
        }
    }
}

/// A dense run belongs to the collector, so only a sparse map is dropped here.
impl Drop for Elements {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn drop(&mut self) {
        if self.is_sparse() {
            // SAFETY: the cell `Elements::sparse` leaked, whose map the pointer is, reclaimed once.
            drop(unsafe {
                Box::from_raw(
                    self.pointer
                        .as_ptr()
                        .cast::<u64>()
                        .sub(1)
                        .cast::<SparseCell>(),
                )
            });
        }
    }
}

impl Default for Elements {
    fn default() -> Self {
        Self::NONE
    }
}

impl std::fmt::Debug for Elements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.view().fmt(f)
    }
}

/// How long a run must be before `shift` trims its front ([`Run::trim_front`]).
const TRIM_FROM: usize = contract::TRIM_FROM as usize;

/// A dense run borrowed to change its length, in place while it has room.
///
/// Otherwise copied into a fresh run, the old one left to the collector.
struct Run<'a> {
    elements: &'a mut Elements,
}

impl Run<'_> {
    fn len(&self) -> usize {
        self.elements.length()
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn capacity(&self) -> usize {
        self.elements.capacity()
    }
    /// A value as this run holds it, a double run's word for a double run.
    fn word(&self, value: Value) -> Value {
        if self.elements.is_double() {
            Value::from_bits(double_word(value))
        } else {
            value
        }
    }
    /// A word of this run as a value.
    fn value(&self, word: Value) -> Value {
        if self.elements.is_double() {
            double_value(word.bits())
        } else {
            word
        }
    }
    /// Writes the value at `index`, inside the run, as the run holds it.
    fn set(&mut self, index: usize, value: Value) {
        let word = self.word(value);
        self.values()[index] = word;
    }
    fn values(&mut self) -> &mut [Value] {
        let length = self.len();
        // SAFETY: a dense run of `length` initialized values, borrowed exclusively through `self`.
        unsafe { std::slice::from_raw_parts_mut(self.elements.pointer.as_ptr(), length) }
    }
    /// Says the run holds `length` values, every one of them written.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_len(&mut self, length: usize) {
        debug_assert!(
            length <= self.capacity(),
            "the elements fit the run's capacity"
        );
        let double = self.elements.is_double();
        let header = Elements::run_header(length, self.capacity());
        // SAFETY: the run's header, the word before its first value.
        unsafe { self.elements.pointer.as_ptr().sub(1).write(header) };
        if double {
            self.elements.mark_double(true);
        }
    }
    /// Room for `needed` values, growing geometrically and by at least [`GROWN_ROOM`].
    fn ensure(&mut self, needed: usize) {
        let capacity = self.capacity();
        if needed <= capacity {
            return;
        }
        let length = self.len();
        // Never past [`MAX_DENSE`] unless asked, and never short of what was asked, every caller
        // writing `needed` values after. The capacity stays below the kind's bits (`dense_for`).
        let wanted = needed
            .max(capacity * 2)
            .max(capacity + GROWN_ROOM)
            .min((MAX_DENSE as usize).max(needed));
        // SAFETY: the run's own values, read before the descriptor moves to the copy.
        let old = unsafe { std::slice::from_raw_parts(self.elements.pointer.as_ptr(), length) };
        let double = self.elements.is_double();
        let grown = Elements::dense_for(std::ptr::from_ref(self.elements).cast(), old, wanted);
        // The new run is this descriptor's from here on. The one it came in never drops.
        let pointer = std::mem::ManuallyDrop::new(grown).pointer;
        self.elements.pointer = pointer;
        if double {
            self.elements.mark_double(true);
        }
    }
    fn last(&mut self) -> Option<Value> {
        let last = self.values().last().copied()?;
        Some(self.value(last))
    }
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn push(&mut self, value: Value) {
        let value = self.word(value);
        let length = self.len();
        self.ensure(length + 1);
        // SAFETY: room for one more, just made sure of.
        unsafe { self.elements.pointer.as_ptr().add(length).write(value) };
        self.set_len(length + 1);
    }
    fn pop(&mut self) -> Option<Value> {
        let length = self.len();
        let last = self.values().last().copied()?;
        self.set_len(length - 1);
        Some(self.value(last))
    }
    /// Takes the first value off by moving the run's start.
    ///
    /// The caller has asked [`Run::trims`].
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn trim_front(&mut self) -> Value {
        let (length, capacity) = (self.len(), self.capacity());
        debug_assert!(
            length > 0 && capacity >= length,
            "a run with a first value to take"
        );
        let double = self.elements.is_double();
        let pointer = self.elements.pointer.as_ptr();
        // SAFETY: a run of `length > 0` readable values in the runs' cage, its header the word
        // before the first. The old header becomes an empty one-granule cell, and the first
        // value's word the new header, one word before the new first value.
        let first = unsafe {
            let first = pointer.read();
            pointer.sub(1).write(Elements::run_header(0, 0));
            pointer.write(Elements::run_header(length - 1, capacity - 1));
            self.elements.pointer = NonNull::new_unchecked(pointer.add(1));
            first
        };
        if double {
            self.elements.mark_double(true);
        }
        self.value(first)
    }
    /// Whether [`Run::trim_front`] may take the first value off.
    fn trims(&self, place: *const u8) -> bool {
        if self.len() < TRIM_FROM {
            return false;
        }
        // SAFETY: the runs the object's cage names, read for this question alone.
        let runs = unsafe { super::runs::runs_of(place).as_ref() };
        runs.holds(self.elements.pointer.as_ptr()) && runs.trims()
    }
    fn remove(&mut self, index: usize) -> Value {
        let length = self.len();
        let values = self.values();
        let taken = values[index];
        values.copy_within(index + 1.., index);
        self.set_len(length - 1);
        self.value(taken)
    }
    fn reserve(&mut self, extra: usize) {
        self.ensure(self.len() + extra);
    }
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn resize(&mut self, length: usize, value: Value) {
        let value = self.word(value);
        let old = self.len();
        if length > old {
            self.ensure(length);
            for at in old..length {
                // SAFETY: inside the room just made sure of.
                unsafe { self.elements.pointer.as_ptr().add(at).write(value) };
            }
        }
        self.set_len(length);
    }
    fn truncate(&mut self, length: usize) {
        if length < self.len() {
            self.set_len(length);
        }
    }
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn extend_from_slice(&mut self, more: &[Value]) {
        let words: Vec<Value>;
        let more = if self.elements.is_double() {
            words = more.iter().map(|&value| self.word(value)).collect();
            &*words
        } else {
            more
        };
        let length = self.len();
        self.ensure(length + more.len());
        // SAFETY: room for `more` past the run's end, which a fresh or larger run cannot overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                more.as_ptr(),
                self.elements.pointer.as_ptr().add(length),
                more.len(),
            );
        };
        self.set_len(length + more.len());
    }
    /// Replaces the values in `range` by `incoming`, answering the ones taken out.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn splice(&mut self, range: std::ops::Range<usize>, incoming: &[Value]) -> Taken {
        let length = self.len();
        // Copied as a block, a value at a time, with a test of the run's kind each, was most of a
        // `splice(0, 16)`, as hashes take their blocks off the front of a buffer.
        let mut removed = Taken::from_slice(&self.values()[range.clone()]);
        if self.elements.is_double() {
            for word in &mut removed {
                *word = double_value(word.bits());
            }
        }
        let grown = length - removed.len() + incoming.len();
        self.ensure(grown);
        // SAFETY: the run has room for `grown`. The tail moves within it, then `incoming` is
        // written over the gap it left, every value up to `grown` written before the length says
        // so.
        unsafe {
            let base = self.elements.pointer.as_ptr();
            std::ptr::copy(
                base.add(range.end),
                base.add(range.start + incoming.len()),
                length - range.end,
            );
            for (at, &value) in incoming.iter().enumerate() {
                base.add(range.start + at).write(self.word(value));
            }
        }
        self.set_len(grown);
        removed
    }
}

impl std::ops::Index<usize> for Run<'_> {
    type Output = Value;
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn index(&self, index: usize) -> &Value {
        assert!(index < self.len(), "an element past the run's end");
        debug_assert!(
            !self.elements.is_double(),
            "a double run's word is no value: `Run::value`"
        );
        // SAFETY: inside the run's initialized values.
        unsafe { &*self.elements.pointer.as_ptr().add(index) }
    }
}

impl std::ops::IndexMut<usize> for Run<'_> {
    fn index_mut(&mut self, index: usize) -> &mut Value {
        debug_assert!(
            !self.elements.is_double(),
            "a double run's word is written by `Run::set`"
        );
        &mut self.values()[index]
    }
}

/// The values a [`Object::dense_splice`] takes out, on the stack up to sixteen.
pub(crate) type Taken = smallvec::SmallVec<[Value; 16]>;

/// How far past a dense run's end a write may land before going sparse.
pub(crate) const DENSE_GAP_LIMIT: u32 = 1024;

/// The most elements a dense run may hold, a quarter of the cage in values.
///
/// Its capacity must fit the header's bits below [`contract::ELEMENTS_SHARED`], a gigabyte of
/// values in a cage of four. Past it the elements are a map.
pub(crate) const MAX_DENSE: u32 = {
    let room = super::cage::CAGE / size_of::<Value>() / 4;
    let bits = (contract::ELEMENTS_SHARED - 1) as usize;
    (if room < bits { room } else { bits }) as u32
};

/// [`MAX_DENSE`] must stay below the header's kind bits ([`Elements::run_header`]).
const _: () = assert!(
    MAX_DENSE < contract::ELEMENTS_SHARED,
    "a dense run's capacity must stay below the kind's bits"
);

/// The longest a length presizes a run to.
///
/// A length is not storage, so `new Array(4294967295)` allocates nothing.
pub(crate) const MAX_PRESIZE: u32 = 32 << 20;

/// A run grows to this many elements unchecked.
const UNCHECKED_RUN: usize = 5000;

/// The words a number dictionary takes for `count` elements.
#[must_use]
pub(crate) fn dictionary_words(count: usize) -> usize {
    (count + count / 2).next_power_of_two().max(4) * 3
}

/// What an object *is*, beyond its properties.
///
/// The specification calls these internal slots. Most objects have none of them, so the variants
/// that carry anything carry a handle or a value rather than a struct.
#[derive(Debug)]
#[repr(u32)]
#[non_exhaustive]
pub enum ObjectData {
    /// An ordinary object, or a host object with its class in the data word.
    Ordinary {
        /// The host class, or none.
        class: HostClass,
        /// The host's word, or a compact record's spilled run ([`Object::data`]).
        word: u64,
    } = ObjectData::ORDINARY_TAG,
    /// An array, whose `length` is not a property but a slot with its own rules.
    Array {
        /// What `length` reports, beyond the largest index for a sparse array.
        length: u32,
    } = ObjectData::ARRAY_TAG,
    /// A function of any kind, its body, the rest of its state and its scope.
    ///
    /// The body sits beside the tag, so a call checks it in one load and compare.
    Function {
        code: crate::function::CodeId,
        state: FunctionId,
        scope: super::scope::ScopeId,
    } = ObjectData::FUNCTION_TAG,
    /// `new Number(1)`, `Object("x")`, and the rest of the wrappers. Holds the primitive.
    Primitive(Value) = ObjectData::PRIMITIVE_TAG,
    /// A `Date`, the milliseconds since the epoch or `NaN`, a slot of its own.
    Date(f64) = ObjectData::DATE_TAG,
    /// An error, whose only special behavior is how it is printed.
    Error = ObjectData::ERROR_TAG,
    /// An `arguments` object, a mapped one in step with its frame.
    Arguments {
        /// The side-table entry holding the parameter map, or `u32::MAX` when there is none.
        map: u32,
    } = ObjectData::ARGUMENTS_TAG,
    /// A namespace object for a module.
    Namespace = ObjectData::NAMESPACE_TAG,
    /// A standard library object with one more field, its index into the realm's side tables.
    Internal(u32) = ObjectData::INTERNAL_TAG,
    /// A promise, status, flags and reactions or result in the data word.
    Promise { flags: u32, word: u64 } = ObjectData::PROMISE_TAG,
    /// A generator, its progress in `flags` and its frame.
    Generator { flags: u32, frame: u64 } = ObjectData::GENERATOR_TAG,
    /// A `Map`, `Set`, `WeakMap` or `WeakSet`, its table a run.
    Table { kind: u32, table: u64 } = ObjectData::TABLE_TAG,
    /// An iterator over one, its state and its table.
    TableIterator { state: u32, table: u64 } = ObjectData::TABLE_ITERATOR_TAG,
    /// A regular expression, by its compiled pattern's index.
    RegExp(u32) = ObjectData::REGEXP_TAG,
    /// A host object whose internal methods are the host's, under a tag of its own.
    HostExotic {
        /// The host class, which is exotic.
        class: HostClass,
        /// The host's word.
        word: u64,
    } = ObjectData::HOST_EXOTIC_TAG,
    /// A proxy, target and handler, both [`ObjectId::NONE`] once revoked.
    Proxy {
        target: ObjectId,
        handler: ObjectId,
        flags: u32,
    } = ObjectData::PROXY_TAG,
}

impl ObjectData {
    /// Whether a name added or written on this kind is its layout's business alone.
    ///
    /// A `Map` or a `Set` keeps its entries in its table, never as properties, so a framework
    /// that tags its sets with fields of its own adds them as to any object.
    #[inline]
    #[must_use]
    pub(crate) fn names_in_layout(&self) -> bool {
        matches!(
            self,
            Self::Ordinary { .. } | Self::Array { .. } | Self::Table { .. }
        )
    }

    /// Whether this kind owns something outside the cage, a side-table slot or a death watch.
    #[inline]
    #[must_use]
    pub fn owns(&self) -> bool {
        match self {
            Self::Internal(_) => true,
            Self::Arguments { map } => *map != u32::MAX,
            Self::Ordinary { class, .. } | Self::HostExotic { class, .. } => class.notifies(),
            _ => false,
        }
    }

    /// Nothing special, and no host's, the data of every object the engine makes for itself.
    pub(crate) const ORDINARY: Self = Self::Ordinary {
        class: HostClass::NONE,
        word: 0,
    };

    /// Whether this kind is its tag and data word alone, fitting a compact record.
    #[must_use]
    pub(crate) fn fits_compact(&self) -> bool {
        matches!(
            self,
            Self::Ordinary {
                class: HostClass::NONE,
                word: 0
            } | Self::Array { .. }
                | Self::Error
                | Self::Arguments { .. }
                | Self::Namespace
                | Self::Internal(_)
        )
    }

    /// What this is, for the report that counts every object made.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ordinary { class, .. } => {
                if class.is_none() {
                    "ordinary"
                } else {
                    "host"
                }
            }
            Self::HostExotic { .. } => "host exotic",
            Self::Array { .. } => "array",
            Self::Function { .. } => "function",
            Self::Primitive { .. } => "primitive",
            Self::Date { .. } => "date",
            Self::Error { .. } => "error",
            Self::Arguments { .. } => "arguments",
            Self::Namespace { .. } => "namespace",
            Self::Internal { .. } => "internal",
            Self::Promise { .. } => "promise",
            Self::Generator { .. } => "generator",
            Self::Table { .. } => "collection",
            Self::TableIterator { .. } => "collection iterator",
            Self::RegExp(_) => "regexp",
            Self::Proxy { .. } => "proxy",
        }
    }

    /// A function of bytecode, its body, its state and the scope it closed over.
    #[must_use]
    pub const fn function(
        code: crate::function::CodeId,
        state: FunctionId,
        scope: super::scope::ScopeId,
    ) -> Self {
        Self::Function { code, state, scope }
    }

    /// A native or a bound function, with no bytecode body and no scope.
    #[must_use]
    pub(crate) const fn native_function(state: FunctionId) -> Self {
        Self::Function {
            code: crate::function::CodeId::NONE,
            state,
            scope: super::scope::ScopeId::NONE,
        }
    }

    /// Stable discriminant used by compiled checks, retaining the interpreter's tag width.
    pub(crate) const ORDINARY_TAG: u32 = 0;
    pub(crate) const ARRAY_TAG: u32 = 1;
    /// The discriminant of [`ObjectData::Function`], which generated code reads.
    pub(crate) const FUNCTION_TAG: u32 = 2;
    /// [`ObjectData::Primitive`], whose primitive a concurrent marking reads.
    pub(crate) const PRIMITIVE_TAG: u32 = 3;
    /// [`ObjectData::Date`], whose time value generated code reads.
    pub(crate) const DATE_TAG: u32 = 4;
    pub(crate) const ERROR_TAG: u32 = 5;
    pub(crate) const NAMESPACE_TAG: u32 = 7;
    /// [`ObjectData::Arguments`], whose run generated code reads where it is not a mapped one's.
    pub(crate) const ARGUMENTS_TAG: u32 = 6;
    /// [`ObjectData::Internal`], generated code reads a typed array's slot out of the data word.
    pub(crate) const INTERNAL_TAG: u32 = 8;
    /// [`ObjectData::Promise`], which generated code treats as any other object.
    pub(crate) const PROMISE_TAG: u32 = 9;
    /// [`ObjectData::Generator`], whose flags and frame generated code reads and writes.
    pub(crate) const GENERATOR_TAG: u32 = 10;
    /// [`ObjectData::Table`], whose table generated code may read.
    pub(crate) const TABLE_TAG: u32 = 11;
    /// [`ObjectData::TableIterator`].
    pub(crate) const TABLE_ITERATOR_TAG: u32 = 12;
    /// [`ObjectData::RegExp`].
    pub(crate) const REGEXP_TAG: u32 = 13;
    /// [`ObjectData::HostExotic`], whose names generated code leaves to the engine.
    pub(crate) const HOST_EXOTIC_TAG: u32 = 14;
    /// [`ObjectData::Proxy`], whose target and handler generated code reads.
    pub(crate) const PROXY_TAG: u32 = 15;
    /// A proxy's flags, its target was callable, and a constructor, when it was made.
    pub(crate) const PROXY_CALLABLE: u32 = 1;
    pub(crate) const PROXY_CONSTRUCTOR: u32 = 2;

    /// Whether the object can be called.
    #[inline]
    #[must_use]
    pub const fn is_callable(&self) -> bool {
        match self {
            Self::Function { .. } => true,
            // A proxy answers from what its target was when it was made.
            Self::Proxy { flags, .. } => *flags & Self::PROXY_CALLABLE != 0,
            _ => false,
        }
    }

    /// Whether the object is an array, and so has the exotic `length`.
    #[inline]
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array { .. })
    }
}

/// The values of an object's named properties, by slot.
///
/// As many in the record as its layout's capacity, the rest in a spilled run. `repr(C)`, since
/// generated code reads both at constant offsets.
#[derive(Debug)]
#[repr(C)]
pub struct Slots {
    /// The slots at and past the record's capacity, for an object that grew past it.
    spilled: Values,
    /// The record's own, as many as its layout's capacity.
    inline: [Value],
}

impl Slots {
    /// Lets go of the spilled run, leaving the inline values.
    pub(crate) fn release(&mut self) {
        self.spilled = Values::EMPTY;
    }

    /// How many values live in the record itself, its layout's capacity.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.inline.len()
    }

    /// The values in the record itself.
    #[inline(always)]
    pub(crate) fn inline_mut(&mut self) -> &mut [Value] {
        &mut self.inline
    }

    /// The record's own and the spilled values apart, for two tight loops.
    #[inline(always)]
    #[must_use]
    pub fn halves(&self) -> (&[Value], &[Value]) {
        (&self.inline, &self.spilled)
    }

    /// How many there is room for.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.inline.len() + self.spilled.len()
    }

    /// Whether there is room for none, never, since a record has inline slots.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The value at an index, or nothing where there is no room for one.
    #[inline]
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Value> {
        match self.inline.get(index) {
            Some(value) => Some(value),
            None => self.spilled.get(index - self.inline.len()),
        }
    }

    /// The same, to write through.
    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut Value> {
        let capacity = self.inline.len();
        if index < capacity {
            return self.inline.get_mut(index);
        }
        self.spilled.get_mut(index - capacity)
    }

    /// Makes room for `count` values, filling what it adds.
    ///
    /// Geometric, because a program that adds properties one at a time would otherwise copy the
    /// whole run for each of them.
    // Inlined for the early return, since most objects fit their record.
    #[inline]
    pub fn resize(&mut self, count: usize, filler: Value) {
        if count <= self.len() {
            return;
        }
        self.grow(count, filler);
    }

    /// The uncommon case, out of line so the caller is a compare and a branch.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, count: usize, filler: Value) {
        let wanted = (count - self.inline.len())
            .max(self.spilled.len() * 2)
            .max(4);
        // SAFETY: the runs the cage these slots' object is in names, borrowed for this alone.
        let runs = unsafe { super::runs::runs_of(std::ptr::from_ref(self).cast()).as_mut() };
        let mut grown = Values::filled(runs, wanted, filler);
        grown[..self.spilled.len()].copy_from_slice(&self.spilled);
        self.spilled = grown;
    }

    /// Replaces every value by `values` in place, the rest `undefined`.
    pub fn assign(&mut self, values: &[Value]) {
        self.resize(values.len(), Value::UNDEFINED);
        for at in 0..self.len() {
            self[at] = values.get(at).copied().unwrap_or(Value::UNDEFINED);
        }
    }

    /// Sets the first `count` values to `value`, an object literal's fields, as two fills.
    #[inline]
    pub(crate) fn fill_front(&mut self, count: usize, value: Value) {
        let inline = count.min(self.inline.len());
        self.inline[..inline].fill(value);
        if count > inline {
            self.spilled[..count - inline].fill(value);
        }
    }

    /// How many values the spilled run holds, none for most objects.
    #[inline]
    #[must_use]
    pub(crate) fn spilled_len(&self) -> usize {
        self.spilled.len()
    }

    /// Where the spilled run's first value is, for the collector.
    #[inline]
    #[must_use]
    pub(crate) fn spilled_values(&self) -> *const Value {
        self.spilled.pointer.as_ptr()
    }

    /// Every value there is room for, in order.
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.inline.iter().chain(self.spilled.iter())
    }

    /// How much memory the values occupy beyond the object itself.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.spilled.len() * size_of::<Value>()
    }
}

impl std::ops::Index<usize> for Slots {
    type Output = Value;

    #[inline]
    fn index(&self, index: usize) -> &Value {
        self.get(index).expect("a slot the shape said was there")
    }
}

impl std::ops::IndexMut<usize> for Slots {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Value {
        self.get_mut(index)
            .expect("a slot the shape said was there")
    }
}

impl<'a> IntoIterator for &'a Slots {
    type Item = &'a Value;
    type IntoIter = std::iter::Chain<std::slice::Iter<'a, Value>, std::slice::Iter<'a, Value>>;

    fn into_iter(self) -> Self::IntoIter {
        self.inline.iter().chain(self.spilled.iter())
    }
}

/// How many slots a record holds itself by kind, where its maker knows no better.
pub(crate) mod capacity {
    use rockjumper_jit::layout::Capacity;

    /// Plain objects, with four in-object properties.
    pub(crate) const ORDINARY: Capacity = Capacity::full(4);
    /// An array, which keeps no in-object property.
    pub(crate) const ARRAY: Capacity = Capacity::full(0);
    /// The most slots a record holds itself.
    pub(crate) const MOST: u8 = 128;
    /// A function, `length`, `name`, and a constructor's `prototype`.
    pub(crate) const FUNCTION: Capacity = Capacity::full(3);

    /// An object literal's record of `count` names, a function of the literal alone.
    #[must_use]
    pub(crate) fn literal(count: usize) -> Capacity {
        plain(
            exactly(if count == 0 {
                ORDINARY.slots() as usize
            } else {
                count
            })
            .slots(),
        )
    }

    /// The record of an object that stays ordinary, compact where allowed.
    #[must_use]
    pub(crate) fn plain(slots: u8) -> Capacity {
        if super::compact_records() {
            Capacity::compact(slots)
        } else {
            Capacity::full(slots)
        }
    }

    /// A record of exactly `count` slots, for objects with a fixed property set.
    #[must_use]
    pub(crate) const fn exactly(count: usize) -> Capacity {
        Capacity::full(if count < MOST as usize {
            count as u8
        } else {
            MOST
        })
    }
}

/// What an object's elements may hold.
///
/// A kind promises what is absent, kept by every write ([`contract::OBJECT_ELEMENTS_KIND`]).
pub(crate) mod kind {
    use crate::value::Value;
    use rockjumper_jit::layout as contract;

    pub(crate) const NONE: u8 = contract::ELEMENTS_NONE as u8;
    pub(crate) const DENSE: u8 = contract::ELEMENTS_DENSE as u8;
    pub(crate) const PACKED_SMI: u8 = contract::ELEMENTS_PACKED_SMI as u8;
    pub(crate) const HOLEY_SMI: u8 = contract::ELEMENTS_HOLEY_SMI as u8;
    /// Numbers held as values.
    pub(crate) const PACKED_NUMBER: u8 = contract::ELEMENTS_PACKED_NUMBER as u8;
    pub(crate) const HOLEY_NUMBER: u8 = contract::ELEMENTS_HOLEY_NUMBER as u8;
    /// Numbers held as doubles' bits, only where [`raw_doubles`] holds.
    ///
    /// [`raw_doubles`]: super::raw_doubles
    pub(crate) const PACKED_DOUBLE: u8 = contract::ELEMENTS_PACKED_DOUBLE as u8;
    pub(crate) const HOLEY_DOUBLE: u8 = contract::ELEMENTS_HOLEY_DOUBLE as u8;
    pub(crate) const PACKED: u8 = contract::ELEMENTS_PACKED as u8;
    pub(crate) const HOLEY: u8 = contract::ELEMENTS_HOLEY as u8;
    pub(crate) const DICTIONARY: u8 = contract::ELEMENTS_DICTIONARY as u8;
    pub(crate) const MAPPED: u8 = contract::ELEMENTS_MAPPED as u8;
    /// Beside a packed kind, a literal's shared run, readable not writable when compiled.
    pub(crate) const COW: u8 = contract::ELEMENTS_COW as u8;

    /// Whether a dense kind may hold the hole.
    #[inline]
    #[must_use]
    pub(crate) const fn is_holey(kind: u8) -> bool {
        kind & contract::ELEMENTS_HOLEY_BIT as u8 != 0
    }

    /// A holey dense kind's packed twin, any other kind as it is.
    #[inline]
    #[must_use]
    pub(crate) const fn packed(kind: u8) -> u8 {
        if is_holey(kind) && kind <= HOLEY {
            kind & !(contract::ELEMENTS_HOLEY_BIT as u8)
        } else {
            kind
        }
    }

    /// Whether a kind is a double one of doubles' own bits, packed or holey.
    #[inline]
    #[must_use]
    pub(crate) const fn is_double(kind: u8) -> bool {
        kind == PACKED_DOUBLE || kind == HOLEY_DOUBLE
    }

    /// Whether a kind is one of a dense run's.
    #[inline]
    #[must_use]
    pub(crate) const fn is_dense(kind: u8) -> bool {
        kind >= DENSE && kind <= HOLEY
    }

    /// The narrowest dense kind admitting `value`.
    #[inline]
    #[must_use]
    pub(crate) fn of(value: Value) -> u8 {
        of_where(value, super::raw_doubles())
    }

    /// [`of`] where `raw` makes non-word numbers double runs ([`contract::is_word`]).
    #[inline]
    #[must_use]
    pub(crate) fn of_where(value: Value, raw: bool) -> u8 {
        if value.as_int().is_some() {
            PACKED_SMI
        } else if value.is_number() {
            if raw && !contract::is_word(value.as_number()) {
                PACKED_DOUBLE
            } else {
                PACKED_NUMBER
            }
        } else if value.is_empty() {
            HOLEY_SMI
        } else {
            PACKED
        }
    }

    /// The narrowest kind admitting what either admits.
    #[inline]
    #[must_use]
    pub(crate) const fn join(a: u8, b: u8) -> u8 {
        if a == NONE {
            return b;
        }
        if b == NONE {
            return a;
        }
        if a > HOLEY || b > HOLEY {
            return if a > b { a } else { b };
        }
        let (class_a, class_b) = ((a - DENSE) >> 1, (b - DENSE) >> 1);
        let class = if class_a > class_b { class_a } else { class_b };
        DENSE + (class << 1) + ((a | b) & contract::ELEMENTS_HOLEY_BIT as u8)
    }

    /// The kind of a run holding exactly `values`.
    #[must_use]
    pub(crate) fn of_all(values: &[Value]) -> u8 {
        values
            .iter()
            .fold(PACKED_SMI, |kind, &value| join(kind, of(value)))
    }

    /// Whether a run of kind `of` may hold every one of `values`.
    ///
    /// A run of numbers takes any number, as values or as doubles' bits by [`of`]'s choice.
    /// Compiled code widens a smi run that met a word to numbers held as values.
    #[must_use]
    pub(crate) fn admits(of: u8, values: &[Value]) -> bool {
        let wanted = values.iter().fold(PACKED_SMI, |kind, &value| {
            join(kind, of_where(value, false))
        });
        join(of, wanted) == of
    }

    /// Classes of elements as a set, a bit per dense kind's class, what sites note.
    pub(crate) const SMI_CLASS: u8 = 1;
    /// A run of numbers held as values are.
    pub(crate) const NUMBER_CLASS: u8 = 2;
    /// A double run of doubles' own bits.
    pub(crate) const DOUBLE_CLASS: u8 = 4;
    /// A run of values, or elements no compiled access takes.
    pub(crate) const VALUE_CLASS: u8 = 8;
    /// The run may hold the hole.
    pub(crate) const HOLEY_CLASS: u8 = 16;
    /// Everything, what a site that has noted nothing may meet.
    pub(crate) const ANY_CLASS: u8 =
        SMI_CLASS | NUMBER_CLASS | DOUBLE_CLASS | VALUE_CLASS | HOLEY_CLASS;
    /// The run may be a literal's shared one ([`COW`]), readable not writable.
    pub(crate) const SHARED_CLASS: u8 = 32;

    /// The classes of a kind, its class and its hole.
    #[must_use]
    pub(crate) const fn classes(kind: u8) -> u8 {
        if !is_dense(kind) {
            return VALUE_CLASS | HOLEY_CLASS;
        }
        let holey = if is_holey(kind) { HOLEY_CLASS } else { 0 };
        1 << ((kind - DENSE) >> 1) | holey
    }

    /// The kinds a set of classes allows, a bit per kind, for compiled kind checks.
    #[must_use]
    pub(crate) const fn mask(classes: u8) -> u32 {
        let holey = classes & HOLEY_CLASS != 0;
        let shared = classes & SHARED_CLASS != 0;
        let mut mask = 0u32;
        let mut class = 0;
        while class < 4 {
            if classes & (1 << class) != 0 {
                let packed = DENSE + 2 * class;
                mask |= 1 << packed;
                if holey {
                    mask |= 1 << (packed + 1);
                }
                if shared {
                    mask |= 1 << (packed | COW);
                }
            }
            class += 1;
        }
        mask
    }
}

/// The fewest cells a run grows by ([`Run::ensure`]).
const GROWN_ROOM: usize = 16;

/// One object, a record of its own size.
///
/// `repr(C)`, as `rockjumper_jit::layout` gives, checked by the `const` block below. A full record
/// holds a tag, data word and payload, a compact one only tag and data.
#[repr(C)]
#[non_exhaustive]
pub struct Object {
    /// The layout, its properties, their places, its prototype and its capacity.
    pub shape: ShapeId,
    /// The form byte ([`contract::OBJECT_FORM`]), with whether it is extensible.
    form: u8,
    /// [`Object::PROTOTYPE`] and [`Object::WATCHED`].
    flags: u8,
    /// What the elements may hold ([`kind`]), only ever widened.
    elements_kind: u8,
    /// How many slots the record holds itself, repeated for the collector and interpreter.
    capacity: u8,
    /// The indexed properties.
    pub elements: Elements,
    /// The rest of the record as its form lays it out, data then slots.
    rest: [u64],
}

impl std::fmt::Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Object")
            .field("shape", &self.shape)
            .field("form", &self.form)
            .field("flags", &self.flags)
            .field("elements_kind", &self.elements_kind)
            .field("capacity", &self.capacity)
            .field("elements", &self.elements)
            .field("data", self.data())
            .field("slots", &self.slots())
            .finish_non_exhaustive()
    }
}

/// A full record up to its slots, for the layout contract and fresh records.
#[repr(C)]
struct ObjectHead {
    shape: ShapeId,
    form: u8,
    flags: u8,
    elements_kind: u8,
    capacity: u8,
    elements: Elements,
    data: ObjectData,
    spilled: Values,
}

/// A compact record up to its slots.
#[repr(C)]
struct CompactHead {
    shape: ShapeId,
    form: u8,
    flags: u8,
    elements_kind: u8,
    capacity: u8,
    elements: Elements,
    tag: u32,
    class: HostClass,
    spilled: Values,
}

/// The heap contract, proved at compile time against `rockjumper_jit::layout`.
const _: () = {
    use std::mem::offset_of;
    let data = offset_of!(ObjectHead, data);
    assert!(
        contract::ELEMENTS_LENGTH == -(size_of::<u64>() as i32)
            && contract::ELEMENTS_CAPACITY == contract::ELEMENTS_LENGTH + 4,
        "compiled code reads a run's length and capacity as the halves of `Elements::header`"
    );
    assert!(
        size_of::<ObjectHead>() == contract::OBJECT_INLINE,
        "compiled code lays `ObjectHead` out in contract::OBJECT_INLINE bytes"
    );
    assert!(
        size_of::<CompactHead>() == contract::COMPACT_INLINE,
        "compiled code lays `CompactHead` out in contract::COMPACT_INLINE bytes"
    );
    assert!(
        size_of::<CompactHead>() as u32
            == contract::COMPACT_HEAD_GRANULES * crate::heap::cage::GRANULE as u32,
        "compiled code relies on the contract's `COMPACT_HEAD_GRANULES`"
    );
    assert!(
        offset_of!(CompactHead, tag) == contract::OBJECT_DATA,
        "compiled code finds `CompactHead::tag` at byte contract::OBJECT_DATA"
    );
    assert!(
        offset_of!(CompactHead, class) == contract::OBJECT_DATA_WORD,
        "compiled code finds `CompactHead::class` at byte contract::OBJECT_DATA_WORD"
    );
    assert!(
        offset_of!(CompactHead, spilled) + offset_of!(Values, pointer) == contract::COMPACT_SPILLED,
        "compiled code relies on the contract's `COMPACT_SPILLED`"
    );
    assert!(
        offset_of!(CompactHead, form) == contract::OBJECT_FORM
            && offset_of!(CompactHead, capacity) == contract::OBJECT_CAPACITY,
        "compiled code relies on the contract's `OBJECT_FORM`, `OBJECT_CAPACITY`"
    );
    assert!(
        offset_of!(CompactHead, elements) == offset_of!(ObjectHead, elements),
        "both record forms keep the elements at one offset"
    );
    assert!(
        size_of::<HostClass>() == 4 && HostClass::NONE.raw() == 0,
        "a host class is one word that reads zero for none"
    );
    assert!(
        offset_of!(Object, elements) + size_of::<Elements>() == contract::OBJECT_DATA,
        "compiled code relies on the contract's `OBJECT_DATA`"
    );
    assert!(
        size_of::<ObjectHead>() as u32
            == contract::OBJECT_HEAD_GRANULES * crate::heap::cage::GRANULE as u32,
        "compiled code relies on the contract's `OBJECT_HEAD_GRANULES`"
    );
    assert!(
        1 << contract::HANDLE_SHIFT == crate::heap::cage::GRANULE,
        "compiled code relies on the contract's `HANDLE_SHIFT`"
    );
    assert!(
        size_of::<Value>() == 8,
        "compiled code lays `Value` out in 8 bytes"
    );
    assert!(
        offset_of!(ObjectHead, shape) == contract::OBJECT_SHAPE,
        "compiled code finds `ObjectHead::shape` at byte contract::OBJECT_SHAPE"
    );
    assert!(
        offset_of!(ObjectHead, form) == contract::OBJECT_FORM,
        "compiled code finds `ObjectHead::form` at byte contract::OBJECT_FORM"
    );
    assert!(
        offset_of!(ObjectHead, flags) == contract::OBJECT_FLAGS,
        "compiled code finds `ObjectHead::flags` at byte contract::OBJECT_FLAGS"
    );
    assert!(
        offset_of!(ObjectHead, elements_kind) == contract::OBJECT_ELEMENTS_KIND,
        "compiled code finds `ObjectHead::elements_kind` at byte contract::OBJECT_ELEMENTS_KIND"
    );
    assert!(
        offset_of!(ObjectHead, capacity) == contract::OBJECT_CAPACITY,
        "compiled code finds `ObjectHead::capacity` at byte contract::OBJECT_CAPACITY"
    );
    assert!(
        Object::PROTOTYPE == 1 << contract::OBJECT_PROTOTYPE_BIT,
        "compiled code relies on the contract's `OBJECT_PROTOTYPE_BIT`"
    );
    assert!(
        Object::UNDETECTABLE == 1 << contract::OBJECT_UNDETECTABLE_BIT,
        "compiled code relies on the contract's `OBJECT_UNDETECTABLE_BIT`"
    );
    assert!(
        Object::CALLABLE_EXOTIC == 1 << contract::OBJECT_CALLABLE_EXOTIC_BIT,
        "compiled code relies on the contract's `OBJECT_CALLABLE_EXOTIC_BIT`"
    );
    assert!(
        offset_of!(ObjectHead, spilled) + offset_of!(Values, pointer) == contract::OBJECT_SPILLED,
        "compiled code relies on the contract's `OBJECT_SPILLED`"
    );
    assert!(
        offset_of!(ObjectHead, elements) + offset_of!(Elements, pointer)
            == contract::OBJECT_ELEMENTS,
        "compiled code relies on the contract's `OBJECT_ELEMENTS`"
    );
    assert!(
        data == contract::OBJECT_DATA,
        "compiled code relies on the contract's `OBJECT_DATA`"
    );
    assert!(
        data + offset_of!(ObjectData, Array.length) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Ordinary.class) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Ordinary.word) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        data + offset_of!(ObjectData, HostExotic.class) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, HostExotic.word) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        data + offset_of!(ObjectData, Function.code) == contract::OBJECT_FUNCTION_CODE,
        "compiled code relies on the contract's `OBJECT_FUNCTION_CODE`"
    );
    assert!(
        data + offset_of!(ObjectData, Function.state) == contract::OBJECT_FUNCTION_STATE,
        "compiled code relies on the contract's `OBJECT_FUNCTION_STATE`"
    );
    assert!(
        data + offset_of!(ObjectData, Function.scope) == contract::OBJECT_FUNCTION_SCOPE,
        "compiled code relies on the contract's `OBJECT_FUNCTION_SCOPE`"
    );
    assert!(
        data + offset_of!(ObjectData, Arguments.map) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Internal.0) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Primitive.0) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        data + offset_of!(ObjectData, Date.0) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        ObjectData::ORDINARY_TAG == contract::DATA_ORDINARY,
        "compiled code relies on the contract's `DATA_ORDINARY`"
    );
    assert!(
        ObjectData::DATE_TAG == contract::DATA_DATE,
        "compiled code relies on the contract's `DATA_DATE`"
    );
    assert!(
        ObjectData::PRIMITIVE_TAG == contract::DATA_PRIMITIVE,
        "compiled code relies on the contract's `DATA_PRIMITIVE`"
    );
    assert!(
        ObjectData::ERROR_TAG == contract::DATA_ERROR,
        "compiled code relies on the contract's `DATA_ERROR`"
    );
    assert!(
        ObjectData::REGEXP_TAG == contract::DATA_REGEXP,
        "compiled code relies on the contract's `DATA_REGEXP`"
    );
    assert!(
        ObjectData::HOST_EXOTIC_TAG == contract::DATA_HOST_EXOTIC,
        "compiled code relies on the contract's `DATA_HOST_EXOTIC`"
    );
    assert!(
        data + offset_of!(ObjectData, Ordinary.class) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Ordinary.word) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        data + offset_of!(ObjectData, HostExotic.class) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, HostExotic.word) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        ObjectData::ARRAY_TAG == contract::DATA_ARRAY,
        "compiled code relies on the contract's `DATA_ARRAY`"
    );
    assert!(
        ObjectData::FUNCTION_TAG == contract::DATA_FUNCTION,
        "compiled code relies on the contract's `DATA_FUNCTION`"
    );
    assert!(
        ObjectData::ARGUMENTS_TAG == contract::DATA_ARGUMENTS,
        "compiled code relies on the contract's `DATA_ARGUMENTS`"
    );
    assert!(
        ObjectData::INTERNAL_TAG == contract::DATA_INTERNAL,
        "compiled code relies on the contract's `DATA_INTERNAL`"
    );
    assert!(
        ObjectData::PROXY_TAG == contract::DATA_PROXY,
        "compiled code relies on the contract's `DATA_PROXY`"
    );
    assert!(
        data + offset_of!(ObjectData, Proxy.target) == contract::OBJECT_PROXY_TARGET,
        "compiled code relies on the contract's `OBJECT_PROXY_TARGET`"
    );
    assert!(
        data + offset_of!(ObjectData, Proxy.handler) == contract::OBJECT_PROXY_HANDLER,
        "compiled code relies on the contract's `OBJECT_PROXY_HANDLER`"
    );
    assert!(
        ObjectData::GENERATOR_TAG == contract::DATA_GENERATOR,
        "compiled code relies on the contract's `DATA_GENERATOR`"
    );
    assert!(
        data + offset_of!(ObjectData, Generator.flags) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Generator.frame) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        ObjectData::TABLE_TAG == contract::DATA_TABLE,
        "compiled code relies on the contract's `DATA_TABLE`"
    );
    assert!(
        ObjectData::TABLE_ITERATOR_TAG == contract::DATA_TABLE_ITERATOR,
        "compiled code relies on the contract's `DATA_TABLE_ITERATOR`"
    );
    assert!(
        data + offset_of!(ObjectData, Table.kind) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, Table.table) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
    assert!(
        data + offset_of!(ObjectData, TableIterator.state) == contract::OBJECT_DATA_WORD,
        "compiled code relies on the contract's `OBJECT_DATA_WORD`"
    );
    assert!(
        data + offset_of!(ObjectData, TableIterator.table) == contract::OBJECT_DATA_PAYLOAD,
        "compiled code relies on the contract's `OBJECT_DATA_PAYLOAD`"
    );
};

impl crate::heap::cells::Cell for Object {
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    unsafe fn granules_at(address: *const u8) -> u32 {
        // SAFETY: as the caller promises, a live object's first word, whose form and capacity bytes
        // are its own, read as one, which the collector does for every object it marks.
        Object::SIZING.of(unsafe { address.cast::<u64>().read() })
    }

    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and a record is a whole number of them"
    )]
    unsafe fn at(address: *mut u8) -> *mut Self {
        // SAFETY: as the caller promises.
        let capacity = unsafe { Object::capacity_at(address) };
        // The words past the elements are the fat pointer's length, and the head the part before
        // them.
        let rest = capacity.granules() as usize - size_of::<Elements>() / 8 - 1;
        std::ptr::slice_from_raw_parts_mut(address.cast::<u64>(), rest) as *mut Self
    }
}

impl Object {
    /// The elements to write, a shared literal run made this array's own ([`kind::COW`]).
    #[inline]
    pub(crate) fn writable(&mut self) -> &mut Elements {
        self.elements_kind &= !kind::COW;
        &mut self.elements
    }

    /// Notes that this object owns something outside the cage, for the sweep.
    #[inline]
    pub(crate) fn note_owns(&self) {
        crate::heap::cage::note_owner_if_caged(std::ptr::from_ref(self).cast());
    }

    /// The form and capacity of the record at `address`.
    ///
    /// # Safety
    /// `address` begins a live record, or one whose head has been written.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn capacity_at(address: *const u8) -> contract::Capacity {
        // SAFETY: as the caller promises.
        let (form, slots) = unsafe {
            (
                address.add(contract::OBJECT_FORM).read(),
                address.add(contract::OBJECT_CAPACITY).read(),
            )
        };
        contract::Capacity::of_bytes(form, slots)
    }

    /// How many slots the record holds itself, and in which form ([`contract::Capacity`]).
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> contract::Capacity {
        contract::Capacity::of_bytes(self.form, self.capacity)
    }

    /// Whether the record is compact, an ordinary object's without a payload.
    #[inline]
    #[must_use]
    pub fn compact(&self) -> bool {
        self.form & Self::COMPACT != 0
    }

    /// Where the slots begin, past the record's data words.
    #[inline(always)]
    fn slots_start(&self) -> *const u64 {
        const _: () = assert!(
            Object::COMPACT as usize == size_of::<u64>(),
            "the compact bit moves the slots by one word"
        );
        self.rest
            .as_ptr()
            .wrapping_add(2)
            .wrapping_byte_sub(usize::from(self.form & Self::COMPACT))
    }

    /// The same, to write through, of the rest borrowed uniquely.
    #[inline(always)]
    fn slots_start_mut(&mut self) -> *mut u64 {
        let bias = usize::from(self.form & Self::COMPACT);
        self.rest
            .as_mut_ptr()
            .wrapping_add(2)
            .wrapping_byte_sub(bias)
    }

    /// What the object is beyond its properties, read the same way for either form.
    #[inline]
    #[must_use]
    pub fn data(&self) -> &ObjectData {
        // SAFETY: every record's first two words past its elements are a valid `ObjectData`, a full
        // record's data (`ObjectHead::data`), a compact one's tag, class and run pointer
        // (`CompactHead`), aligned for it, and the reference covers them.
        unsafe { &*self.rest.as_ptr().cast::<ObjectData>() }
    }

    /// The same, to change, never of a compact record ([`Object::set_data`]).
    #[inline]
    pub fn data_mut(&mut self) -> &mut ObjectData {
        assert!(!self.compact(), "a compact record has no data to change");
        // SAFETY: as in `data`, uniquely borrowed.
        unsafe { &mut *self.rest.as_mut_ptr().cast::<ObjectData>() }
    }

    /// The values, indexed by the slot the shape gives each property.
    #[inline]
    #[must_use]
    pub fn slots(&self) -> &Slots {
        // SAFETY: past the data the record holds its run and then `capacity` slots, the tail
        // `Slots` is laid out as, inside the rest the reference covers.
        unsafe {
            &*(std::ptr::slice_from_raw_parts(self.slots_start(), usize::from(self.capacity))
                as *const Slots)
        }
    }

    /// The same, to write.
    #[inline]
    pub(crate) fn slots_mut(&mut self) -> &mut Slots {
        let capacity = usize::from(self.capacity);
        let start = self.slots_start_mut();
        // SAFETY: as in `slots`, uniquely borrowed, the pointer is the rest's, borrowed so.
        unsafe { &mut *(std::ptr::slice_from_raw_parts_mut(start, capacity) as *mut Slots) }
    }

    /// Gives the object its kind, noting a side-table kind as owned.
    ///
    /// A compact record takes only kinds its tag and data word hold ([`ObjectData::fits_compact`]).
    #[inline]
    pub fn set_data(&mut self, data: ObjectData) {
        if self.compact() {
            assert!(
                data.fits_compact(),
                "a compact record has no payload for {data:?}"
            );
            let owns = data.owns();
            // SAFETY: the record's first word past its elements is its tag and data word, which
            // `data`'s first word is (`CompactHead`). The word after it is the run, left as it is.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    std::ptr::from_ref(&data).cast::<u64>(),
                    self.rest.as_mut_ptr(),
                    1,
                );
            };
            if owns {
                self.note_owns();
            }
            return;
        }
        let owns = data.owns();
        *self.data_mut() = data;
        if owns {
            self.note_owns();
        }
    }

    /// In the form byte, properties may still be added.
    const EXTENSIBLE: u8 = 1 << contract::OBJECT_EXTENSIBLE_BIT;
    /// In the form byte, the record is compact.
    const COMPACT: u8 = 1 << contract::OBJECT_COMPACT_BIT;

    /// Whether properties may still be added. `Object.preventExtensions` makes it false.
    #[inline]
    #[must_use]
    pub fn extensible(&self) -> bool {
        self.form & Self::EXTENSIBLE != 0
    }

    /// Lets properties be added, or no more.
    #[inline]
    pub(crate) fn set_extensible(&mut self, on: bool) {
        if on {
            self.form |= Self::EXTENSIBLE;
        } else {
            self.form &= !Self::EXTENSIBLE;
        }
    }
    /// In the flags, something has had this object as its prototype.
    pub(crate) const PROTOTYPE: u8 = 1;
    /// In the flags, compiled code may hold a slot of it as a constant ([`watch`]).
    ///
    /// [`watch`]: super::watch
    pub const WATCHED: u8 = 2;
    /// In the flags, names wait to be made on it (`crate::host::lazy`).
    pub const LAZY: u8 = 4;
    /// In the flags, `[[IsHTMLDDA]]`, as `document.all`.
    pub(crate) const UNDETECTABLE: u8 = 8;
    /// In the flags, callable though no function, a proxy of a callable target.
    pub(crate) const CALLABLE_EXOTIC: u8 = 16;
    /// In the flags, a host wrapper no program has changed (`crate::host::pristine`).
    pub(crate) const PRISTINE: u8 = 32;
    /// In the flags, at its class's pristine layout, which no transition leaves.
    pub(crate) const PRISTINE_LAYOUT: u8 = 64;
    /// In the flags, a host instance whose fields are its first slots, read by index.
    pub(crate) const HOST_FIELDS_FIRST: u8 = 128;

    /// A fresh record at `address`, ordinary, extensible, every slot `undefined`.
    ///
    /// # Safety
    /// `address` begins a fresh cell of `capacity.granules()` granules, aligned, which nothing
    /// reads until this returns.
    #[inline]
    pub(crate) unsafe fn write(
        address: *mut u8,
        shape: ShapeId,
        capacity: contract::Capacity,
        data: ObjectData,
    ) {
        // SAFETY: the caller's promise, passed on.
        unsafe { Self::write_filled(address, shape, capacity, data, 0) };
    }

    /// The same, its first `empty` slots the empty value, an object literal's fields.
    ///
    /// # Safety
    /// As [`Object::write`].
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and the header is a whole number of granules"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn write_filled(
        address: *mut u8,
        shape: ShapeId,
        capacity: contract::Capacity,
        data: ObjectData,
        empty: u8,
    ) {
        let form = capacity.form_byte();
        let (elements_kind, slots) = (kind::NONE, capacity.slots());
        // SAFETY: as the caller promises, the header first, then every slot.
        unsafe {
            if capacity.is_compact() {
                assert!(
                    matches!(
                        data,
                        ObjectData::Ordinary {
                            class: HostClass::NONE,
                            word: 0
                        }
                    ),
                    "a compact record is ordinary"
                );
                let head = CompactHead {
                    shape,
                    form,
                    flags: 0,
                    elements_kind,
                    capacity: slots,
                    elements: Elements::NONE,
                    tag: ObjectData::ORDINARY_TAG,
                    class: HostClass::NONE,
                    spilled: Values::EMPTY,
                };
                address.cast::<CompactHead>().write(head);
            } else {
                let head = ObjectHead {
                    shape,
                    form,
                    flags: 0,
                    elements_kind,
                    capacity: slots,
                    elements: Elements::NONE,
                    data,
                    spilled: Values::EMPTY,
                };
                address.cast::<ObjectHead>().write(head);
            }
            let slots = address.add(capacity.inline_at()).cast::<Value>();
            // Volatile stores, so the loop stays one rather than a pattern fill call.
            for at in 0..usize::from(capacity.slots()) {
                let value = if at < usize::from(empty) {
                    Value::EMPTY
                } else {
                    Value::UNDEFINED
                };
                slots.add(at).write_volatile(value);
            }
        }
    }

    /// How many granules a record takes, read from its first word.
    pub(crate) const SIZING: crate::heap::cage::Sizing = crate::heap::cage::Sizing::field(
        contract::OBJECT_HEAD_GRANULES,
        8 * contract::OBJECT_CAPACITY as u32,
        0xff,
    )
    .less_where(
        8 * contract::OBJECT_FORM as u32 + contract::OBJECT_COMPACT_BIT,
        contract::OBJECT_HEAD_GRANULES - contract::COMPACT_HEAD_GRANULES,
    );

    /// Whether something has had this object as its prototype ([`Object::PROTOTYPE`]).
    #[inline]
    #[must_use]
    pub fn prototype(&self) -> bool {
        self.flags & Self::PROTOTYPE != 0
    }

    /// Notes that something has this object as its prototype.
    #[inline]
    pub fn set_prototype(&mut self) {
        self.flags |= Self::PROTOTYPE;
    }

    /// Whether it is `[[IsHTMLDDA]]` ([`Object::UNDETECTABLE`]).
    #[inline]
    #[must_use]
    pub(crate) fn undetectable(&self) -> bool {
        self.flags & Self::UNDETECTABLE != 0
    }

    /// Gives it the `[[IsHTMLDDA]]` slot.
    #[inline]
    pub(crate) fn set_undetectable(&mut self) {
        self.flags |= Self::UNDETECTABLE;
    }

    /// Says it is callable though it has no function's record ([`Object::CALLABLE_EXOTIC`]).
    #[inline]
    pub(crate) fn set_callable_exotic(&mut self) {
        self.flags |= Self::CALLABLE_EXOTIC;
    }

    /// Whether it is pristine or at a pristine layout, which every change asks.
    #[inline]
    #[must_use]
    pub(crate) fn pristine_any(&self) -> bool {
        self.flags & (Self::PRISTINE | Self::PRISTINE_LAYOUT) != 0
    }

    /// Whether it is a wrapper no program has changed ([`Object::PRISTINE`]).
    #[inline]
    #[must_use]
    pub fn pristine(&self) -> bool {
        self.flags & Self::PRISTINE != 0
    }

    /// Whether it is at its class's pristine layout ([`Object::PRISTINE_LAYOUT`]).
    #[inline]
    #[must_use]
    pub(crate) fn pristine_layout(&self) -> bool {
        self.flags & Self::PRISTINE_LAYOUT != 0
    }

    /// Whether its host fields are its first slots ([`Object::HOST_FIELDS_FIRST`]).
    #[inline]
    #[must_use]
    pub(crate) fn host_fields_first(&self) -> bool {
        self.flags & Self::HOST_FIELDS_FIRST != 0
    }

    /// Sets or clears the pristine bits `bits` names.
    #[inline]
    pub(crate) fn set_pristine_bits(&mut self, bits: u8, on: bool) {
        if on {
            self.flags |= bits;
        } else {
            self.flags &= !bits;
        }
    }

    /// Whether compiled code may hold a slot of it as a constant ([`Object::WATCHED`]).
    #[inline]
    #[must_use]
    pub fn watched(&self) -> bool {
        self.flags & Self::WATCHED != 0
    }

    /// Whether names wait to be made on it.
    #[inline]
    #[must_use]
    pub fn lazy(&self) -> bool {
        self.flags & Self::LAZY != 0
    }

    /// Says names wait to be made on it.
    #[inline]
    pub(crate) fn set_lazy(&mut self) {
        self.flags |= Self::LAZY;
    }

    /// Watches it, or stops.
    #[inline]
    pub(crate) fn set_watched(&mut self, watched: bool) {
        if watched {
            self.flags |= Self::WATCHED;
        } else {
            self.flags &= !Self::WATCHED;
        }
    }

    /// Shrinks the record in place to `capacity` slots, as its layout tree shrank.
    pub fn shrink(&mut self, capacity: u8) {
        debug_assert!(capacity <= self.capacity, "a record only shrinks");
        debug_assert!(
            self.slots().spilled.is_empty(),
            "a record that spilled holds more than it shrinks to"
        );
        debug_assert!(
            self.slots().inline[usize::from(capacity)..]
                .iter()
                .all(|value| value.is_undefined()),
            "a slot past the capacity holds something"
        );
        self.capacity = capacity;
    }

    /// Whether the elements are a literal's shared run ([`Object::install_shared`]).
    #[inline]
    #[must_use]
    pub(crate) fn holds_shared_run(&self) -> bool {
        self.elements_kind & kind::COW != 0
    }

    /// What the elements may hold ([`kind`]).
    #[inline]
    #[must_use]
    pub(crate) fn elements_kind(&self) -> u8 {
        self.elements_kind & !kind::COW
    }

    /// The kind widened to admit `value` before it is written.
    #[inline]
    fn admit(&mut self, value: Value) {
        self.set_kind(self.widened(value));
    }

    /// The kind `to`, the run's words converted in place to match.
    #[inline]
    fn set_kind(&mut self, to: u8) {
        if self.elements.is_dense() && kind::is_double(to) != self.elements.is_double() {
            self.convert_run(kind::is_double(to));
        }
        self.elements_kind = to;
    }

    /// The kind widened for a compiled store its run does not take (`convert_run`).
    pub(crate) fn convert_for_compiled(&mut self, to: u8, value: Value) {
        let to = if to == kind::NONE {
            kind::of(value)
        } else {
            to
        };
        self.set_kind(kind::join(self.elements_kind(), to));
    }

    #[cold]
    fn convert_run(&mut self, double: bool) {
        if double {
            self.writable().make_doubles();
        } else {
            self.writable().make_values();
        }
    }

    /// What the kind would be once it admits `value`.
    #[inline]
    fn widened(&self, value: Value) -> u8 {
        if value.as_int().is_some() {
            self.elements_kind()
        } else {
            kind::join(self.elements_kind(), kind::of(value))
        }
    }

    /// The same for every one of `values`, a program's, which never holds the hole.
    fn admit_all(&mut self, values: &[Value]) {
        debug_assert!(
            !values.iter().any(|value| value.is_empty()),
            "a program's values are never the hole"
        );
        // A run that takes any value takes these as it is.
        let held = self.elements_kind();
        if held == kind::PACKED || held == kind::HOLEY {
            return;
        }
        self.set_kind(kind::join(held, kind::of_all(values)));
    }

    /// The kind widened to admit a hole.
    #[inline]
    fn admit_hole(&mut self) {
        self.set_kind(kind::join(self.elements_kind(), kind::HOLEY_SMI));
    }

    /// Installs a fresh owned buffer, its kind what it holds, no compiled span kept across.
    pub(crate) fn install_dense(&mut self, values: Vec<Value>) {
        let of = kind::of_all(&values);
        self.install_dense_of(values, of);
    }

    /// The same, under a kind the caller knows admits the values.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the vector's capacity is the room the run is made with, which a slice would not carry"
    )]
    pub(crate) fn install_dense_of(&mut self, values: Vec<Value>, of: u8) {
        self.install_dense_copy(&values, values.capacity(), of);
    }

    /// A dense run copying `values` with room for `capacity`, under a known kind.
    pub(crate) fn install_dense_copy(&mut self, values: &[Value], capacity: usize, of: u8) {
        debug_assert!(
            kind::admits(of, values),
            "a run installed under a kind that does not admit it"
        );
        // More than a dense run holds is a map, and room past that is asked for no more.
        if values.len() > MAX_DENSE as usize {
            self.install_sparse(values.iter().copied());
            return;
        }
        let capacity = capacity.min(MAX_DENSE as usize);
        self.elements = Elements::dense_for(std::ptr::from_ref(self).cast(), values, capacity);
        self.set_kind(of);
    }

    /// Elements past what a dense run holds, as a map, every value present.
    #[cold]
    #[inline(never)]
    fn install_sparse(&mut self, values: impl Iterator<Item = Value>) {
        let mut map = SparseMap::default();
        for (index, value) in values.enumerate() {
            if value.is_empty() {
                continue;
            }
            let element = SparseElement {
                value,
                setter: Value::EMPTY,
                attributes: Attributes::DEFAULT,
            };
            map.insert(index as u32, element);
        }
        self.elements = Elements::sparse(map);
        self.set_kind(kind::DICTIONARY);
        self.note_owns();
    }

    /// A dense run of what `values` yields, written straight in ([`Elements::dense_from`]).
    pub(crate) fn install_dense_from(
        &mut self,
        values: impl ExactSizeIterator<Item = Value>,
        of: u8,
    ) {
        if values.len() > MAX_DENSE as usize {
            self.install_sparse(values);
            return;
        }
        self.elements = Elements::dense_from(std::ptr::from_ref(self).cast(), values);
        debug_assert!(
            self.elements
                .dense_values()
                .is_some_and(|held| kind::admits(of, held)),
            "a run installed under a kind that does not admit it"
        );
        self.set_kind(of);
    }

    /// Installs a literal's shared run as a fresh array's elements, marked [`kind::COW`].
    pub(crate) fn install_shared(&mut self, run: Elements, of: u8) {
        debug_assert!(
            run.is_shared() && self.elements.is_none(),
            "a fresh array takes a shared run"
        );
        debug_assert!(
            !kind::is_holey(of) && (kind::PACKED_SMI..=kind::PACKED).contains(&of),
            "a literal's packed kind"
        );
        self.elements = run;
        self.elements_kind = of | kind::COW;
    }

    /// Presizes holes up to `length`.
    pub(crate) fn presize(&mut self, length: u32) {
        if length > MAX_PRESIZE {
            return;
        }
        if self.elements.is_none() {
            if length > 0 {
                self.elements =
                    Elements::holes_for(std::ptr::from_ref(self).cast(), length as usize);
                self.elements_kind = kind::HOLEY_SMI;
            }
            return;
        }
        if self.elements.is_dense() && self.elements.length() < length as usize {
            self.admit_hole();
            if let Some(mut values) = self.writable().run() {
                values.resize(length as usize, Value::EMPTY);
            }
        }
    }

    /// How many values the dense run holds, or `usize::MAX` for no run.
    pub(crate) fn dense_len(&self) -> usize {
        match self.elements.view() {
            ElementsRef::Dense(values) => values.len(),
            ElementsRef::Doubles(words) => words.len(),
            ElementsRef::None => 0,
            ElementsRef::Sparse(_) => usize::MAX,
        }
    }

    /// An empty packed run where there are no elements.
    fn empty_run(&mut self) {
        if self.elements.is_none() {
            self.elements = Elements::dense_for(std::ptr::from_ref(self).cast(), &[], 0);
            self.elements_kind = kind::PACKED_SMI;
        }
    }

    /// Room in the dense run for `extra` more, for compiled code's full append.
    pub(crate) fn reserve_dense(&mut self, extra: usize) -> bool {
        self.empty_run();
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        // No room for a run past the most one may hold, the caller (compiled code) leaves it to the
        // engine, which keeps the elements in a map ([`MAX_DENSE`], [`Run::ensure`]).
        if values.len() + extra > MAX_DENSE as usize {
            return false;
        }
        // Doubling, but not past the most a run holds, which `extra` is within.
        let wanted = extra
            .max(values.len())
            .max(4)
            .min(MAX_DENSE as usize - values.len());
        values.reserve(wanted);
        true
    }

    /// Appends to the dense run, which the caller has established this object has.
    pub(crate) fn dense_append(&mut self, value: Value) {
        self.empty_run();
        if self.elements.is_dense() {
            self.admit(value);
        }
        if let Some(mut values) = self.writable().run() {
            values.push(value);
        }
    }

    /// Takes the last value off the dense run, `None` for a hole or no run.
    pub(crate) fn dense_pop(&mut self) -> Option<Value> {
        let mut values = self.writable().run()?;
        if values.last().is_some_and(Value::is_empty) {
            return None;
        }
        values.pop()
    }

    /// Appends to the dense run, but only into room it already has.
    ///
    /// So `a.push(x)` stays in the dispatch chain.
    pub(crate) fn dense_append_reserved(&mut self, index: usize, value: Value) -> bool {
        if !self.elements.is_dense()
            || index != self.elements.length()
            || self.elements.length() == self.elements.capacity()
            || index >= MAX_DENSE as usize
        {
            return false;
        }
        self.admit(value);
        self.writable().push_within_capacity(value)
    }

    /// Takes the first value off the dense run as `shift` does, `None` for no run.
    pub(crate) fn dense_shift(&mut self) -> Option<Value> {
        let place = std::ptr::from_ref(self).cast();
        let mut values = self.writable().run()?;
        if values.is_empty() {
            return None;
        }
        let first = if values.trims(place) {
            values.trim_front()
        } else {
            values.remove(0)
        };
        Some(if first.is_empty() {
            Value::UNDEFINED
        } else {
            first
        })
    }

    /// Puts values at the front of the dense run, as `unshift` does.
    pub(crate) fn dense_unshift(&mut self, incoming: &[Value]) -> bool {
        if !self.elements.is_dense() || self.elements.length() + incoming.len() > MAX_DENSE as usize
        {
            return false;
        }
        self.admit_all(incoming);
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        values.splice(0..0, incoming);
        true
    }

    /// Overwrites only a present own cell. A miss changes neither contents nor kind.
    #[inline]
    pub(crate) fn dense_overwrite(&mut self, index: usize, value: Value) -> bool {
        if self.elements.present(index) != Some(true) {
            return false;
        }
        self.set_kind(self.widened(value));
        self.writable().put(index, value);
        true
    }

    /// Overwrites present own cells from `from` toward `to` in one pass.
    #[inline]
    pub(crate) fn dense_overwrite_run(&mut self, from: usize, to: usize, value: Value) -> usize {
        if !matches!(*self.data(), ObjectData::Array { .. }) {
            return 0;
        }
        if !self.elements.is_dense() {
            return 0;
        }
        let end = to.min(self.dense_len());
        if from >= end {
            return 0;
        }
        let present = (from..end)
            .take_while(|&index| self.elements.present(index) == Some(true))
            .count();
        if present > 0 {
            self.set_kind(self.widened(value));
            for index in from..from + present {
                self.writable().put(index, value);
            }
        }
        present
    }

    /// Writes every cell of `from..to`, holes included, answering how many.
    ///
    /// Only after the caller filled one hole the ordinary way, so the chain holds no element.
    ///
    /// [`Engine::set_keyed_element`]: crate::Engine::set_keyed_element
    #[inline]
    pub(crate) fn dense_define_run(&mut self, from: usize, to: usize, value: Value) -> usize {
        if !matches!(*self.data(), ObjectData::Array { .. }) {
            return 0;
        }
        if !self.elements.is_dense() || from >= to || to > self.dense_len() {
            return 0;
        }
        self.set_kind(self.widened(value));
        for index in from..to {
            self.writable().put(index, value);
        }
        to - from
    }

    /// The run of a holeless array, to rearrange in place as `reverse` does.
    #[inline]
    pub(crate) fn packed_cells(&mut self) -> Option<&mut [Value]> {
        let ObjectData::Array { length } = *self.data() else {
            return None;
        };
        let cells = self.writable().cells()?;
        (cells.len() == length as usize && !cells.iter().any(|cell| cell.is_empty()))
            .then_some(cells)
    }

    /// Packed again where the run holds no hole.
    #[expect(
        clippy::needless_bitwise_bool,
        reason = "no branch a cell, the scan ors every comparison in, as the line above it does"
    )]
    pub(crate) fn pack_full_run(&mut self) {
        let ObjectData::Array { length } = *self.data() else {
            return;
        };
        if !(kind::PACKED_SMI..=kind::HOLEY).contains(&self.elements_kind())
            || !kind::is_holey(self.elements_kind())
        {
            return;
        }
        let full = match self.elements.view() {
            ElementsRef::Dense(values) => {
                values.len() == length as usize
                    && !values
                        .iter()
                        .fold(false, |any, value| any | value.is_empty())
            }
            ElementsRef::Doubles(words) => {
                words.len() == length as usize
                    && !words
                        .iter()
                        .fold(false, |any, &word| any | (word == HOLE_NAN))
            }
            ElementsRef::None | ElementsRef::Sparse(_) => false,
        };
        if full {
            self.elements_kind &= !(contract::ELEMENTS_HOLEY_BIT as u8);
        }
    }

    /// Takes on the source array's kind for `filter`, `splice` and `slice`.
    pub(crate) fn adopt_kind(&mut self, source: u8) {
        if !matches!(*self.data(), ObjectData::Array { .. })
            || !(kind::PACKED_SMI..=kind::HOLEY).contains(&source)
        {
            return;
        }
        if self.elements.is_none() {
            // A packed array of smis is what no elements at all already say.
            if source != kind::PACKED_SMI {
                self.install_dense_copy(&[], 4, source);
            }
        } else if self.elements.is_dense() {
            self.set_kind(kind::join(self.elements_kind(), source));
        }
    }

    /// Fills a hole inside the run, the caller having checked the define.
    pub(crate) fn dense_fill_hole(&mut self, index: usize, value: Value) -> bool {
        if self.elements.present(index) != Some(false) {
            return false;
        }
        self.set_kind(self.widened(value));
        self.writable().put(index, value);
        true
    }

    /// Defines default data storage in the run where [`Object::run_may_reach`] allows.
    pub(crate) fn dense_define(&mut self, index: u32, value: Value) -> bool {
        if self.elements.is_none() {
            if !self.run_may_reach(index as usize) {
                return false;
            }
            let mut values = vec![Value::EMPTY; index as usize + 1];
            values[index as usize] = value;
            let of = kind::of_all(&values);
            self.install_dense_of(values, of);
            return true;
        }
        if !self.elements.is_dense() {
            return false;
        }
        let len = self.elements.length() as u32;
        if index as usize >= self.elements.capacity() && !self.run_may_reach(index as usize) {
            return false;
        }
        self.admit(value);
        if index > len {
            self.admit_hole();
        }
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        if index >= len {
            values.resize(index as usize + 1, Value::EMPTY);
        }
        values.set(index as usize, value);
        true
    }

    /// Whether a write past the room may grow the run.
    fn run_may_reach(&self, index: usize) -> bool {
        let room = self.elements.capacity();
        if index >= MAX_DENSE as usize || index - room.min(index) >= DENSE_GAP_LIMIT as usize {
            return false;
        }
        let grown = index + 1 + index.div_ceil(2) + 16;
        if grown <= UNCHECKED_RUN {
            return true;
        }
        // A packed run is all elements, so it is not walked.
        let used = match self.elements.view() {
            ElementsRef::Dense(values) if kind::is_holey(self.elements_kind()) => {
                values.iter().filter(|value| !value.is_empty()).count()
            }
            ElementsRef::Doubles(words) if kind::is_holey(self.elements_kind()) => {
                words.iter().filter(|&&word| word != HOLE_NAN).count()
            }
            ElementsRef::Dense(values) => values.len(),
            ElementsRef::Doubles(words) => words.len(),
            ElementsRef::None | ElementsRef::Sparse(_) => 0,
        };
        3 * dictionary_words(used) > grown
    }

    /// Turns a map back into a run where that is smaller.
    ///
    /// Answers whether the elements are a run again.
    pub(crate) fn densify(&mut self, length: Option<u32>) -> bool {
        let ElementsRef::Sparse(map) = self.elements.view() else {
            return false;
        };
        let count = map.len();
        if !count.is_power_of_two() {
            return false;
        }
        let mut reach = 0_usize;
        for (&index, element) in map {
            if element.attributes != Attributes::DEFAULT || !element.setter.is_empty() {
                return false;
            }
            reach = reach.max(index as usize + 1);
        }
        let room = length.map_or(reach, |length| reach.max(length as usize));
        if reach > MAX_DENSE as usize || 2 * dictionary_words(count) < room {
            return false;
        }
        let mut values = vec![Value::EMPTY; reach];
        for (&index, element) in map {
            values[index as usize] = element.value;
        }
        let of = kind::of_all(&values);
        self.install_dense_of(values, of);
        true
    }

    #[inline]
    pub(crate) fn dense_push(&mut self, value: Value) -> bool {
        if !self.elements.is_dense() || self.elements.length() >= MAX_DENSE as usize {
            return false;
        }
        self.admit(value);
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        values.push(value);
        true
    }

    pub(crate) fn dense_extend(&mut self, incoming: &[Value]) -> bool {
        self.dense_extend_of(incoming, kind::of_all(incoming))
    }

    /// [`Object::dense_extend`] under a kind the caller knows admits `incoming`.
    pub(crate) fn dense_extend_of(&mut self, incoming: &[Value], of: u8) -> bool {
        if !self.elements.is_dense() || self.elements.length() + incoming.len() > MAX_DENSE as usize
        {
            return false;
        }
        debug_assert!(
            kind::admits(of, incoming),
            "a run extended under a kind that does not admit it"
        );
        self.set_kind(kind::join(self.elements_kind(), of));
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        values.extend_from_slice(incoming);
        true
    }

    pub(crate) fn dense_delete(&mut self, index: usize) -> bool {
        if !self.elements.is_dense() {
            return false;
        }
        if index < self.elements.length() {
            self.admit_hole();
            self.writable().put(index, Value::EMPTY);
        }
        true
    }

    pub(crate) fn dense_truncate(&mut self, len: usize) -> bool {
        let Some(mut values) = self.writable().run() else {
            return false;
        };
        values.truncate(len);
        true
    }

    pub(crate) fn dense_splice(
        &mut self,
        range: std::ops::Range<usize>,
        incoming: &[Value],
    ) -> Option<Taken> {
        if !self.elements.is_dense()
            || range.start > range.end
            || range.end > self.elements.length()
            || self.elements.length() - range.len() + incoming.len() > MAX_DENSE as usize
        {
            return None;
        }
        self.admit_all(incoming);
        let mut values = self.writable().run()?;
        Some(values.splice(range, incoming))
    }

    /// Hands the dense run over whole with its kind, leaving the object none.
    pub(crate) fn take_dense_run(&mut self) -> Option<(Elements, u8)> {
        if !self.elements.is_dense() {
            return None;
        }
        let taken = (
            std::mem::replace(&mut self.elements, Elements::NONE),
            self.elements_kind,
        );
        self.elements_kind = kind::NONE;
        Some(taken)
    }

    /// Installs a run another object gave up ([`Object::take_dense_run`]) as a fresh array's.
    pub(crate) fn install_taken_run(&mut self, (elements, kind): (Elements, u8)) {
        debug_assert!(
            self.elements.is_none(),
            "a run is given to an array without one"
        );
        self.elements = elements;
        self.elements_kind = kind;
    }

    pub(crate) fn clear_elements(&mut self) {
        self.elements_kind = kind::NONE;
        self.elements = Elements::NONE;
    }

    /// Marks the run a mapped `arguments` object's ([`kind::MAPPED`]).
    pub(crate) fn map_elements(&mut self) {
        if self.elements.is_dense() {
            self.set_kind(kind::MAPPED);
        }
    }

    pub(crate) fn make_elements_sparse(&mut self) {
        self.set_kind(kind::DICTIONARY);
        self.elements.make_sparse();
        self.note_owns();
    }

    /// Every value the object holds itself, for the card verifier, sparse elements left out.
    pub(crate) fn held_values(&self) -> impl Iterator<Item = (bool, u32, Value)> + '_ {
        let elements: &[Value] = self.elements.dense_values().unwrap_or(&[]);
        self.slots()
            .iter()
            .enumerate()
            .map(|(at, &value)| (false, at as u32, value))
            .chain(
                elements
                    .iter()
                    .enumerate()
                    .map(|(at, &value)| (true, at as u32, value)),
            )
    }

    /// Where the spilled run begins and how many slots the record holds itself.
    pub(crate) fn spilled_at(&self) -> (*const Value, u32) {
        (
            self.slots().spilled.pointer.as_ptr(),
            self.slots().inline.len() as u32,
        )
    }

    /// A slot read through a run already in hand ([`Object::spilled_at`]).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn slot_through(&self, run: *const Value, index: u32) -> Value {
        let inline = self.slots().inline.len();
        if (index as usize) < inline {
            return self.slots().inline[index as usize];
        }
        let at = index as usize - inline;
        // SAFETY: a run's count is the low half of the word before its first value, a cell's, or
        // the static header's for none, and its values follow. A run is the collector's to free,
        // and no collection runs during a build.
        unsafe {
            let count = run.cast::<u64>().sub(1).read() as u32 as usize;
            if at < count {
                run.add(at).read()
            } else {
                Value::UNDEFINED
            }
        }
    }

    /// The value in a slot.
    #[must_use]
    pub fn slot(&self, index: u32) -> Value {
        self.slots()
            .get(index as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    }

    /// Writes a slot, growing the run if the shape outgrew it, firing a watched slot.
    ///
    /// A store and two tests in line, the rest out of line ([`watch`]).
    ///
    /// [`watch`]: super::watch
    #[inline(always)]
    pub fn set_slot(&mut self, index: u32, value: Value) {
        if !self.watched() && (index as usize) < self.slots().capacity() {
            self.slots_mut().inline_mut()[index as usize] = value;
            return;
        }
        self.set_slot_slow(index, value);
    }

    /// The rest of [`Object::set_slot`], for watched objects and spilled slots.
    #[inline(never)]
    fn set_slot_slow(&mut self, index: u32, value: Value) {
        let watched = self.watched();
        let place: *const u8 = std::ptr::from_ref(self).cast();
        let slots = self.slots_mut();
        if slots.len() <= index as usize {
            slots.resize(index as usize + 1, Value::UNDEFINED);
        }
        let slot = &mut slots[index as usize];
        // Writing the value a slot holds changes nothing folded from it.
        if watched && slot.bits() != value.bits() {
            super::watch::note_written(place, index, *slot);
        }
        *slot = value;
    }

    /// How much memory the object occupies, its record, and the runs and table it holds.
    #[must_use]
    pub fn memory(&self) -> usize {
        size_of_val(self) + self.memory_outside()
    }

    /// What the object holds outside its record, spilled slots, elements, table and a generator's
    /// frame.
    #[must_use]
    pub(crate) fn memory_outside(&self) -> usize {
        let table = match *self.data() {
            ObjectData::Table { table, .. } => {
                super::ordered::Table::at(table).map_or(0, super::ordered::Table::memory)
            }
            ObjectData::Generator { frame, .. } => {
                crate::generator::GeneratorFrame::at(frame).bytes()
            }
            _ => 0,
        };
        self.slots().memory() + self.elements.memory() + table
    }
}

#[cfg(test)]
mod layout {
    use super::*;

    /// A heap of one object for the tests, cells dropped before their runs.
    struct Heap {
        cells: crate::heap::cells::Cells<Object>,
        runs: crate::heap::runs::RunsHeap,
        id: ObjectId,
    }

    impl Heap {
        fn new() -> Self {
            let (mut cells, runs) = (
                crate::heap::cells::Cells::new(),
                crate::heap::runs::RunsHeap::new(),
            );
            cells.set_runs(runs.pointer());
            let id = made(&mut cells, ShapeId::NONE, contract::Capacity::full(3));
            Self { cells, runs, id }
        }

        fn object(&mut self) -> &mut Object {
            let _ = &self.runs;
            self.cells.get_mut(self.id)
        }
    }

    /// A fresh record of `capacity` slots, as the engine makes one.
    pub(super) fn made(
        cells: &mut crate::heap::cells::Cells<Object>,
        shape: ShapeId,
        capacity: contract::Capacity,
    ) -> ObjectId {
        let (id, address) = cells.alloc_raw(capacity.granules());
        // SAFETY: a fresh cell of the record's size, read by nothing before this.
        unsafe { Object::write(address, shape, capacity, ObjectData::ORDINARY) };
        id
    }

    /// A run's values as the engine holds them, a double run's words made values.
    fn values_of(elements: &Elements) -> Option<Vec<Value>> {
        match elements.view() {
            ElementsRef::Dense(values) => Some(values.to_vec()),
            ElementsRef::Doubles(words) => {
                Some(words.iter().map(|&word| double_value(word)).collect())
            }
            ElementsRef::None | ElementsRef::Sparse(_) => None,
        }
    }

    fn pop_present(object: &mut Object) -> Option<Value> {
        let values = values_of(&object.elements)?;
        let last = *values.last()?;
        if last.is_empty() {
            return None;
        }
        object.dense_truncate(values.len() - 1).then_some(last)
    }

    /// Whether the kind admits every value the run holds, doubles exactly where the kind is.
    fn kind_holds(object: &Object) -> bool {
        let represented = !object.elements.is_dense()
            || object.elements.is_double() == kind::is_double(object.elements_kind());
        represented
            && match values_of(&object.elements) {
                Some(values) => {
                    kind::join(object.elements_kind(), kind::of_all(&values))
                        == object.elements_kind()
                }
                None => !kind::is_dense(object.elements_kind()),
            }
    }

    #[test]
    fn an_append_into_room_keeps_a_double_run_one() {
        let mut heap = Heap::new();
        let object = heap.object();
        object.install_dense(Vec::with_capacity(4));
        object.elements.mark_double(true);
        assert!(object.elements.push_within_capacity(Value::double(1.5)));
        assert!(object.elements.push_within_capacity(Value::int(2)));
        assert!(object.elements.is_double());
        assert_eq!(
            values_of(&object.elements).unwrap(),
            [Value::double(1.5), Value::int(2)]
        );
    }

    #[test]
    fn a_run_is_installed_under_the_narrowest_kind_of_what_it_holds() {
        let mut heap = Heap::new();
        let object = heap.object();
        assert_eq!(object.elements_kind(), kind::NONE);
        let empty = Vec::with_capacity(8);
        let reserved = empty.capacity();
        object.install_dense(empty);
        assert_eq!(object.elements_kind(), kind::PACKED_SMI);
        assert_eq!(object.elements.capacity(), reserved);

        object.install_dense(vec![
            Value::EMPTY,
            Value::int(i32::MIN),
            Value::int(i32::MAX),
        ]);
        assert_eq!(object.elements_kind(), kind::HOLEY_SMI);
        // A number that is no word makes a double run where runs hold doubles' own bits.
        let number = if raw_doubles() {
            kind::PACKED_DOUBLE
        } else {
            kind::PACKED_NUMBER
        };
        for (value, wanted) in [
            (Value::double(1.5), number),
            (Value::double(-0.0), number),
            (Value::NAN, number),
            (Value::double(f64::INFINITY), number),
            (Value::TRUE, kind::PACKED),
            (Value::UNDEFINED, kind::PACKED),
            (Value::object(1), kind::PACKED),
        ] {
            object.install_dense(vec![Value::int(1), value]);
            assert_eq!(object.elements_kind(), wanted, "{:x}", value.bits());
            object.install_dense(vec![Value::int(1), Value::EMPTY, value]);
            assert_eq!(object.elements_kind(), wanted | 1, "{:x}", value.bits());
            assert_eq!(values_of(&object.elements).unwrap()[2].bits(), value.bits());
        }
    }

    #[test]
    fn a_kind_only_widens_and_a_miss_widens_nothing() {
        let mut heap = Heap::new();
        let object = heap.object();
        assert!(!object.dense_define(DENSE_GAP_LIMIT, Value::object(1)));
        assert_eq!(object.elements_kind(), kind::NONE);
        assert!(object.dense_define(2, Value::int(3)));
        assert_eq!(
            values_of(&object.elements).unwrap(),
            &[Value::EMPTY, Value::EMPTY, Value::int(3)]
        );
        assert_eq!(object.elements_kind(), kind::HOLEY_SMI);
        assert!(!object.dense_overwrite(0, Value::object(1)));
        assert!(!object.dense_overwrite(3, Value::object(1)));
        assert!(!object.dense_define(MAX_DENSE, Value::object(1)));
        assert!(object.dense_splice(1..4, &[Value::object(1)]).is_none());
        assert_eq!(
            object.elements_kind(),
            kind::HOLEY_SMI,
            "a refused write widens nothing"
        );
        // A fraction makes a double run where runs hold doubles' own bits.
        let number = if raw_doubles() {
            kind::PACKED_DOUBLE
        } else {
            kind::PACKED_NUMBER
        };
        assert!(object.dense_define(0, Value::int(1)));
        assert!(object.dense_fill_hole(1, Value::double(0.5)));
        assert_eq!(
            object.elements_kind(),
            number | 1,
            "a filled hole leaves the run holey"
        );
        assert!(object.dense_overwrite(0, Value::int(7)));
        assert_eq!(
            object.elements_kind(),
            number | 1,
            "an int32 narrows nothing"
        );
        assert!(object.dense_overwrite(0, Value::object(1)));
        assert_eq!(object.elements_kind(), kind::HOLEY);
        assert!(kind_holds(object));
        object.clear_elements();
        assert_eq!(object.elements_kind(), kind::NONE);
        object.dense_append(Value::int(1));
        assert_eq!(object.elements_kind(), kind::PACKED_SMI);
        assert!(object.dense_push(Value::double(2.5)));
        assert_eq!(object.elements_kind(), number);
        assert!(object.dense_delete(0));
        assert_eq!(object.elements_kind(), number | 1);
        assert!(kind_holds(object));
    }

    #[test]
    fn a_run_never_grows_past_the_most_a_dense_one_holds_short_of_what_it_was_asked() {
        // At the limit a splice is refused rather than written past the run's room, and more than
        // a run holds is installed as a map, whose header no kind bit is in.
        let mut heap = Heap::new();
        let object = heap.object();
        let most = MAX_DENSE as usize;
        object.install_dense(vec![Value::int(0); most - 1]);
        assert!(
            object
                .dense_splice(0..0, &[Value::int(1), Value::int(2)])
                .is_none()
        );
        assert_eq!(
            object.dense_len(),
            most - 1,
            "a refused splice wrote nothing"
        );
        assert!(object.dense_splice(0..0, &[Value::int(1)]).is_some());
        assert_eq!(object.dense_len(), most);
        assert!(object.elements.capacity() >= most);
        assert!(!object.dense_push(Value::int(1)));
        // Holes but for the last, so the map holds one entry where a run could hold none.
        let mut values = vec![Value::EMPTY; most + 1];
        values[most] = Value::int(3);
        let past = heap.object();
        past.install_dense(values);
        assert!(past.elements.is_sparse());
        assert_eq!(past.elements_kind(), kind::DICTIONARY);
        assert_eq!(past.elements.get(most as u32), Some(Value::int(3)));
        let from = heap.object();
        from.install_dense_from(
            (0..most + 1).map(|at| {
                if at == most {
                    Value::int(4)
                } else {
                    Value::EMPTY
                }
            }),
            kind::HOLEY_SMI,
        );
        assert!(from.elements.is_sparse());
        assert_eq!(from.elements.len(), 1);
        assert_eq!(from.elements.get(most as u32), Some(Value::int(4)));
    }

    #[test]
    fn bulk_writes_and_a_sparse_map_keep_the_kind() {
        let mut heap = Heap::new();
        let object = heap.object();
        object.install_dense(vec![Value::int(1), Value::int(2)]);
        assert!(object.dense_extend(&[Value::int(3)]));
        assert_eq!(object.elements_kind(), kind::PACKED_SMI);
        let taken = object.dense_splice(0..2, &[Value::double(0.5)]).unwrap();
        assert_eq!(taken[..], [Value::int(1), Value::int(2)]);
        // A fraction makes a double run where runs hold doubles' own bits.
        let number = if raw_doubles() {
            kind::PACKED_DOUBLE
        } else {
            kind::PACKED_NUMBER
        };
        assert_eq!(object.elements_kind(), number);
        assert!(object.dense_unshift(&[Value::TRUE]));
        assert_eq!(object.elements_kind(), kind::PACKED);
        assert_eq!(pop_present(object), Some(Value::int(3)));
        assert_eq!(
            object.elements_kind(),
            kind::PACKED,
            "removing narrows nothing"
        );
        object.presize(10);
        assert_eq!(object.elements_kind(), kind::HOLEY);
        assert!(kind_holds(object));
        object.make_elements_sparse();
        assert_eq!(object.elements_kind(), kind::DICTIONARY);
        assert!(!object.dense_push(Value::int(1)));
        assert!(!object.dense_extend(&[Value::int(1)]));
        assert!(object.dense_splice(0..0, &[]).is_none());
        assert_eq!(object.elements_kind(), kind::DICTIONARY);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn a_run_grows_while_it_is_the_smaller_and_a_map_comes_back_once_it_is_not() {
        let mut heap = Heap::new();
        let object = heap.object();
        // Filled from the front, a run grows past where it once stopped.
        for index in 0..(1 << 21) {
            assert!(
                object.dense_define(index, Value::int(1)),
                "a run filled in order stays a run at {index}"
            );
        }
        // A run with one element in it does not grow to sixty thousand holes.
        let mut heap = Heap::new();
        let sparse = heap.object();
        assert!(sparse.dense_define(0, Value::int(1)));
        for index in (1..60).map(|at| at * 1000) {
            if !sparse.dense_define(index, Value::int(1)) {
                sparse.make_elements_sparse();
                break;
            }
        }
        assert!(
            sparse.elements.is_sparse(),
            "a run mostly holes becomes a map"
        );
        // A map filled in until a run would hold it as cheaply is a run again.
        let mut heap = Heap::new();
        let map = heap.object();
        map.install_dense(vec![Value::int(0)]);
        map.make_elements_sparse();
        let ElementsMut::Sparse(entries) = map.elements.view_mut() else {
            panic!("a map")
        };
        for index in 1..64 {
            entries.insert(
                index * 2,
                SparseElement {
                    value: Value::int(1),
                    setter: Value::EMPTY,
                    attributes: Attributes::DEFAULT,
                },
            );
        }
        assert!(
            map.densify(Some(128)),
            "sixty-four of a hundred and twenty-eight is a run"
        );
        assert_eq!(map.elements.dense_values().map(<[Value]>::len), Some(127));
        assert_eq!(map.elements_kind(), kind::HOLEY_SMI);
        assert_eq!(dictionary_words(64), 384);
    }

    #[test]
    fn a_word_is_held_as_a_value_and_any_other_number_as_its_double() {
        use kind::{
            ANY_CLASS, DICTIONARY, HOLEY, HOLEY_CLASS, HOLEY_DOUBLE, HOLEY_NUMBER, HOLEY_SMI,
            PACKED, PACKED_DOUBLE, PACKED_NUMBER, PACKED_SMI, VALUE_CLASS, classes, is_holey, mask,
            of_where, packed,
        };
        for (value, raw) in [
            (Value::number(4_294_967_295.0), PACKED_NUMBER),
            (Value::number(-2_147_483_649.0), PACKED_NUMBER),
            (Value::number(1_099_511_627_776.0 * 3.0), PACKED_NUMBER),
            (Value::double(1.5), PACKED_DOUBLE),
            (Value::NAN, PACKED_DOUBLE),
            (Value::double(f64::INFINITY), PACKED_DOUBLE),
            (Value::double(-0.0), PACKED_DOUBLE),
            (Value::int(7), PACKED_SMI),
            (Value::TRUE, PACKED),
        ] {
            assert_eq!(of_where(value, true), raw, "{:x}", value.bits());
            assert_eq!(
                of_where(value, false),
                if raw == PACKED_DOUBLE {
                    PACKED_NUMBER
                } else {
                    raw
                },
                "{:x}",
                value.bits()
            );
        }
        for kind in [
            PACKED_SMI,
            HOLEY_SMI,
            PACKED_NUMBER,
            HOLEY_NUMBER,
            PACKED_DOUBLE,
            HOLEY_DOUBLE,
            PACKED,
            HOLEY,
        ] {
            assert_eq!(
                mask(classes(kind)) & !(1 << packed(kind)),
                u32::from(is_holey(kind)) << kind,
                "{kind}"
            );
            assert_eq!(classes(kind) & HOLEY_CLASS != 0, is_holey(kind));
        }
        assert_eq!(classes(DICTIONARY), VALUE_CLASS | HOLEY_CLASS);
        assert_eq!(
            mask(ANY_CLASS),
            (u32::from(PACKED_SMI)..=u32::from(HOLEY)).fold(0, |mask, kind| mask | 1 << kind)
        );
    }

    #[test]
    fn a_run_of_numbers_admits_any_number_held_either_way() {
        use kind::{HOLEY_DOUBLE, PACKED, PACKED_DOUBLE, PACKED_NUMBER, PACKED_SMI, admits};
        let (word, fraction) = (Value::number(-1e300), Value::number(-1.5));
        for of in [PACKED_NUMBER, PACKED_DOUBLE] {
            assert!(admits(of, &[word, fraction, Value::int(3)]), "{of}");
            assert!(!admits(of, &[fraction, Value::EMPTY]), "{of}: the hole");
            assert!(!admits(of, &[Value::NULL]), "{of}: no number");
        }
        assert!(admits(HOLEY_DOUBLE, &[fraction, Value::EMPTY]));
        assert!(!admits(PACKED_SMI, &[word]));
        assert!(admits(PACKED, &[Value::NULL, fraction]));
    }

    #[test]
    fn the_join_is_the_narrowest_kind_admitting_both() {
        use kind::{
            DICTIONARY, HOLEY, HOLEY_DOUBLE, HOLEY_NUMBER, HOLEY_SMI, MAPPED, NONE, PACKED,
            PACKED_DOUBLE, PACKED_NUMBER, PACKED_SMI, is_dense, join,
        };
        for a in [
            NONE,
            PACKED_SMI,
            HOLEY_SMI,
            PACKED_NUMBER,
            HOLEY_NUMBER,
            PACKED_DOUBLE,
            HOLEY_DOUBLE,
            PACKED,
            HOLEY,
            DICTIONARY,
        ] {
            assert_eq!(join(a, a), a);
            assert_eq!(join(a, NONE), a);
            assert_eq!(join(a, DICTIONARY), DICTIONARY);
            for b in [
                PACKED_SMI,
                HOLEY_SMI,
                PACKED_NUMBER,
                HOLEY_NUMBER,
                PACKED_DOUBLE,
                HOLEY_DOUBLE,
                PACKED,
                HOLEY,
            ] {
                assert_eq!(join(a, b), join(b, a));
                assert_eq!(join(join(a, b), b), join(a, b));
            }
        }
        assert_eq!(join(PACKED_SMI, PACKED_NUMBER), PACKED_NUMBER);
        assert_eq!(join(HOLEY_SMI, PACKED_NUMBER), HOLEY_NUMBER);
        assert_eq!(join(PACKED_NUMBER, PACKED), PACKED);
        assert_eq!(join(HOLEY_NUMBER, PACKED_SMI), HOLEY_NUMBER);
        assert_eq!(
            join(PACKED_NUMBER, HOLEY_DOUBLE),
            HOLEY_DOUBLE,
            "a fraction makes a run of words a double one"
        );
        assert_eq!(join(PACKED_DOUBLE, PACKED), PACKED);
        assert_eq!(
            join(MAPPED, PACKED),
            MAPPED,
            "a mapped run stays one whatever is stored"
        );
        assert_eq!(join(DICTIONARY, MAPPED), MAPPED);
        assert!(!is_dense(MAPPED) && !is_dense(DICTIONARY) && !is_dense(NONE));
    }

    #[test]
    fn the_descriptors_own_their_buffers() {
        let mut heap = Heap::new();
        let object = heap.object();
        assert!(
            object.elements.is_none()
                && !object.elements.is_dense()
                && !object.elements.is_sparse()
        );
        for n in 0..40 {
            object.dense_append(Value::int(n));
        }
        assert_eq!(object.dense_len(), 40);
        assert!(
            object.dense_append_reserved(40, Value::int(40)) || object.dense_push(Value::int(40))
        );
        assert_eq!(
            object
                .dense_splice(2..5, &[Value::double(0.5)])
                .map(|taken| taken.len()),
            Some(3)
        );
        assert!(object.dense_overwrite(0, Value::int(7)));
        assert!(object.dense_delete(1));
        assert!(object.dense_fill_hole(1, Value::int(9)));
        assert_eq!(object.dense_shift(), Some(Value::int(7)));
        assert!(object.dense_unshift(&[Value::int(1), Value::int(2)]));
        assert!(object.dense_truncate(10));
        let last = values_of(&object.elements).unwrap().last().copied();
        assert_eq!(object.dense_pop(), last);
        let before: Vec<Value> = values_of(&object.elements).unwrap();
        object.make_elements_sparse();
        assert!(object.elements.is_sparse());
        for (index, value) in before.iter().enumerate() {
            assert_eq!(object.elements.get(index as u32), Some(*value));
        }
        object.elements.sparse_mut().unwrap().remove(&0);
        assert_eq!(object.elements.len() as usize, before.len() - 1);
        object.install_dense(vec![Value::int(1); 3]);
        object.clear_elements();
        assert!(object.elements.is_none());

        let slots = object.slots_mut();
        slots.resize(40, Value::UNDEFINED);
        slots[39] = Value::int(39);
        assert_eq!(slots[39], Value::int(39));
        slots.release();
        assert_eq!(slots.len(), slots.capacity());
    }

    #[test]
    fn what_an_object_costs() {
        println!("record      {} and 8 a slot", size_of::<ObjectHead>());
        println!("  shape     {}", size_of::<ShapeId>());
        println!("  spilled   {}", size_of::<Values>());
        println!("  elements  {}", size_of::<Elements>());
        println!("  data      {}", size_of::<ObjectData>());
    }

    #[test]
    fn a_handle_becomes_the_address_generated_code_expects() {
        let mut cells = crate::heap::cells::Cells::<Object>::new();
        let forms = [contract::Capacity::full, contract::Capacity::compact];
        let ids: Vec<_> = (0..20u8)
            .map(|n| (forms[usize::from(n % 2)])(n / 2))
            .map(|capacity| {
                (
                    made(
                        &mut cells,
                        ShapeId::from_raw(u32::from(capacity.slots())),
                        capacity,
                    ),
                    capacity,
                )
            })
            .collect();
        for (id, capacity) in ids {
            let object = cells.get(id);
            let at = std::ptr::from_ref(object).cast::<u8>() as usize;
            assert_eq!(
                at,
                cells.cage_base() + (id.raw() as usize) * crate::heap::cage::GRANULE,
                "handle {id:?} to address"
            );
            assert_eq!(
                size_of_val(object),
                capacity.inline_at() + 8 * usize::from(capacity.slots()),
                "the record's size"
            );
            assert_eq!(
                size_of_val(object),
                8 * capacity.granules() as usize,
                "the cell's size"
            );
            assert_eq!(object.capacity(), capacity);
            assert_eq!(object.slots().capacity(), usize::from(capacity.slots()));
            assert_eq!(
                std::ptr::from_ref(&object.shape) as usize,
                at + contract::OBJECT_SHAPE,
                "where the layout is"
            );
            if !capacity.is_compact() {
                assert_eq!(
                    std::ptr::from_ref(object.data()) as usize,
                    at + contract::OBJECT_DATA,
                    "where the data is"
                );
            }
            assert!(matches!(
                object.data(),
                ObjectData::Ordinary {
                    class: HostClass::NONE,
                    ..
                }
            ));
            assert_eq!(
                std::ptr::from_ref(&object.elements) as usize,
                at + contract::OBJECT_ELEMENTS,
                "where the elements are"
            );
            assert_eq!(
                std::ptr::from_ref(&object.slots().spilled) as usize,
                at + capacity.spilled_at(),
                "where the run is"
            );
            for slot in 0..usize::from(capacity.slots()) {
                let contract::SlotPlace::Record(offset) =
                    contract::slot_place(slot as u32, capacity)
                else {
                    panic!("slot {slot} is below the capacity")
                };
                assert_eq!(
                    std::ptr::from_ref(&object.slots()[slot]) as usize,
                    at + offset as usize,
                    "where value {slot} is"
                );
            }
        }
    }

    #[test]
    fn a_cache_index_becomes_the_address_generated_code_expects() {
        let lines = vec![std::cell::Cell::new(crate::bytecode::Cache::EMPTY); 6];
        let base = std::ptr::from_ref(&lines[0]) as usize;
        let apart = size_of::<std::cell::Cell<crate::bytecode::Cache>>();
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(base + index * apart, std::ptr::from_ref(line) as usize);
            // Compiled code reads a `Cell<Cache>` as a `Cache`, which `repr(transparent)` allows.
            assert_eq!(apart, size_of::<crate::bytecode::Cache>());
            assert_eq!(
                align_of::<std::cell::Cell<crate::bytecode::Cache>>(),
                align_of::<crate::bytecode::Cache>()
            );
            for offset in [
                std::mem::offset_of!(crate::bytecode::Cache, shape),
                std::mem::offset_of!(crate::bytecode::Cache, slot),
                std::mem::offset_of!(crate::bytecode::Cache, holder),
            ] {
                assert!(
                    offset + 4 <= apart,
                    "field at {offset} is inside a line of {apart}"
                );
            }
        }
    }

    #[test]
    fn an_absent_holder_is_all_ones() {
        assert_eq!(size_of::<ObjectId>(), 4);
        assert_eq!(size_of::<ShapeId>(), 4);
        assert_eq!(ObjectId::NONE.raw(), 0xffff_ffff);
        assert_eq!(ShapeId::NONE.raw(), 0xffff_ffff);
    }
}

#[cfg(test)]
mod size_tests {
    use super::*;

    #[test]
    fn a_blank_object_is_the_words_generated_code_writes() {
        let mut cells = crate::heap::cells::Cells::<Object>::new();
        let capacity = contract::Capacity::full(3);
        let id = layout::made(&mut cells, ShapeId::from_raw(7), capacity);
        let blank = cells.get(id);
        let words: [u64; 8] = [
            capacity.head_word(7),
            Elements::NONE.word(),
            0,
            0,
            Values::EMPTY.pointer.as_ptr() as u64,
            contract::UNDEFINED,
            contract::UNDEFINED,
            contract::UNDEFINED,
        ];
        assert_eq!(
            words[0],
            7 | 1 << (8 * contract::OBJECT_FORM as u32 + contract::OBJECT_EXTENSIBLE_BIT)
                | 3 << (8 * contract::OBJECT_CAPACITY)
        );
        // Word 0, the layout, then the form, the flags, the elements kind and the capacity.
        let head = u64::from(blank.shape.raw())
            | u64::from(blank.form) << (8 * contract::OBJECT_FORM)
            | u64::from(blank.flags) << (8 * contract::OBJECT_FLAGS)
            | u64::from(blank.elements_kind) << (8 * contract::OBJECT_ELEMENTS_KIND)
            | u64::from(blank.capacity) << (8 * contract::OBJECT_CAPACITY);
        assert_eq!(head, words[0]);
        // Word 1, no elements. 2 to 3, ordinary data, whose tag is zero and which holds nothing
        // else. 4, the spilled run, the static empty one. Then the slots.
        assert_eq!(blank.elements.word(), words[1]);
        assert!(matches!(blank.data(), ObjectData::Ordinary { .. }));
        assert_eq!(u64::from(ObjectData::ORDINARY_TAG), words[2]);
        assert_eq!(blank.slots().spilled.pointer.as_ptr() as u64, words[4]);
        let inline: Vec<u64> = blank
            .slots()
            .inline
            .iter()
            .map(|value| value.bits())
            .collect();
        assert_eq!(inline, words[5..]);
    }

    #[test]
    fn a_blank_compact_object_is_the_words_generated_code_writes() {
        let mut cells = crate::heap::cells::Cells::<Object>::new();
        let capacity = contract::Capacity::compact(2);
        let id = layout::made(&mut cells, ShapeId::from_raw(7), capacity);
        let blank = cells.get(id);
        assert!(blank.compact() && blank.extensible());
        let head = u64::from(blank.shape.raw())
            | u64::from(blank.form) << (8 * contract::OBJECT_FORM)
            | u64::from(blank.flags) << (8 * contract::OBJECT_FLAGS)
            | u64::from(blank.elements_kind) << (8 * contract::OBJECT_ELEMENTS_KIND)
            | u64::from(blank.capacity) << (8 * contract::OBJECT_CAPACITY);
        assert_eq!(head, capacity.head_word(7));
        assert_eq!(
            head >> (8 * contract::OBJECT_FORM as u32 + contract::OBJECT_COMPACT_BIT) & 1,
            1
        );
        assert_eq!(
            Object::SIZING.of(head),
            4 + 2,
            "four granules of head and a slot each"
        );
        assert_eq!(
            Object::SIZING.of(contract::Capacity::full(2).head_word(7)),
            5 + 2
        );
        let at = std::ptr::from_ref(blank).cast::<u8>() as usize;
        assert_eq!(
            std::ptr::from_ref(&blank.slots().spilled) as usize,
            at + contract::COMPACT_SPILLED
        );
        assert_eq!(
            std::ptr::from_ref(&blank.slots()[0]) as usize,
            at + contract::COMPACT_INLINE
        );
        assert_eq!(
            blank.slots().spilled.pointer.as_ptr(),
            Values::EMPTY.pointer.as_ptr()
        );
        assert!(
            blank
                .slots()
                .inline
                .iter()
                .all(|value| value.is_undefined())
        );
        assert!(matches!(
            blank.data(),
            ObjectData::Ordinary {
                class: HostClass::NONE,
                ..
            }
        ));
        assert_eq!(
            size_of::<CompactHead>(),
            32,
            "a compact record's head is a word shorter"
        );
    }

    #[test]
    fn a_record_is_what_its_fields_are() {
        assert_eq!(
            size_of::<ObjectHead>(),
            40,
            "the record's head is a memory decision"
        );
        eprintln!(
            "head {}  shape {}  Elements {}  ObjectData {}  Values {}  Value {}",
            size_of::<ObjectHead>(),
            size_of::<ShapeId>(),
            size_of::<Elements>(),
            size_of::<ObjectData>(),
            size_of::<Values>(),
            size_of::<Value>(),
        );
    }
}

/// A vacated object has no shape, so every property path rejects it.
impl crate::heap::arena::Vacant for Object {
    /// Field by field, since only three fields own anything.
    fn vacate(&mut self) {
        self.shape = ShapeId::NONE;
        self.set_watched(false);
        self.slots_mut().release();
        self.elements = Elements::NONE;
        if !self.compact() {
            *self.data_mut() = ObjectData::ORDINARY;
        }
    }
    /// A shapeless object owns no allocation.
    const INERT: bool = true;
}

impl crate::heap::arena::Vacant for Symbol {
    fn vacate(&mut self) {
        *self = Self {
            description: None,
            well_known: false,
            private: false,
            registered: false,
        };
    }
    const INERT: bool = true;
}
