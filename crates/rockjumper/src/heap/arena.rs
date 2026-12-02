// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A slab of one kind of thing, addressed by `u32`.
//!
//! [`Arena::get`] is one load with no bounds or vacancy check, which is all the `unsafe` here. It
//! is sound because the slab never shrinks and a vacated slot keeps a valid empty value
//! ([`Vacant`]), guard builds rejecting stale reads. Allocation scans the vacancy bitmap from a
//! cursor the sweep resets.

use std::fmt;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ops::{Index, IndexMut};
use std::sync::atomic::{AtomicU64, Ordering};

use super::reserve::Reserve;

/// A typed index into one of the engine's tables.
///
/// The `T` is a marker, an object's id cannot stand for a string's, even though both are a `u32`
/// at run time.
#[repr(transparent)]
pub struct Id<T: ?Sized> {
    index: u32,
    marker: PhantomData<fn(&T)>,
}

impl<T: ?Sized> Default for Id<T> {
    /// [`Id::NONE`].
    // Written out, since a derive would require `T: Default`.
    fn default() -> Self {
        Self::NONE
    }
}

impl<T: ?Sized> Id<T> {
    /// The index that means "nothing here".
    pub const NONE: Self = Self {
        index: u32::MAX,
        marker: PhantomData,
    };

    /// Builds an id from a raw index, the engine's own, naming only slots it has.
    ///
    /// Not public, since reads through an id are unchecked ([`Arena::get`]). A host asks
    /// [`Arena::id_of`] or [`Value::as_object`] and its kin.
    ///
    /// [`Value::as_object`]: crate::Value::as_object
    #[inline]
    #[must_use]
    pub(crate) const fn from_raw(index: u32) -> Self {
        Self {
            index,
            marker: PhantomData,
        }
    }

    /// The raw index, for a `Value` or a side table.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.index
    }

    /// Whether this refers to something.
    #[inline]
    #[must_use]
    pub const fn is_some(self) -> bool {
        self.index != u32::MAX
    }

    /// Whether this is [`Id::NONE`].
    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.index == u32::MAX
    }
}

// Derived implementations would demand `T: Clone` and the rest, which is wrong, an `Id` is a `u32`
// whatever it points at.
impl<T: ?Sized> Clone for Id<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized> Copy for Id<T> {}

impl<T: ?Sized> PartialEq for Id<T> {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
    }
}

impl<T: ?Sized> Eq for Id<T> {}

impl<T: ?Sized> std::hash::Hash for Id<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u32(self.index);
    }
}

impl<T: ?Sized> PartialOrd for Id<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<T: ?Sized> Ord for Id<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.index.cmp(&other.index)
    }
}

impl<T: ?Sized> fmt::Debug for Id<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("#none")
        } else {
            write!(f, "#{}", self.index)
        }
    }
}

/// What a value leaves behind when the collector takes its slot away.
///
/// A slot is the bare value, so reads need no tag test. A freed slot keeps an owning-nothing,
/// recognizable empty form, and a bitmap beside the slab records which are vacant.
pub(crate) trait Vacant {
    /// Releases what the value owns and leaves the empty form behind.
    fn vacate(&mut self);

    /// Whether the empty form owns nothing, so writing over it need not drop it.
    ///
    /// That keeps `Arena::alloc_reused` call-free for the dispatch chain. Forms holding an `Rc` say
    /// `false`.
    const INERT: bool = false;
}

/// Where a slab is, its slot stride, and the value's offset in a slot.
///
/// For the second tier, which turns handles into addresses itself, every number asked of Rust.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Where {
    /// The first slot's address, good while nothing grows the slab.
    pub base: usize,
    /// How many bytes apart two slots are.
    pub stride: usize,
    /// How many bytes into a slot the value begins.
    pub value: usize,
}

/// How much address space a slab reserves the first time it outgrows its starting room.
///
/// Reserved, not committed, so the slab never moves again, sparing doubling copies and keeping
/// [`Where`] addresses valid. Asked only past [`PIN_ABOVE`], so small engines reserve nothing.
/// Room for more of each kind than a four-gigabyte heap of the smallest such records could hold.
pub(crate) const PINNED_BYTES: usize = 16 << 30;

/// How large a slab must be before it is worth pinning. See [`PINNED_BYTES`].
const PIN_ABOVE: usize = 1 << 20;

/// A growable slab of `T`, with a free list and a collector's mark bitmap.
pub(crate) struct Arena<T: Vacant> {
    slots: Vec<MaybeUninit<T>, Reserve>,
    /// One bit per slot holding the vacant form, the free list itself. See [`Vacant`].
    ///
    /// A word answers sixty-four slots at once.
    vacant: Vec<u64>,
    /// Where the next search for a vacated slot begins, everything below being taken.
    ///
    /// A sweep resets it, so the scan crosses the map once per collection.
    next: u32,
    /// How many slots hold something.
    live: u32,
    /// One bit per slot, set by marking, sticky between major collections.
    ///
    /// So a minor collection's walk stops at old cells. Atomic for parallel marking
    /// ([`Arena::mark`]), otherwise reached through `get_mut`.
    marks: Vec<AtomicU64>,
    /// One bit per slot filled since the last collection. A minor collection sweeps exactly these.
    young: Vec<u64>,
    /// Whether the slab has grown to its reservation and never moves again ([`PINNED_BYTES`]).
    pinned: bool,
    /// One bit per slot handed out mutably since the last collection, the write barrier.
    ///
    /// `Arena::get_mut` is the single funnel, so this over-approximates by recording any mutable
    /// access.
    dirty: Vec<u64>,
    /// One byte per slot written by generated code's stores, the second tier's write barrier.
    ///
    /// A byte, so the store is three instructions and no read.
    cards: Vec<u8, Reserve>,
}

/// What a read of a freed handle does when anything is watching.
///
/// [`Vacant`] makes such a read safe, and debug builds or `arena-guard` also catch it, as
/// `TEST262_GC_STRESS=1` runs want.
macro_rules! guard {
    ($arena:expr, $id:expr) => {
        #[cfg(any(debug_assertions, feature = "arena-guard"))]
        assert!(
            $arena.holds($id),
            "{:?} does not point at a live {}",
            $id,
            std::any::type_name::<T>()
        );
    };
}

/// Sets one bit, the map sized by [`Arena::alloc`].
///
/// A checked `get_mut`, since a bounds check's panic call would sit on the write barrier.
#[inline]
fn set_bit(bits: &mut [u64], index: u32) {
    if let Some(word) = bits.get_mut(index as usize / 64) {
        *word |= 1u64 << (index % 64);
    }
}

/// Makes room for every slot the slab has.
#[inline]
fn fit_bits(bits: &mut Vec<u64>, slots: usize) {
    let wanted = slots.div_ceil(64) + 1;
    if bits.len() < wanted {
        bits.resize(wanted, 0);
    }
}

/// Makes room in the marks for every slot the slab has.
#[inline]
fn fit_marks(marks: &mut Vec<AtomicU64>, slots: usize) {
    let wanted = slots.div_ceil(64) + 1;
    if marks.len() < wanted {
        marks.resize_with(wanted, || AtomicU64::new(0));
    }
}

/// Clears one mark, if the map reaches that far.
#[inline]
fn clear_mark(marks: &mut [AtomicU64], index: u32) {
    if let Some(word) = marks.get_mut(index as usize / 64) {
        *word.get_mut() &= !(1u64 << (index % 64));
    }
}

/// Sets one mark from any marking thread, answering whether it was set already.
///
/// So exactly one thread walks it. A plain load first, since most cells are already marked.
#[inline]
pub(crate) fn claim(word: &AtomicU64, bit: u64) -> bool {
    word.load(Ordering::Relaxed) & bit != 0 || word.fetch_or(bit, Ordering::Relaxed) & bit != 0
}

/// The bits of `marks` not in `snapshot`, as indices, for a heap verifier.
pub(crate) fn marked_since(marks: &[AtomicU64], snapshot: &[u64]) -> Vec<u32> {
    let mut out = Vec::new();
    for (at, word) in marks.iter().enumerate() {
        let mut new = word.load(Ordering::Relaxed) & !snapshot.get(at).copied().unwrap_or(0);
        while new != 0 {
            out.push((at * 64) as u32 + new.trailing_zeros());
            new &= new - 1;
        }
    }
    out
}

/// Whether one bit is set.
#[inline]
#[must_use]
fn test_bit(bits: &[u64], index: u32) -> bool {
    bits.get(index as usize / 64)
        .is_some_and(|word| word & (1u64 << (index % 64)) != 0)
}

impl<T: Vacant> Arena<T> {
    /// Where the slab is, for code that addresses it directly.
    ///
    /// `None` for an empty unpinned slab, whose address compiled code must not keep. The offset in
    /// a slot is zero and the stride the value's size.
    #[must_use]
    pub(crate) fn addresses(&self) -> Option<Where> {
        (self.live != 0 || self.pinned).then_some(Where {
            base: self.slots.as_ptr() as usize,
            stride: size_of::<MaybeUninit<T>>(),
            value: 0,
        })
    }

    /// An empty arena.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new_in(Reserve::default()),
            vacant: Vec::new(),
            next: 0,
            live: 0,
            pinned: false,
            marks: Vec::new(),
            young: Vec::new(),
            dirty: Vec::new(),
            cards: Vec::new_in(Reserve::default()),
        }
    }

    /// An empty arena with room for `capacity` before it grows.
    #[must_use]
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity_in(capacity, Reserve::default()),
            vacant: Vec::new(),
            next: 0,
            live: 0,
            pinned: false,
            marks: Vec::new(),
            young: Vec::new(),
            dirty: Vec::new(),
            cards: Vec::new_in(Reserve::default()),
        }
    }

    /// How many slots hold something.
    #[inline]
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        self.live as usize
    }

    /// How many slots there are, live and free.
    #[inline]
    #[must_use]
    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// How many bytes the arena occupies, counting used slots, not the reservation.
    ///
    /// A reserved page is not memory, and counting it would make the budget refuse growing
    /// programs.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        self.slots.len() * size_of::<MaybeUninit<T>>()
            + (self.marks.capacity()
                + self.young.capacity()
                + self.dirty.capacity()
                + self.vacant.capacity())
                * 8
            + self.cards.len()
    }

    /// A slot for `value`, a vacated one where there is one.
    ///
    /// A pinned slab never moves, since compiled code and the builder's thread hold its address,
    /// so one whose room is full ends the process, as a full cage does, rather than being copied
    /// out from under them.
    pub(crate) fn alloc(&mut self, value: T) -> Id<T> {
        self.live += 1;
        if let Some(index) = self.take_vacant() {
            self.put(index, value);
            // Its vacant bit is already cleared, `take_vacant` had the word. A reused slot must not
            // carry the mark its last tenant left, or it would look old.
            clear_mark(&mut self.marks, index);
            set_bit(&mut self.young, index);
            return Id::from_raw(index);
        }
        let index = u32::try_from(self.slots.len()).expect("four billion of one kind of object");
        assert!(index != u32::MAX, "four billion of one kind of object");
        if self.slots.len() == self.slots.capacity() {
            self.pin();
            if self.pinned && self.slots.len() >= self.reach() {
                crate::heap::out_of_memory("a pinned slab");
            }
        }
        self.slots.push(MaybeUninit::new(value));
        // The maps are sized here, where the slab grows, so that the barrier itself needs no
        // branch for it.
        fit_bits(&mut self.young, self.slots.len());
        fit_bits(&mut self.dirty, self.slots.len());
        fit_marks(&mut self.marks, self.slots.len());
        fit_bits(&mut self.vacant, self.slots.len());
        if self.cards.len() < self.slots.len() {
            self.cards.resize(self.slots.len(), 0);
        }
        set_bit(&mut self.young, index);
        Id::from_raw(index)
    }

    /// A slot off the free list, or nothing when there is none.
    ///
    /// The half that cannot grow, so a dispatch handler can allocate and leave growth to the slow
    /// path.
    #[cfg(test)]
    #[inline]
    pub(crate) fn alloc_reused(&mut self, value: T) -> Option<Id<T>> {
        // Const, so this arm and everything under it disappear for a type whose empty form still
        // owns something, writing over such a form is a drop, and a drop is a call.
        if !T::INERT {
            return None;
        }
        let index = self.take_vacant()?;
        self.put(index, value);
        self.live += 1;
        // Its vacant bit is already cleared, `take_vacant` had the word. A reused slot must not
        // carry the mark its last tenant left, or it would look old.
        clear_mark(&mut self.marks, index);
        set_bit(&mut self.young, index);
        Some(Id::from_raw(index))
    }

    /// Folds the generated code's cards into the dirty map and clears them.
    #[expect(
        clippy::chunks_exact_to_as_chunks,
        reason = "`as_chunks_mut` compiles this loop with a second induction variable, an instruction more a step"
    )]
    fn fold_cards(&mut self) {
        let base = self.cards.len() / 8 * 8;
        let dirty = &mut self.dirty;
        let mut chunks = self.cards.chunks_exact_mut(8);
        for (word, chunk) in chunks.by_ref().enumerate() {
            let held = u64::from_ne_bytes(chunk.try_into().expect("eight bytes"));
            if held == 0 {
                continue;
            }
            for (at, card) in chunk.iter_mut().enumerate() {
                if *card != 0 {
                    set_bit(dirty, (word * 8 + at) as u32);
                    *card = 0;
                }
            }
        }
        for (at, card) in chunks.into_remainder().iter_mut().enumerate() {
            if *card != 0 {
                set_bit(dirty, (base + at) as u32);
                *card = 0;
            }
        }
    }

    /// Takes the next vacant slot's index and clears its bit in one access.
    ///
    /// The scan only moves forward between collections and contains no call.
    #[inline]
    fn take_vacant(&mut self) -> Option<u32> {
        let words = self.vacant.len();
        let mut word = self.next as usize / 64;
        let mut mask = u64::MAX << (self.next % 64);
        while word < words {
            let here = self.vacant[word] & mask;
            if here != 0 {
                let bit = here.trailing_zeros();
                let index = word as u32 * 64 + bit;
                self.next = index + 1;
                self.vacant[word] &= !(1u64 << bit);
                return Some(index);
            }
            word += 1;
            mask = u64::MAX;
        }
        self.next = (words * 64) as u32;
        None
    }

    /// Writes a value into a vacated slot.
    ///
    /// An inert vacant form ([`Vacant::INERT`]) is forgotten rather than dropped, keeping
    /// `Arena::alloc_reused` call-free for the dispatch chain.
    #[inline]
    fn put(&mut self, index: u32, value: T) {
        let Some(slot) = self.slots.get_mut(index as usize) else {
            return;
        };
        if !T::INERT {
            // SAFETY: the slot holds the vacated form, a live value, and it is overwritten on the
            // next line, so it is dropped exactly once. Const, so for the types whose vacated form
            // owns nothing this arm is not generated at all, which is what leaves `alloc_reused`
            // free of calls.
            unsafe { slot.assume_init_drop() };
        }
        *slot = MaybeUninit::new(value);
    }

    /// The value at an id, one addressed load, with nothing asked.
    ///
    /// The slab never shrinks, so every id is in range, and a vacancy keeps its empty record. See
    /// [`Vacant`].
    ///
    /// # Panics
    /// If the id is [`Id::NONE`], out of range, or names a vacated slot, in a debug build, or in an
    /// optimized one built with the `arena-guard` feature, which is what a collector stress run
    /// wants.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn get(&self, id: Id<T>) -> &T {
        guard!(self, id);
        // SAFETY: the slab never shrinks, so every handed-out id is in range, and live slots and
        // vacancies alike are initialized.
        unsafe {
            self.slots
                .get_unchecked(id.index as usize)
                .assume_init_ref()
        }
    }

    /// What a vacated slot holds, past [`Arena::get`]'s debug assertion, for tests.
    #[cfg(test)]
    fn vacated(&self, id: Id<T>) -> &T {
        // SAFETY: a vacancy retains its valid vacated value.
        unsafe { self.slots[id.index as usize].assume_init_ref() }
    }

    /// The id of slot `index` if occupied, for a profiler naming a body by number.
    #[must_use]
    pub(crate) fn id_of(&self, index: u32) -> Option<Id<T>> {
        let id = Id::from_raw(index);
        self.holds(id).then_some(id)
    }

    /// Whether an id names a slot that holds something.
    #[inline]
    #[must_use]
    pub(crate) fn holds(&self, id: Id<T>) -> bool {
        (id.index as usize) < self.slots.len() && !test_bit(&self.vacant, id.index)
    }

    /// Where the slab begins and its slot count, for the builder's thread once pinned.
    pub(crate) fn slab(&self) -> (*const T, u32) {
        (self.slots.as_ptr().cast(), self.slots.len() as u32)
    }

    /// Takes the slab to its full reservation, once, so it never moves again ([`PINNED_BYTES`]).
    ///
    /// Called when the slab first fills. Without the address space it doubles as before, and
    /// [`Arena::pinned`] says so.
    #[cold]
    #[inline(never)]
    fn pin(&mut self) {
        if self.pinned {
            return;
        }
        let stride = size_of::<MaybeUninit<T>>().max(1);
        if self.slots.len() * stride >= PIN_ABOVE {
            let wanted = (PINNED_BYTES / stride).min(u32::MAX as usize);
            if wanted > self.slots.len() && self.reserve_moving(wanted) {
                self.pinned = true;
                return;
            }
        }
        // Not yet worth a reservation, or the platform would not give one, double, and move.
        self.slots.reserve(self.slots.capacity().max(1));
    }

    /// Reserves `bytes` of room now and says whether pinned, for the new compiler.
    ///
    /// Its code holds the slab's and the cards' addresses for the engine's life. Address space, not
    /// memory.
    pub(crate) fn pin_now(&mut self, bytes: usize) -> bool {
        let stride = size_of::<MaybeUninit<T>>().max(1);
        let wanted = (bytes / stride).min(u32::MAX as usize);
        if self.reach() < wanted && self.reserve_moving(wanted) {
            self.pinned = true;
        }
        if self.reach() < wanted {
            return false;
        }
        // The cards grow as the slab does, a byte a slot, and within this room they never move, a
        // reservation of their own of a byte for every slot the slab's room has.
        let room = self.reach();
        if self.cards.allocator().reach() < room {
            let mut fresh = Vec::new_in(Reserve::room(room));
            if fresh.try_reserve(self.cards.len().max(1)).is_err() {
                return false;
            }
            fresh.extend_from_slice(&self.cards);
            self.cards = fresh;
        }
        self.pinned
    }

    /// How many slots the slab can hold without moving, its reservation's room.
    pub(crate) fn reach(&self) -> usize {
        self.slots.allocator().reach() / size_of::<MaybeUninit<T>>().max(1)
    }

    /// Room for `wanted` slots in a new block, moving only the slots in use.
    fn reserve_moving(&mut self, wanted: usize) -> bool {
        let stride = size_of::<MaybeUninit<T>>().max(1);
        let mut fresh = Vec::new_in(Reserve::room(wanted * stride));
        if fresh.try_reserve(self.slots.len() + 1).is_err() {
            return false;
        }
        fresh.append(&mut self.slots);
        self.slots = fresh;
        true
    }

    /// The value at an id, mutably.
    ///
    /// # Panics
    /// As [`Arena::get`].
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn get_mut(&mut self, id: Id<T>) -> &mut T {
        guard!(self, id);
        set_bit(&mut self.dirty, id.index);
        // SAFETY: live slots and vacancies alike are initialized.
        unsafe {
            self.slots
                .get_unchecked_mut(id.index as usize)
                .assume_init_mut()
        }
    }

    /// The value at an id, or `None` if there is nothing there.
    #[inline]
    #[must_use]
    pub(crate) fn try_get(&self, id: Id<T>) -> Option<&T> {
        if test_bit(&self.vacant, id.index) {
            return None;
        }
        // SAFETY: the vacancy test above excludes every uninitialized slot. A found slot is live.
        self.slots
            .get(id.index as usize)
            .map(|slot| unsafe { slot.assume_init_ref() })
    }

    /// Every live id, in order. For the sweep phase and for debugging.
    pub(crate) fn ids(&self) -> impl Iterator<Item = Id<T>> + '_ {
        // A word of the vacancy bits at a time, so a slab a large program left sparse costs what
        // lives in it.
        let len = self.slots.len();
        (0..len.div_ceil(64)).flat_map(move |word| {
            let mut held = !self.vacant.get(word).copied().unwrap_or(0);
            if (word + 1) * 64 > len {
                held &= (1u64 << (len % 64)) - 1;
            }
            std::iter::from_fn(move || {
                (held != 0).then(|| {
                    let bit = held.trailing_zeros();
                    held &= held - 1;
                    Id::from_raw((word * 64) as u32 + bit)
                })
            })
        })
    }

    /// Marks a slot reachable, answering whether it was already, so cycles end.
    ///
    /// `&self`, since marking runs on several threads and a mark is all it writes.
    #[inline]
    pub(crate) fn mark(&self, id: Id<T>) -> bool {
        let index = id.index as usize;
        if index >= self.slots.len() {
            return true;
        }
        match self.marks.get(index / 64) {
            Some(word) => claim(word, 1u64 << (index % 64)),
            None => true,
        }
    }

    /// The marks as plain words, bit `i % 64` of word `i / 64`, for a sweep after marking.
    #[must_use]
    pub(crate) fn all_marked(&self) -> bool {
        let slots = self.slots.len();
        (0..slots.div_ceil(64)).all(|word| {
            let held = if word + 1 == slots.div_ceil(64) && !slots.is_multiple_of(64) {
                (1u64 << (slots % 64)) - 1
            } else {
                u64::MAX
            };
            let marked = self
                .marks
                .get(word)
                .map_or(0, |bits| bits.load(Ordering::Relaxed));
            let vacant = self.vacant.get(word).copied().unwrap_or(0);
            (marked | vacant) & held == held
        })
    }

    pub(crate) fn mark_words(&self) -> Vec<u64> {
        self.marks
            .iter()
            .map(|word| word.load(Ordering::Relaxed))
            .collect()
    }

    /// Whether a slot was marked in the current cycle.
    #[inline]
    #[must_use]
    pub(crate) fn is_marked(&self, id: Id<T>) -> bool {
        let index = id.index as usize;
        let word = index / 64;
        self.marks
            .get(word)
            .is_some_and(|bits| bits.load(Ordering::Relaxed) & (1u64 << (index % 64)) != 0)
    }

    /// Frees every slot that was not marked, and clears the marks.
    ///
    /// Returns how many were freed. `dropped` is called with each value on its way out, which is
    /// what lets a side table, an interning set, a weak map, drop its entry too.
    pub(crate) fn sweep(&mut self, mut dropped: impl FnMut(Id<T>, &T)) -> u32 {
        let mut freed = 0;
        let words = self.slots.len().div_ceil(64);
        for word in 0..words {
            // What dies in these sixty-four slots, read as one word.
            let marked = self.marks.get_mut(word).map_or(0, |bits| *bits.get_mut());
            let vacant = self.vacant.get(word).copied().unwrap_or(0);
            let mut dying = !(marked | vacant) & Self::within_len(word, words, self.slots.len());
            if let Some(bits) = self.vacant.get_mut(word) {
                *bits = vacant | dying;
            }
            while dying != 0 {
                let index = word * 64 + dying.trailing_zeros() as usize;
                dying &= dying - 1;
                // SAFETY: dying bits are initialized live slots, not old vacancies.
                let slot = unsafe { self.slots[index].assume_init_mut() };
                dropped(Id::from_raw(index as u32), slot);
                slot.vacate();
                freed += 1;
            }
        }
        self.next = 0;
        self.live -= freed;
        self.young.fill(0);
        self.dirty.fill(0);
        self.cards.fill(0);
        freed
    }

    /// Frees the young slots nothing marked, and promotes the ones something did.
    ///
    /// Old slots are not looked at, and marks are left for the next minor collection's walk.
    pub(crate) fn sweep_young(&mut self, mut dropped: impl FnMut(Id<T>, &T)) -> u32 {
        let mut freed = 0;
        for word in 0..self.young.len() {
            // What dies in these sixty-four slots, as one word, as the major sweep asks it.
            let young = self.young[word];
            if young == 0 {
                continue;
            }
            let marked = self.marks.get_mut(word).map_or(0, |bits| *bits.get_mut());
            let vacant = self.vacant.get(word).copied().unwrap_or(0);
            let mut dying = young & !(marked | vacant);
            if let Some(bits) = self.vacant.get_mut(word) {
                *bits = vacant | dying;
            }
            while dying != 0 {
                let index = word * 64 + dying.trailing_zeros() as usize;
                dying &= dying - 1;
                // SAFETY: dying bits are initialized live slots, not old vacancies.
                let slot = unsafe { self.slots[index].assume_init_mut() };
                dropped(Id::from_raw(index as u32), slot);
                slot.vacate();
                freed += 1;
            }
        }
        self.next = 0;
        self.live -= freed;
        // Whatever survived is old now, and nothing has been written to it yet. Emptied rather than
        // cleared, the barrier does not resize, so the map has to keep its length.
        self.young.fill(0);
        self.dirty.fill(0);
        self.cards.fill(0);
        freed
    }

    /// Every live slot written since the last collection and not filled since, the remembered set.
    #[must_use]
    pub(crate) fn old_dirty(&mut self) -> Vec<Id<T>> {
        self.fold_cards();
        let mut out = Vec::new();
        for (word, &bits) in self.dirty.iter().enumerate() {
            let mut left = bits & !self.young.get(word).copied().unwrap_or(0);
            while left != 0 {
                let index = (word * 64 + left.trailing_zeros() as usize) as u32;
                left &= left - 1;
                if self.holds(Id::from_raw(index)) {
                    out.push(Id::from_raw(index));
                }
            }
        }
        out
    }

    /// Every live slot made since the last sweep, the bits left as they are.
    #[must_use]
    pub(crate) fn young_ids(&self) -> Vec<Id<T>> {
        let mut young = Vec::new();
        for (word, &bits) in self.young.iter().enumerate() {
            let mut left = bits;
            while left != 0 {
                let id = Id::from_raw((word * 64 + left.trailing_zeros() as usize) as u32);
                left &= left - 1;
                if self.holds(id) {
                    young.push(id);
                }
            }
        }
        young
    }

    /// Every live slot made since last asked or since the last sweep, clearing the bits.
    ///
    /// For an arena no minor collection sweeps, whose new slots each minor walks once.
    pub(crate) fn take_young(&mut self) -> Vec<Id<T>> {
        let mut young = Vec::new();
        for (word, bits) in self.young.iter_mut().enumerate() {
            let mut left = std::mem::take(bits);
            while left != 0 {
                young.push(Id::from_raw(
                    (word * 64 + left.trailing_zeros() as usize) as u32,
                ));
                left &= left - 1;
            }
        }
        young.retain(|&id| self.holds(id));
        young
    }

    /// Every live slot handed out mutably since last asked, clearing the bits.
    ///
    /// For a major collection marking between the program's turns (`engine::cycle`).
    pub(crate) fn take_written(&mut self) -> Vec<Id<T>> {
        self.fold_cards();
        let mut written = Vec::new();
        for (word, bits) in self.dirty.iter_mut().enumerate() {
            let mut left = std::mem::take(bits);
            while left != 0 {
                written.push(Id::from_raw(
                    (word * 64 + left.trailing_zeros() as usize) as u32,
                ));
                left &= left - 1;
            }
        }
        written.retain(|&id| self.holds(id));
        written
    }

    /// Forgets one mark, so that a walk of that slot's children happens again.
    pub(crate) fn unmark(&mut self, id: Id<T>) {
        clear_mark(&mut self.marks, id.index);
    }

    /// Clears the marks without freeing anything, for a cycle that was abandoned.
    pub(crate) fn clear_marks(&mut self) {
        self.marks.iter_mut().for_each(|word| *word.get_mut() = 0);
    }

    /// The marks as they are, for a heap verifier ([`Arena::restore_marks`]).
    #[must_use]
    pub(crate) fn snapshot_marks(&self) -> Vec<u64> {
        self.marks
            .iter()
            .map(|word| word.load(Ordering::Relaxed))
            .collect()
    }

    /// Puts back what [`Arena::snapshot_marks`] took.
    pub(crate) fn restore_marks(&mut self, snapshot: &[u64]) {
        for (word, &bits) in self.marks.iter_mut().zip(snapshot) {
            *word.get_mut() = bits;
        }
    }

    /// The slots marked now but not in `snapshot`, which only a verifier reached.
    #[must_use]
    pub(crate) fn marked_since(&self, snapshot: &[u64]) -> Vec<u32> {
        marked_since(&self.marks, snapshot)
    }
}

impl<T: Vacant> Drop for Arena<T> {
    /// Drops each live value once, and legacy non-inert vacant values.
    ///
    /// Inert vacancies own nothing, and `Vec<MaybeUninit<T>>` runs no destructor of `T`.
    fn drop(&mut self) {
        let words = self.slots.len().div_ceil(64);
        for word in 0..words {
            let vacant = self.vacant.get(word).copied().unwrap_or(0);
            let mut holding = if T::INERT { !vacant } else { u64::MAX }
                & Self::within_len(word, words, self.slots.len());
            while holding != 0 {
                let index = word * 64 + holding.trailing_zeros() as usize;
                holding &= holding - 1;
                // SAFETY: live slots and all non-inert legacy vacancies remain initialized.
                // Reclaimable arenas are inert and never drop their uninitialized vacancies.
                unsafe { self.slots[index].assume_init_drop() };
            }
        }
    }
}

impl<T: Vacant> Arena<T> {
    /// Which bits of a word name a slot the slab really has.
    #[inline]
    fn within_len(word: usize, words: usize, slots: usize) -> u64 {
        if word + 1 < words {
            return u64::MAX;
        }
        let past = words * 64 - slots;
        if past >= 64 { 0 } else { u64::MAX >> past }
    }
}

impl<T: Vacant> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Vacant> Index<Id<T>> for Arena<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: Id<T>) -> &T {
        self.get(index)
    }
}

impl<T: Vacant> IndexMut<Id<T>> for Arena<T> {
    #[inline]
    fn index_mut(&mut self, index: Id<T>) -> &mut T {
        self.get_mut(index)
    }
}

impl<T: Vacant> fmt::Debug for Arena<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Arena")
            .field("live", &self.live)
            .field("slots", &self.slots.len())
            .field("of", &std::any::type_name::<T>())
            .finish_non_exhaustive()
    }
}

/// For the tests below, and for any side table an arena holds numbers in.
impl Vacant for u32 {
    fn vacate(&mut self) {
        *self = u32::MAX;
    }
    const INERT: bool = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_the_live_slots_in_order_across_vacant_words() {
        let mut arena = Arena::new();
        let ids: Vec<_> = (0..200u32).map(|i| arena.alloc(i)).collect();
        // Every third kept, and none from 64 to 191, a whole vacant word among them.
        for (at, &id) in ids.iter().enumerate() {
            if at % 3 == 0 && !(64..192).contains(&at) {
                arena.mark(id);
            }
        }
        arena.sweep(|_, _| {});
        let kept: Vec<u32> = (0..200u32)
            .filter(|at| at % 3 == 0 && !(64..192).contains(at))
            .collect();
        assert_eq!(arena.ids().map(|id| id.index).collect::<Vec<_>>(), kept);
    }

    #[test]
    fn all_marked_counts_the_vacant_as_marked_and_stops_at_the_last_slot() {
        let mut arena = Arena::new();
        let ids: Vec<_> = (0..70u32).map(|i| arena.alloc(i)).collect();
        assert!(!arena.all_marked(), "nothing marked");
        for &id in &ids[1..] {
            arena.mark(id);
        }
        assert!(!arena.all_marked(), "the first unmarked");
        arena.sweep(|_, _| {});
        arena.clear_marks();
        for &id in &ids[1..69] {
            arena.mark(id);
        }
        assert!(
            !arena.all_marked(),
            "the last, past the first word, unmarked"
        );
        arena.mark(ids[69]);
        assert!(
            arena.all_marked(),
            "every live one marked, the freed one vacant"
        );
    }

    #[test]
    fn non_inert_vacant_values_release_their_shared_empty_at_arena_teardown() {
        use std::rc::Rc;
        thread_local! { static EMPTY: Rc<()> = Rc::new(()); }
        struct Kept(Rc<()>);
        impl Vacant for Kept {
            fn vacate(&mut self) {
                self.0 = EMPTY.with(Rc::clone);
            }
        }
        let before = EMPTY.with(Rc::strong_count);
        {
            let mut arena = Arena::new();
            for _ in 0..100 {
                arena.alloc(Kept(Rc::new(())));
            }
            arena.sweep(|_, _| {});
            assert_eq!(EMPTY.with(Rc::strong_count), before + 100);
        }
        assert_eq!(
            EMPTY.with(Rc::strong_count),
            before,
            "no vacant Rc leaks after engine teardown"
        );
    }

    #[test]
    fn a_vacated_slot_is_recognizable_and_reused_in_order() {
        let mut arena: Arena<u32> = Arena::new();
        let ids: Vec<_> = (0..5).map(|n| arena.alloc(n)).collect();
        arena.mark(ids[4]);
        assert_eq!(arena.sweep(|_, _| {}), 4);
        for id in &ids[..4] {
            assert!(!arena.holds(*id), "a vacated slot holds nothing");
            assert_eq!(arena.try_get(*id), None);
            // It is still readable, that is what makes a stale handle safe rather than unsound, and
            // what it reads is the empty form rather than the tenant.
            assert_eq!(*arena.vacated(*id), u32::MAX);
        }
        // The scan hands the slots back in address order, and crosses the map only once.
        assert_eq!(arena.alloc(90).raw(), 0);
        assert_eq!(arena.alloc(91).raw(), 1);
        assert_eq!(arena.alloc_reused(92).map(Id::raw), Some(2));
        assert_eq!(arena.capacity(), 5, "nothing grew while there were holes");
        assert_eq!(arena.alloc(93).raw(), 3);
        assert_eq!(arena.alloc_reused(94), None, "and then there are none");
        assert_eq!(arena.alloc(95).raw(), 5, "which is when the slab grows");
    }

    impl Vacant for Vec<u8> {
        fn vacate(&mut self) {
            *self = Self::new();
        }
        const INERT: bool = true;
    }

    #[test]
    fn a_vacated_slot_lets_go_of_what_it_held() {
        // The point of vacating rather than leaving the tenant in place, a `Vec` in a dead slot
        // must not hold its buffer until something else wants the slot.
        let mut arena: Arena<Vec<u8>> = Arena::new();
        let a = arena.alloc(vec![0; 4096]);
        arena.sweep(|_, _| {});
        assert_eq!(
            arena.vacated(a).capacity(),
            0,
            "the buffer went back to the allocator"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "it runs the test binary again")]
    fn a_pinned_slab_full_to_its_room_ends_the_process_rather_than_moving() {
        const NAME: &str = "heap::arena::tests::a_pinned_slab_full_to_its_room_ends_the_process_rather_than_moving";
        if std::env::var_os("ROCKJUMPER_TEST_ARENA_FILLS").is_some() {
            let page = rockjumper_jit::memory::page_size();
            let mut arena: Arena<u32> = Arena::new();
            assert!(arena.pin_now(page), "a page of room");
            let base = arena.slab().0;
            for value in 0..arena.reach() as u32 {
                arena.alloc(value);
            }
            assert_eq!(arena.slab().0, base, "where it was pinned");
            arena.alloc(7);
            println!("made past its room, moved {}", arena.slab().0 != base);
            return;
        }
        let child = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", NAME, "--nocapture"])
            .env("ROCKJUMPER_TEST_ARENA_FILLS", "1")
            .output()
            .expect("the test binary runs");
        let (out, err) = (
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
        assert!(
            !child.status.success() && err.contains("out of memory: a pinned slab is full"),
            "{out}{err}"
        );
    }

    #[test]
    fn allocate_and_read_back() {
        let mut arena: Arena<u32> = Arena::new();
        let a = arena.alloc(10);
        let b = arena.alloc(20);
        assert_eq!(arena[a], 10);
        assert_eq!(arena[b], 20);
        assert_eq!(arena.len(), 2);
        arena[a] = 11;
        assert_eq!(arena[a], 11);
    }

    #[test]
    fn a_freed_slot_is_reused() {
        let mut arena: Arena<u32> = Arena::new();
        let a = arena.alloc(1);
        let b = arena.alloc(2);
        arena.mark(b);
        assert_eq!(arena.sweep(|_, _| {}), 1);
        assert_eq!(arena.len(), 1);
        assert_eq!(arena.try_get(a), None);
        // The next allocation lands in the hole rather than growing the slab.
        let capacity = arena.capacity();
        let c = arena.alloc(3);
        assert_eq!(c.raw(), a.raw());
        assert_eq!(arena.capacity(), capacity);
        assert_eq!(arena[c], 3);
        assert_eq!(arena[b], 2);
    }

    #[test]
    fn marking_reports_whether_it_was_already_marked() {
        let mut arena: Arena<u32> = Arena::new();
        let a = arena.alloc(1);
        assert!(!arena.mark(a), "the first mark is new");
        assert!(
            arena.mark(a),
            "the second is not — this is what stops a cycle"
        );
        assert!(arena.is_marked(a));
    }

    #[test]
    fn a_sweep_hands_back_what_it_frees() {
        let mut arena: Arena<u32> = Arena::new();
        let a = arena.alloc(7);
        let b = arena.alloc(8);
        arena.mark(a);
        let mut dropped = Vec::new();
        arena.sweep(|id, value| dropped.push((id, *value)));
        assert_eq!(dropped, [(b, 8)]);
    }

    #[test]
    fn marks_survive_a_sweep_and_a_reused_slot_starts_clean() {
        // The marks are sticky, a survivor keeps its bit so that a minor collection's walk stops at
        // it. What must not survive is a mark on a slot that has been handed out again.
        let mut arena: Arena<u32> = Arena::new();
        let a = arena.alloc(1);
        let b = arena.alloc(2);
        arena.mark(a);
        arena.sweep(|_, _| {});
        assert!(arena.is_marked(a), "a survivor keeps its mark");
        assert!(
            arena.try_get(b).is_none(),
            "and what nothing marked is gone"
        );
        let c = arena.alloc(3);
        assert_eq!(c.raw(), b.raw(), "the free slot came back");
        assert!(!arena.is_marked(c), "and it came back unmarked");
    }

    #[test]
    fn an_id_is_four_bytes_and_carries_its_type() {
        assert_eq!(size_of::<Id<u32>>(), 4);
        assert_eq!(size_of::<Option<Id<u32>>>(), 8);
        assert!(Id::<u32>::NONE.is_none());
        assert!(Id::<u32>::from_raw(0).is_some());
    }

    #[test]
    fn the_free_list_survives_many_rounds() {
        let mut arena: Arena<u32> = Arena::new();
        let mut kept = Vec::new();
        for round in 0..50u32 {
            let ids: Vec<_> = (0..20).map(|n| arena.alloc(round * 100 + n)).collect();
            // Keep every third, drop the rest.
            for (n, &id) in ids.iter().enumerate() {
                if n % 3 == 0 {
                    kept.push(id);
                }
            }
            for &id in &kept {
                arena.mark(id);
            }
            arena.sweep(|_, _| {});
        }
        assert_eq!(arena.len(), kept.len());
        for &id in &kept {
            assert!(arena.try_get(id).is_some());
        }
    }
}
