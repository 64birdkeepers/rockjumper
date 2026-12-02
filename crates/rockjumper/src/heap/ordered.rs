// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tables behind `Map` and `Set` and their weak kinds.
//!
//! Each is one run in the runs' cage (`rockjumper_jit::layout`'s `TABLE_*`). Entries are appended
//! in order, a delete leaving a hole, and chains keep each key's hash, so a rebuild never hashes
//! again. A rebuild leaves the old run pointing at the new, which an iterator follows at its next
//! step.

use std::ptr::NonNull;

use rockjumper_jit::layout as contract;

use crate::value::Value;

/// What a table is for, deciding only its method names and reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TableKind {
    /// `Map`, keys and values.
    Map,
    /// `Set`, keys only.
    Set,
    /// `WeakMap`.
    WeakMap,
    /// `WeakSet`.
    WeakSet,
}

impl TableKind {
    /// The kind as a collection's data word holds it.
    #[must_use]
    pub(crate) const fn bits(self) -> u32 {
        match self {
            Self::Map => contract::TABLE_MAP,
            Self::Set => contract::TABLE_SET,
            Self::WeakMap => contract::TABLE_WEAK_MAP,
            Self::WeakSet => contract::TABLE_WEAK_SET,
        }
    }

    /// The kind a data word holds.
    #[must_use]
    pub(crate) const fn from_bits(bits: u32) -> Self {
        match bits {
            contract::TABLE_MAP => Self::Map,
            contract::TABLE_SET => Self::Set,
            contract::TABLE_WEAK_MAP => Self::WeakMap,
            _ => Self::WeakSet,
        }
    }

    /// Whether its keys are held weakly, its entries settled after marking.
    #[must_use]
    pub(crate) const fn weak(self) -> bool {
        matches!(self, Self::WeakMap | Self::WeakSet)
    }

    /// Whether it holds keys only.
    #[must_use]
    pub(crate) const fn keys_only(self) -> bool {
        matches!(self, Self::Set | Self::WeakSet)
    }

    /// Words an entry takes.
    const fn stride(self) -> u32 {
        if self.keys_only() {
            contract::TABLE_SET_STRIDE
        } else {
            contract::TABLE_MAP_STRIDE
        }
    }
}

/// What a `Map` or `Set` iterator yields.
///
/// As [`Engine::preview_iterator`](crate::Engine::preview_iterator) answers it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IterKind {
    /// The keys.
    Key,
    /// The values.
    Value,
    /// `[key, value]` pairs.
    Entry,
}

impl IterKind {
    /// The kind as an iterator's data word holds it.
    #[must_use]
    pub const fn bits(self) -> u32 {
        match self {
            Self::Key => 0,
            Self::Value => 1,
            Self::Entry => contract::ITERATOR_ENTRIES,
        }
    }

    /// The kind a data word holds.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & contract::ITERATOR_KIND {
            0 => Self::Key,
            1 => Self::Value,
            _ => Self::Entry,
        }
    }
}

/// A collection's table, the run its object's payload names, from its first word.
///
/// A view onto the runs' cage, copied freely, written only on the engine's thread and read while
/// something reachable holds it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Table(NonNull<u64>);

/// The words before the buckets.
const HEAD_WORDS: u32 = contract::TABLE_BUCKETS as u32 / 8;

impl Table {
    /// Words a table for `capacity` entries takes, head, buckets and entries.
    #[must_use]
    pub(crate) const fn words(capacity: u32, kind: TableKind) -> u32 {
        HEAD_WORDS + Self::bucket_words(capacity) + capacity * kind.stride()
    }

    /// Words the buckets of a table with room for `capacity` entries take.
    const fn bucket_words(capacity: u32) -> u32 {
        capacity * contract::TABLE_BUCKETS_PER_ENTRY / 2
    }

    /// An empty table, written into a fresh run of [`Table::words`] words.
    ///
    /// # Safety
    /// `first` is the first word of a fresh run of that many words, nobody else's.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn write_empty(first: NonNull<u64>, capacity: u32, kind: TableKind) -> Self {
        debug_assert!(
            capacity.is_power_of_two() && capacity >= contract::TABLE_MIN_CAPACITY,
            "a table's capacity is a power of two at least the contract's minimum"
        );
        let table = Self(first);
        // SAFETY: the head and the buckets are inside the run (the caller's). An entry is written
        // before anything reads it, nothing reads one at or past `used`.
        unsafe {
            first.as_ptr().write(0);
            first
                .as_ptr()
                .add(1)
                .write(u64::from(capacity) | u64::from(kind.bits()) << 32);
            first.as_ptr().add(2).write(0);
            first
                .as_ptr()
                .add(contract::TABLE_FIRST as usize / 8)
                .write(0);
            first
                .as_ptr()
                .add(HEAD_WORDS as usize)
                .write_bytes(0, Self::bucket_words(capacity) as usize);
        }
        table
    }

    /// The table a collection's or an iterator's payload names, if it names one.
    #[inline]
    #[must_use]
    pub(crate) fn at(word: u64) -> Option<Self> {
        NonNull::new(word as *mut u64).map(Self)
    }

    /// The payload that names it.
    #[inline]
    #[must_use]
    pub(crate) fn word(self) -> u64 {
        self.0.as_ptr() as u64
    }

    /// The run's first value, which is what marks it.
    #[must_use]
    pub(crate) fn first(self) -> *const Value {
        self.0.as_ptr().cast_const().cast::<Value>()
    }

    /// The head's `u32` at byte offset `at`.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn word32(self, at: i32) -> u32 {
        // SAFETY: `at` is one of the head's `u32`s, inside the run (the type's paragraph).
        unsafe { self.0.as_ptr().cast::<u32>().add(at as usize / 4).read() }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_word32(self, at: i32, value: u32) {
        // SAFETY: as `word32`.
        unsafe {
            self.0
                .as_ptr()
                .cast::<u32>()
                .add(at as usize / 4)
                .write(value);
        }
    }

    /// Entries not deleted, what `size` answers.
    #[inline]
    #[must_use]
    pub(crate) fn live(self) -> u32 {
        self.word32(contract::TABLE_LIVE)
    }

    /// The first entry that may be live, every one before it a hole ([`contract::TABLE_FIRST`]).
    #[inline]
    #[must_use]
    pub(crate) fn first_live(self) -> u32 {
        self.word32(contract::TABLE_FIRST)
    }

    /// Entries appended, the deleted among them, where the walk of the entries ends.
    #[inline]
    #[must_use]
    pub(crate) fn used(self) -> u32 {
        self.word32(contract::TABLE_USED)
    }

    /// Entries there is room for.
    #[inline]
    #[must_use]
    pub(crate) fn capacity(self) -> u32 {
        self.word32(contract::TABLE_CAPACITY)
    }

    /// What it is for.
    #[inline]
    #[must_use]
    pub(crate) fn kind(self) -> TableKind {
        TableKind::from_bits(self.word32(contract::TABLE_KIND))
    }

    /// The table that took its place, where it has been rebuilt.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn next(self) -> Option<Self> {
        // SAFETY: the head's `next` word, inside the run.
        Self::at(unsafe {
            self.0
                .as_ptr()
                .add(contract::TABLE_NEXT as usize / 8)
                .read()
        })
    }

    /// Buckets, a power of two, twice the room.
    #[inline]
    fn buckets(self) -> u32 {
        self.capacity() * contract::TABLE_BUCKETS_PER_ENTRY
    }

    /// The first entry of a bucket's chain, plus one, or zero.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn head(self, bucket: u32) -> u32 {
        // SAFETY: a bucket of the table, inside the run.
        unsafe {
            self.0
                .as_ptr()
                .add(HEAD_WORDS as usize)
                .cast::<u32>()
                .add(bucket as usize)
                .read()
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_head(self, bucket: u32, link: u32) {
        // SAFETY: as `head`.
        unsafe {
            self.0
                .as_ptr()
                .add(HEAD_WORDS as usize)
                .cast::<u32>()
                .add(bucket as usize)
                .write(link);
        }
    }

    /// The first entry's first word, and the words an entry takes.
    #[inline]
    fn entries_at(self) -> (*mut u64, usize) {
        // SAFETY: the entries begin past the head and the buckets, inside the run.
        let first = unsafe {
            self.0
                .as_ptr()
                .add((HEAD_WORDS + Self::bucket_words(self.capacity())) as usize)
        };
        (first, self.kind().stride() as usize)
    }

    /// An entry's first word.
    #[inline]
    fn entry(self, entry: u32) -> *mut u64 {
        let (first, stride) = self.entries_at();
        // SAFETY: an entry below the capacity, inside the run.
        unsafe { first.add(entry as usize * stride) }
    }

    /// An entry's key, the hole where it was deleted.
    #[inline]
    #[must_use]
    pub(crate) fn key(self, entry: u32) -> Value {
        // SAFETY: an entry below `used`, which was written when it was appended.
        unsafe { self.entry(entry).cast::<Value>().read() }
    }

    /// An entry's value, for a set, its key.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn value(self, entry: u32) -> Value {
        // SAFETY: as `key`, a map's entry holds its value in its second word.
        unsafe {
            self.entry(entry)
                .add(usize::from(!self.kind().keys_only()))
                .cast::<Value>()
                .read()
        }
    }

    /// An entry's hash-and-link word.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn link_word(self, entry: u32) -> u64 {
        // SAFETY: as `key`, the entry's last word.
        unsafe {
            self.entry(entry)
                .add(self.kind().stride() as usize - 1)
                .read()
        }
    }

    /// The hash an entry's key was filed under.
    #[inline]
    #[must_use]
    pub(crate) fn hash(self, entry: u32) -> u32 {
        self.link_word(entry) as u32
    }

    /// The entry holding a key, by walking its hash chain.
    ///
    /// The key's bits are compared first, and `same` asked only where hashes agree and bits differ.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn find(
        self,
        hash: u32,
        key: Value,
        mut same: impl FnMut(Value) -> bool,
    ) -> Option<u32> {
        // Where the entries are, read once, `same` is the engine's, and the compiler cannot know it
        // leaves the table's head alone.
        let (first, stride) = self.entries_at();
        let mut link = self.head(hash & (self.buckets() - 1));
        while link != 0 {
            let entry = link - 1;
            // SAFETY: a chain links only entries below `used`, each written when it was appended.
            let (held, filed) = unsafe {
                let words = first.add(entry as usize * stride);
                (words.cast::<Value>().read(), words.add(stride - 1).read())
            };
            if !held.is_empty()
                && (held.bits() == key.bits() || (filed as u32 == hash && same(held)))
            {
                return Some(entry);
            }
            link = (filed >> 32) as u32;
        }
        None
    }

    /// Appends an entry at the head of its hash's chain.
    ///
    /// The caller made sure the key is new and there is room.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn append(self, hash: u32, key: Value, value: Value) {
        let entry = self.used();
        debug_assert!(entry < self.capacity(), "a table appended to past its room");
        let bucket = hash & (self.buckets() - 1);
        let words = self.entry(entry);
        // SAFETY: the entry at `used`, below the capacity, inside the run, and nobody's yet.
        unsafe {
            words.cast::<Value>().write(key);
            if !self.kind().keys_only() {
                words.add(1).cast::<Value>().write(value);
            }
            words
                .add(self.kind().stride() as usize - 1)
                .write(u64::from(hash) | u64::from(self.head(bucket)) << 32);
        }
        self.set_head(bucket, entry + 1);
        self.set_word32(contract::TABLE_USED, entry + 1);
        self.set_word32(contract::TABLE_LIVE, self.live() + 1);
    }

    /// Writes an entry's value, which a map's `set` of a key it holds does.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn set_value(self, entry: u32, value: Value) {
        if !self.kind().keys_only() {
            // SAFETY: a live entry's value word, inside the run.
            unsafe { self.entry(entry).add(1).cast::<Value>().write(value) };
        }
    }

    /// Deletes an entry, its key and value becoming holes in place.
    ///
    /// So an iterator's place keeps its meaning and the chain stays whole.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn remove(self, entry: u32) {
        let words = self.entry(entry);
        // SAFETY: an entry below `used`, inside the run.
        unsafe {
            words.cast::<Value>().write(Value::EMPTY);
            if !self.kind().keys_only() {
                words.add(1).cast::<Value>().write(Value::EMPTY);
            }
        }
        self.set_word32(contract::TABLE_LIVE, self.live() - 1);
        // The first live entry gone, the walks begin at the next, each hole stepped over once.
        if entry == self.first_live() {
            let next = (entry + 1..self.used())
                .find(|&at| !self.key(at).is_empty())
                .unwrap_or_else(|| self.used());
            self.set_word32(contract::TABLE_FIRST, next);
        }
    }

    /// Deletes every entry and empties the buckets.
    ///
    /// An iterator on the table steps over the holes to whatever comes after.
    pub(crate) fn clear(self) {
        for entry in 0..self.used() {
            if !self.key(entry).is_empty() {
                self.remove(entry);
            }
        }
        for bucket in 0..self.buckets() {
            self.set_head(bucket, 0);
        }
    }

    /// Moves the live entries into `fresh`, in order and under their hashes.
    ///
    /// This table then points at it for the iterators still on it.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn rebuild_into(self, fresh: Self) {
        for entry in 0..self.used() {
            let key = self.key(entry);
            if !key.is_empty() {
                fresh.append(self.hash(entry), key, self.value(entry));
            }
        }
        // SAFETY: the head's `next` word, inside the run.
        unsafe {
            self.0
                .as_ptr()
                .add(contract::TABLE_NEXT as usize / 8)
                .write(fresh.word());
        };
    }

    /// Lays the live entries out again from the first, in order, in its own run, the holes gone.
    ///
    /// Only for a table no iterator walks, a weak collection's, since an entry's place moves and
    /// no table is left behind to say where. Nothing is made, so a loop of fresh keys whose
    /// entries the collector empties reuses one run rather than leaving one behind each time.
    pub(crate) fn compact(self) {
        debug_assert!(
            self.kind().weak(),
            "only a table no iterator walks moves its entries"
        );
        let kept: Vec<(u32, Value, Value)> = (0..self.used())
            .filter_map(|entry| {
                let key = self.key(entry);
                (!key.is_empty()).then(|| (self.hash(entry), key, self.value(entry)))
            })
            .collect();
        // SAFETY: the table's own run, of the words `write_empty` writes for its capacity and kind.
        let table = unsafe { Self::write_empty(self.0, self.capacity(), self.kind()) };
        for (hash, key, value) in kept {
            table.append(hash, key, value);
        }
    }

    /// Where place `entry` on this rebuilt table lands on the next.
    ///
    /// The non-hole entries before it, which the rebuild kept ahead of it.
    #[must_use]
    pub(crate) fn moved(self, entry: u32) -> u32 {
        (0..entry.min(self.used()))
            .filter(|&before| !self.key(before).is_empty())
            .count() as u32
    }

    /// The first entry at or after `entry` that is not a hole.
    #[must_use]
    pub(crate) fn next_live(self, entry: u32) -> Option<u32> {
        (entry.max(self.first_live())..self.used()).find(|&at| !self.key(at).is_empty())
    }

    /// Every non-hole entry, its number, key and value.
    ///
    /// Where the entries are is read once, as marking walks a whole table.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn entries(self) -> impl Iterator<Item = (u32, Value, Value)> {
        let (first, stride) = self.entries_at();
        let value_at = usize::from(stride == contract::TABLE_MAP_STRIDE as usize);
        (0..self.used()).filter_map(move |entry| {
            // SAFETY: an entry below `used`, written when it was appended. A map's value is its
            // second word and a set's is its key.
            let (key, value) = unsafe {
                let words = first.add(entry as usize * stride);
                (
                    words.cast::<Value>().read(),
                    words.add(value_at).cast::<Value>().read(),
                )
            };
            (!key.is_empty()).then_some((entry, key, value))
        })
    }

    /// Whether it is three quarters empty and larger than the least room, so a smaller run would
    /// give room back.
    #[must_use]
    pub(crate) fn sparse(self) -> bool {
        self.capacity() > contract::TABLE_MIN_CAPACITY && self.live() < self.capacity() / 4
    }

    /// The room a rebuild of its live entries takes, twice them in a power of two, at least the
    /// least room.
    #[must_use]
    pub(crate) fn room_for_live(self) -> u32 {
        (self.live().max(1) * 2)
            .next_power_of_two()
            .max(contract::TABLE_MIN_CAPACITY)
    }

    /// Bytes the run takes.
    #[must_use]
    pub(crate) fn memory(self) -> usize {
        (Self::words(self.capacity(), self.kind()) as usize + 1) * 8
    }
}

/// Where a walk is, its table and next entry.
///
/// Followed onto whichever table replaced its own, as often as that happened.
#[must_use]
pub(crate) fn settle(mut table: Table, mut entry: u32) -> (Table, u32) {
    while let Some(next) = table.next() {
        entry = table.moved(entry);
        table = next;
    }
    (table, entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table in memory of its own, what the runs' cage would hand out.
    fn table(capacity: u32, kind: TableKind) -> (Vec<u64>, Table) {
        let mut words = vec![0u64; Table::words(capacity, kind) as usize];
        let first = NonNull::new(words.as_mut_ptr()).unwrap();
        // SAFETY: a buffer of exactly the table's words, which the test keeps for as long as it
        // uses the table.
        (words, unsafe { Table::write_empty(first, capacity, kind) })
    }

    #[test]
    fn chains_survive_deletes() {
        let (_held, map) = table(8, TableKind::Map);
        for key in 0..8 {
            map.append(
                key % 2,
                Value::int(key as i32),
                Value::int(100 + key as i32),
            );
        }
        assert_eq!(map.live(), 8);
        map.remove(map.find(0, Value::int(4), |_| false).unwrap());
        assert_eq!(map.find(0, Value::int(4), |_| false), None);
        assert_eq!(
            map.find(0, Value::int(2), |_| false),
            Some(2),
            "past the hole in its chain"
        );
        assert_eq!(map.value(6), Value::int(106));
        assert_eq!(map.live(), 7);
        assert_eq!(map.next_live(4), Some(5));
    }

    #[test]
    fn a_rebuild_moves_a_place_by_the_entries_kept_before_it() {
        let (_old_words, old) = table(4, TableKind::Set);
        for key in 0..4 {
            old.append(key, Value::int(key as i32), Value::int(key as i32));
        }
        old.remove(1);
        let (_fresh_words, fresh) = table(4, TableKind::Set);
        old.rebuild_into(fresh);
        assert_eq!(fresh.live(), 3);
        assert_eq!(
            settle(old, 3),
            (fresh, 2),
            "entries 0 and 2 were kept before entry 3"
        );
        assert_eq!(settle(old, 1), (fresh, 1));
        assert_eq!(fresh.key(2), Value::int(3));
    }
}
