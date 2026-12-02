// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's side of `Map`, `Set`, `WeakMap` and `WeakSet`.
//!
//! The table is [`heap::ordered`]'s, and this is what needs the rest of the engine, hashing,
//! `SameValueZero` and making a table. A collection's mark traces its table, so writing an old
//! collection's table remembers it ([`Cells::remember`]).
//!
//! [`heap::ordered`]: crate::heap::ordered
//! [`Cells::remember`]: crate::heap::cells::Cells::remember

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::ordered::{IterKind, Table, TableKind};
use crate::heap::string::StringId;
use crate::realm::{Protected, WellKnown};
use crate::value::Value;
use rockjumper_jit::layout as contract;

/// The tag mixed into a hash so a string and a number never collide.
const STRING_TAG: u64 = rockjumper_jit::abi::TABLE_STRING_TAG;
/// The same for everything that is compared by its bits.
const BITS_TAG: u64 = 0xc2b2_ae3d_27d4_eb4f;

/// What a `BigInt`'s hash starts from, so its digits do not land on a number's.
const BIGINT_TAG: u64 = 0x1656_67b1_9e37_79f9;

/// An iterator that knows how many items are left, sizing a run from a table.
///
/// See [`Engine::array_of_table`].
struct Counted<I> {
    inner: I,
    left: usize,
}

impl<I: Iterator> Iterator for Counted<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        let item = self.inner.next()?;
        self.left -= 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<I: Iterator> ExactSizeIterator for Counted<I> {}

/// Iterators of `Map` and `Set`.
impl Engine {
    /// What kind of collection an object is, and its table where it has one yet.
    #[inline]
    pub(crate) fn collection(&self, object: ObjectId) -> Option<(TableKind, Option<Table>)> {
        match *self.objects.get(object).data() {
            ObjectData::Table { kind, table } => {
                Some((TableKind::from_bits(kind), Table::at(table)))
            }
            _ => None,
        }
    }

    /// The table a collection holds, if it holds one yet.
    #[inline]
    fn table_of(&self, object: ObjectId) -> Option<Table> {
        self.collection(object).and_then(|(_, table)| table)
    }

    /// Makes an object an empty collection of `kind`, its table made at the first entry.
    pub(crate) fn make_collection(&mut self, object: ObjectId, kind: TableKind) {
        *self.objects.get_mut(object).data_mut() = ObjectData::Table {
            kind: kind.bits(),
            table: 0,
        };
    }

    /// A fresh, empty collection of `kind`.
    pub(crate) fn new_collection(&mut self, prototype: ObjectId, kind: TableKind) -> ObjectId {
        let object = self.new_object(prototype);
        self.make_collection(object, kind);
        object
    }

    /// The receiver of a collection method.
    ///
    /// # Errors
    /// A `TypeError` naming the method, which is what every one of them throws when handed
    /// something that is not one of its own.
    pub(crate) fn this_table(
        &mut self,
        this: Value,
        kind: TableKind,
        what: &str,
    ) -> JsResult<ObjectId> {
        if this.is_object() {
            let object = ObjectId::from_raw(this.as_handle());
            if matches!(*self.objects.get(object).data(), ObjectData::Table { kind: held, .. } if held == kind.bits())
            {
                return Ok(object);
            }
        }
        let shown = self.describe(this);
        self.throw_type_error(
            crate::message::Message::IncompatibleMethodReceiver,
            &[what, &shown],
        )
    }

    /// A fresh table with room for `capacity` entries, in a run of the runs' cage.
    fn fresh_table(&self, capacity: u32, kind: TableKind) -> Table {
        self.try_fresh_table(capacity, kind)
            .unwrap_or_else(|| crate::heap::out_of_memory("the runs' cage"))
    }

    /// [`Engine::fresh_table`], or `None` where the cage has no room for it.
    fn try_fresh_table(&self, capacity: u32, kind: TableKind) -> Option<Table> {
        #[cfg(test)]
        if capacity > tests::ROOM_UP_TO.get() {
            return None;
        }
        let words = u64::from(Table::words(capacity, kind));
        let first = self.runs.with(|runs| runs.try_alloc(words | words << 32))?;
        // SAFETY: a fresh run of exactly the table's words, nobody else's.
        Some(unsafe { Table::write_empty(first.cast(), capacity, kind) })
    }

    /// Rebuilds a collection's table with room for `capacity`, without its holes.
    ///
    /// The old table points at the new one for the iterators still on it. `None`, the old one
    /// kept, where the cage has no room for the new one.
    fn rebuild(&mut self, object: ObjectId, table: Table, capacity: u32) -> Option<Table> {
        let fresh = self.try_fresh_table(capacity, table.kind())?;
        table.rebuild_into(fresh);
        *self.objects.get_mut(object).data_mut() = ObjectData::Table {
            kind: table.kind().bits(),
            table: fresh.word(),
        };
        // A run made here is the counter's too, no object was made for it to be charged with, and
        // a table of numbers would otherwise grow past the heap's budget.
        self.charge_runs();
        Some(fresh)
    }

    /// The collection's table with room for one more entry, made where there is none yet.
    ///
    /// A full table is rebuilt at twice the room, or at the same where half of it is holes.
    ///
    /// # Errors
    /// A `RangeError` where the collection would outgrow [`contract::TABLE_MAX_CAPACITY`].
    fn room_for_one(
        &mut self,
        object: ObjectId,
        kind: TableKind,
        table: Option<Table>,
    ) -> JsResult<Table> {
        let Some(table) = table else {
            let fresh = self.fresh_table(contract::TABLE_MIN_CAPACITY, kind);
            *self.objects.get_mut(object).data_mut() = ObjectData::Table {
                kind: kind.bits(),
                table: fresh.word(),
            };
            return Ok(fresh);
        };
        if table.used() < table.capacity() {
            return Ok(table);
        }
        let holes = table.used() - table.live();
        // A weak collection's is laid out again in place, the entries the collector found dead
        // leaving holes, so a loop of fresh keys leaves no old table behind it for a major.
        if kind.weak() && holes >= table.capacity() / 2 {
            table.compact();
            return Ok(table);
        }
        let capacity = if holes < table.capacity() / 2 {
            table.capacity() * 2
        } else {
            table.capacity()
        };
        // Past the most a table holds, or past the room the cage has for it, as a larger table
        // than the machine can give.
        match (capacity <= contract::TABLE_MAX_CAPACITY)
            .then(|| self.rebuild(object, table, capacity))
            .flatten()
        {
            Some(fresh) => Ok(fresh),
            None => self.throw_range_error(
                crate::message::Message::CollectionGrowFailed,
                &[name_of(kind)],
            ),
        }
    }

    /// The hash of a key under `SameValueZero`, as a table files it.
    ///
    /// `+0` and `-0` hash alike and so does every `NaN`, and a string hashes by its text. The
    /// answer is mixed, since a bucket takes its low bits.
    pub(crate) fn table_hash(&mut self, key: Value) -> u32 {
        // And with the engine's seed in it, the mix is invertible, so without it a page could
        // compute the numbers that land in one bucket and fill a `Map` with them.
        mix(self.raw_hash(key) ^ self.strings.seed()) as u32
    }

    fn raw_hash(&mut self, key: Value) -> u64 {
        if key.is_string() {
            let id = StringId::from_raw(key.as_handle());
            return u64::from(self.strings.hash_of(id)) ^ STRING_TAG;
        }
        // A `BigInt` by its value, as a string by its text, `BigInt(1)` and `1n` are two cells and
        // one key, and `new Set([2n ** 64n, 2n ** 64n])` holds one entry.
        if key.is_bigint() {
            let value = self.bigint_of(key);
            let mut hash = BIGINT_TAG ^ u64::from(value.negative);
            for &limb in value.limbs {
                hash = (hash.rotate_left(29) ^ limb).wrapping_mul(BITS_TAG);
            }
            return hash;
        }
        if let Some(number) = key.to_number() {
            // `-0` folds onto `+0` and every `NaN` onto one, which is exactly what `SameValueZero`
            // says about them.
            let normalized = if number == 0.0 {
                0.0
            } else if number.is_nan() {
                f64::NAN
            } else {
                number
            };
            return normalized.to_bits().wrapping_mul(BITS_TAG);
        }
        key.bits().wrapping_mul(BITS_TAG)
    }

    /// The entry holding a key, in a table.
    fn find_in(&mut self, table: Table, hash: u32, key: Value) -> Option<u32> {
        table.find(hash, key, |held| self.same_value_zero(held, key))
    }

    /// The table a collection holds and the entry holding a key, if present.
    fn table_find(&mut self, object: ObjectId, key: Value) -> Option<(Table, u32)> {
        let table = self.table_of(object)?;
        if table.live() == 0 {
            return None;
        }
        let hash = self.table_hash(key);
        self.find_in(table, hash, key).map(|entry| (table, entry))
    }

    /// Whether the collection has a key.
    pub(crate) fn table_has(&mut self, object: ObjectId, key: Value) -> bool {
        self.table_find(object, key).is_some()
    }

    /// The value under a key, or `undefined`.
    pub(crate) fn table_get(&mut self, object: ObjectId, key: Value) -> Value {
        self.table_find(object, key)
            .map_or(Value::UNDEFINED, |(table, entry)| table.value(entry))
    }

    /// `Map.prototype.set` and `Set.prototype.add`, overwriting a held key's value or appending.
    ///
    /// # Errors
    /// A `RangeError` where the collection is as large as a collection gets.
    pub(crate) fn table_set(&mut self, object: ObjectId, key: Value, value: Value) -> JsResult<()> {
        // `-0` is stored as `+0`, the key it becomes is the key that comes back out of `keys()`.
        let key = if key.to_number() == Some(0.0) {
            Value::int(0)
        } else {
            key
        };
        let (kind, table) = self
            .collection(object)
            .expect("the caller checked the collection");
        // A weak key's identity is what the table remembers (`crate::host::pristine`).
        if matches!(kind, TableKind::WeakMap | TableKind::WeakSet) && key.is_object() {
            self.unpristine_identity(ObjectId::from_raw(key.as_handle()));
        }
        let hash = self.table_hash(key);
        if let Some(table) = table
            && let Some(entry) = self.find_in(table, hash, key)
        {
            table.set_value(entry, value);
        } else {
            let table = self.room_for_one(object, kind, table)?;
            table.append(hash, key, value);
        }
        self.objects.remember(object);
        Ok(())
    }

    /// `delete`, reporting whether there was anything there.
    ///
    /// A table left a quarter full is rebuilt at half its room.
    pub(crate) fn table_delete(&mut self, object: ObjectId, key: Value) -> bool {
        let Some((table, entry)) = self.table_find(object, key) else {
            return false;
        };
        table.remove(entry);
        if table.capacity() > contract::TABLE_MIN_CAPACITY && table.live() < table.capacity() / 4 {
            self.rebuild(object, table, table.capacity() / 2);
        }
        true
    }

    /// Empties a collection.
    ///
    /// A larger table is rebuilt at the least room, and iterators on it restart on the new one. A
    /// table at the least room is emptied in place.
    pub(crate) fn table_clear(&mut self, object: ObjectId) {
        let Some(table) = self.table_of(object) else {
            return;
        };
        table.clear();
        if table.capacity() > contract::TABLE_MIN_CAPACITY {
            self.rebuild(object, table, contract::TABLE_MIN_CAPACITY);
        }
    }

    /// Makes smaller the weak tables a major found idle and three quarters empty.
    ///
    /// Run once the sweep is done ([`Engine::sparse_weak`]). A weak table has no iterator, so
    /// nothing follows the old run, which the next collection frees. Where the cage has no room for
    /// a smaller run, the table keeps its own.
    pub(crate) fn shrink_sparse_weak(&mut self) {
        for object in std::mem::take(&mut self.sparse_weak) {
            let object = ObjectId::from_raw(object);
            let Some((kind, Some(table))) = self.collection(object) else {
                continue;
            };
            if kind.weak() && table.sparse() {
                self.rebuild(object, table, table.room_for_live());
            }
        }
    }

    /// How many entries a collection holds.
    pub(crate) fn table_size(&self, object: ObjectId) -> u32 {
        self.table_of(object).map_or(0, Table::live)
    }

    /// The first `most` of [`Self::table_entries`], for a rendering that writes no more.
    pub(crate) fn first_table_entries(&self, object: ObjectId, most: usize) -> Vec<(Value, Value)> {
        self.table_of(object).map_or_else(Vec::new, |table| {
            table
                .entries()
                .take(most)
                .map(|(_, key, value)| (key, value))
                .collect()
        })
    }

    /// The entries in order, holes dropped.
    ///
    /// A snapshot, as a set operation wants, since `a.union(b)` must not see its own result being
    /// filled.
    pub(crate) fn table_entries(&self, object: ObjectId) -> Vec<(Value, Value)> {
        self.table_of(object).map_or_else(Vec::new, |table| {
            table
                .entries()
                .map(|(_, key, value)| (key, value))
                .collect()
        })
    }

    /// A fresh iterator over a collection, at its first entry.
    ///
    /// The collection gets a table if it has none, for the iterator to walk and to see later
    /// entries.
    pub(crate) fn new_table_iterator(
        &mut self,
        prototype: ObjectId,
        target: ObjectId,
        kind: IterKind,
    ) -> ObjectId {
        let table = self.walked_table(target);
        let set = if table.kind().keys_only() {
            contract::ITERATOR_OF_SET
        } else {
            0
        };
        let object = self.new_object(prototype);
        *self.objects.get_mut(object).data_mut() = ObjectData::TableIterator {
            state: kind.bits() | set,
            table: table.word(),
        };
        object
    }

    /// The table an iterator walks, its own or a fresh one where it has none.
    pub(crate) fn walked_table(&mut self, target: ObjectId) -> Table {
        let (of, table) = self
            .collection(target)
            .expect("the caller checked the collection");
        if let Some(table) = table {
            return table;
        }
        let fresh = self.fresh_table(contract::TABLE_MIN_CAPACITY, of);
        *self.objects.get_mut(target).data_mut() = ObjectData::Table {
            kind: of.bits(),
            table: fresh.word(),
        };
        fresh
    }

    /// The next entry an iterator hands out, or `None` once it has run out.
    ///
    /// A run-out iterator stays so, having let go of its table.
    pub(crate) fn table_iterator_step(&mut self, iterator: ObjectId) -> Option<(Value, Value)> {
        let ObjectData::TableIterator { state, table } = *self.objects.get(iterator).data() else {
            return None;
        };
        let table = Table::at(table)?;
        let (table, entry) =
            crate::heap::ordered::settle(table, state >> contract::ITERATOR_ENTRY_SHIFT);
        let found = table.next_live(entry);
        let (next, held) = match found {
            Some(entry) => (entry + 1, table.word()),
            None => (entry, 0),
        };
        let flags = state & ((1 << contract::ITERATOR_ENTRY_SHIFT) - 1);
        *self.objects.get_mut(iterator).data_mut() = ObjectData::TableIterator {
            state: flags | next << contract::ITERATOR_ENTRY_SHIFT,
            table: held,
        };
        found.map(|entry| (table.key(entry), table.value(entry)))
    }

    /// Moves an iterator onto the table that replaced its own, at its place's entry.
    pub(crate) fn settle_table_iterator(&mut self, iterator: ObjectId) {
        let ObjectData::TableIterator { state, table } = *self.objects.get(iterator).data() else {
            return;
        };
        let Some(table) = Table::at(table) else {
            return;
        };
        let (table, entry) =
            crate::heap::ordered::settle(table, state >> contract::ITERATOR_ENTRY_SHIFT);
        let flags = state & ((1 << contract::ITERATOR_ENTRY_SHIFT) - 1);
        *self.objects.get_mut(iterator).data_mut() = ObjectData::TableIterator {
            state: flags | entry << contract::ITERATOR_ENTRY_SHIFT,
            table: table.word(),
        };
    }

    /// What an iterator hands out next, a key, a value or a fresh `[key, value]`.
    pub(crate) fn table_iterator_item(
        &mut self,
        iterator: ObjectId,
        kind: IterKind,
    ) -> Option<Value> {
        let (key, value) = self.table_iterator_step(iterator)?;
        Some(match kind {
            IterKind::Key => key,
            IterKind::Value => value,
            IterKind::Entry => {
                let pair = self.new_array_of_values([key, value]);
                Value::object(pair.raw())
            }
        })
    }

    /// A set's values, or what is left for a key or value iterator.
    ///
    /// Read straight off the table, as `[...set]` gathers them where iterating is the realm's.
    pub(crate) fn iterated_table(&mut self, object: ObjectId) -> Option<Vec<Value>> {
        let (table, from, kind) = self.plain_table_walk(object)?;
        let values = self.table_values(table, from, kind);
        self.run_out(object);
        Some(values)
    }

    /// [`Engine::iterated_table`]'s values as an array, copied off the table into its run.
    pub(crate) fn array_of_table(&mut self, object: ObjectId) -> Option<ObjectId> {
        use crate::heap::object::kind;
        let (table, from, half) = self.plain_table_walk(object)?;
        let Some((table, from)) = table.map(|table| crate::heap::ordered::settle(table, from))
        else {
            return Some(self.new_array(Vec::new()));
        };
        let values = || {
            table
                .entries()
                .filter(move |&(entry, ..)| entry >= from)
                .map(move |(_, key, value)| if half == IterKind::Key { key } else { value })
        };
        // Walked twice, first for the count and the kind that admits them all, then into the run.
        // The table holds them throughout, so making the array collects nothing.
        let (left, of) = values().fold((0, kind::PACKED_SMI), |(count, of), value| {
            (count + 1, kind::join(of, kind::of(value)))
        });
        let array = self.new_array_from(
            Counted {
                inner: values(),
                left,
            },
            of,
        );
        self.run_out(object);
        Some(array)
    }

    /// The values [`Engine::iterated_table`] would gather, held by the table alone.
    ///
    /// Nothing is rooted and no iterator run out ([`Engine::run_out`]), so the caller must root
    /// them before letting go of `object`.
    pub(crate) fn table_walked(&self, object: ObjectId) -> Option<smallvec::SmallVec<[Value; 16]>> {
        let (table, from, kind) = self.plain_table_walk(object)?;
        let Some(table) = table else {
            return Some(smallvec::SmallVec::new());
        };
        let (table, from) = crate::heap::ordered::settle(table, from);
        Some(
            table
                .entries()
                .filter(|&(entry, ..)| entry >= from)
                .map(|(_, key, value)| if kind == IterKind::Key { key } else { value })
                .collect(),
        )
    }

    /// An iterator [`Engine::table_walked`] read to its end, run out and its table let go of.
    ///
    /// So it never sees later entries. Nothing for a set.
    pub(crate) fn run_out(&mut self, object: ObjectId) {
        if let ObjectData::TableIterator { state, .. } = *self.objects.get(object).data() {
            *self.objects.get_mut(object).data_mut() =
                ObjectData::TableIterator { state, table: 0 };
        }
    }

    /// The table [`Engine::iterated_table`] reads, its first entry and which half it takes.
    ///
    /// Where iterating `object` is the realm's, by that function's rules.
    fn plain_table_walk(&self, object: ObjectId) -> Option<(Option<Table>, u32, IterKind)> {
        let iterator_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        let own = |engine: &Self, of: ObjectId, key| {
            engine
                .shapes
                .lookup(engine.objects.get(of).shape, key)
                .is_some()
        };
        let prototype = self.ordinary_prototype_of(object);
        match *self.objects.get(object).data() {
            ObjectData::Table { kind, table } if kind == TableKind::Set.bits() => {
                let plain = prototype.is_some()
                    && prototype == self.realm.set_prototype
                    && !own(self, object, iterator_key)
                    && self.untouched(Protected::SetIterator)
                    && self.untouched(Protected::SetIteratorNext);
                plain.then(|| (Table::at(table), 0, IterKind::Key))
            }
            ObjectData::TableIterator { state, table } => {
                let kind = IterKind::from_bits(state);
                let (home, next) = if state & contract::ITERATOR_OF_SET != 0 {
                    (
                        self.realm.set_iterator_prototype,
                        Protected::SetIteratorNext,
                    )
                } else {
                    (
                        self.realm.map_iterator_prototype,
                        Protected::MapIteratorNext,
                    )
                };
                let plain = kind != IterKind::Entry
                    && self.effects.is_none()
                    && prototype.is_some()
                    && prototype == home
                    && self.ordinary_prototype_of(home) == self.realm.iterator_prototype
                    && !own(self, object, iterator_key)
                    && !own(self, object, self.realm.keys.next)
                    && !own(self, home, iterator_key)
                    && self.untouched(Protected::IteratorSelf)
                    && self.untouched(next);
                plain.then(|| {
                    (
                        Table::at(table),
                        state >> contract::ITERATOR_ENTRY_SHIFT,
                        kind,
                    )
                })
            }
            _ => None,
        }
    }

    /// A table's keys or values from `from` on, held while the caller builds its array.
    ///
    /// An iterator that let go of its table was all that held them.
    fn table_values(&mut self, table: Option<Table>, from: u32, kind: IterKind) -> Vec<Value> {
        let Some(table) = table else {
            return Vec::new();
        };
        let (table, from) = crate::heap::ordered::settle(table, from);
        let mut values = Vec::with_capacity(table.live() as usize);
        for (entry, key, value) in table.entries() {
            if entry >= from {
                self.push_rooted(&mut values, if kind == IterKind::Key { key } else { value });
            }
        }
        values
    }

    /// The iterator behind a `for…of` step whose `next` is still the realm's own.
    ///
    /// That `next` is the table's step wrapped in a `{value, done}` the step reads straight back.
    pub(crate) fn intrinsic_table_iterator(
        &self,
        iterator: Value,
        next: Value,
    ) -> Option<(ObjectId, IterKind)> {
        if !iterator.is_object()
            || !next.is_object()
            || (self.effects.is_some() && !self.temporary(iterator))
        {
            return None;
        }
        let object = ObjectId::from_raw(iterator.as_handle());
        let ObjectData::TableIterator { state, .. } = *self.objects.get(object).data() else {
            return None;
        };
        let own = if state & contract::ITERATOR_OF_SET != 0 {
            self.realm.set_iterator_next
        } else {
            self.realm.map_iterator_next
        };
        (own.is_some() && next.as_handle() == own.raw())
            .then_some((object, IterKind::from_bits(state)))
    }

    /// The iterator an object is, over a map (`set` false) or a set (`set` true).
    ///
    /// # Errors
    /// A `TypeError` naming the method for anything else, as `%MapIteratorPrototype%.next` refuses
    /// a set's iterator.
    pub(crate) fn this_iterator(
        &mut self,
        this: Value,
        set: bool,
        what: &str,
    ) -> JsResult<(ObjectId, IterKind)> {
        if this.is_object() {
            let object = ObjectId::from_raw(this.as_handle());
            if let ObjectData::TableIterator { state, .. } = *self.objects.get(object).data()
                && (state & contract::ITERATOR_OF_SET != 0) == set
            {
                return Ok((object, IterKind::from_bits(state)));
            }
        }
        let method = format!(
            "{} Iterator.prototype.{what}",
            if set { "Set" } else { "Map" }
        );
        let shown = self.describe(this);
        self.throw_type_error(
            crate::message::Message::IncompatibleMethodReceiver,
            &[&method, &shown],
        )
    }

    /// What an open iterator has still to yield, without advancing it.
    ///
    /// For an inspector describing it, with the kind, and `None` for no such iterator.
    #[must_use]
    pub fn preview_iterator(&self, object: ObjectId) -> Option<(IterKind, Vec<(Value, Value)>)> {
        self.door_object(object);
        let ObjectData::TableIterator { state, table } = *self.objects.get(object).data() else {
            return None;
        };
        let kind = IterKind::from_bits(state);
        let Some(table) = Table::at(table) else {
            return Some((kind, Vec::new()));
        };
        let (table, entry) =
            crate::heap::ordered::settle(table, state >> contract::ITERATOR_ENTRY_SHIFT);
        let left = table
            .entries()
            .filter(|&(at, ..)| at >= entry)
            .map(|(_, key, value)| (key, value))
            .collect();
        Some((kind, left))
    }

    /// Which kind of collection an open iterator walks, `"map"` or `"set"`.
    ///
    /// By the iterator's own flag, since a `Set`'s iterator and a `Map`'s `values()` both yield
    /// single values.
    #[must_use]
    pub fn iterator_collection(&self, object: ObjectId) -> Option<&'static str> {
        self.door_object(object);
        match *self.objects.get(object).data() {
            ObjectData::TableIterator { state, .. } if state & contract::ITERATOR_OF_SET != 0 => {
                Some("set")
            }
            ObjectData::TableIterator { .. } => Some("map"),
            _ => None,
        }
    }
}

/// Spreads a hash's bits over all of it, by the murmur3 finalizer.
///
/// A bucket is the low bits of a hash, which raw key hashes leave nearly empty.
const fn mix(hash: u64) -> u64 {
    let mut held = hash;
    held ^= held >> 33;
    held = held.wrapping_mul(0xff51_afd7_ed55_8ccd);
    held ^= held >> 33;
    held = held.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    held ^= held >> 33;
    held
}

/// What a kind of collection is called in an error message.
const fn name_of(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Map => "Map",
        TableKind::Set => "Set",
        TableKind::WeakMap => "WeakMap",
        TableKind::WeakSet => "WeakSet",
    }
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::value::Value;

    thread_local! {
        /// The largest table a test's cage has room for.
        pub(super) static ROOM_UP_TO: std::cell::Cell<u32> = const { std::cell::Cell::new(u32::MAX) };
    }

    #[test]
    fn a_weak_table_the_collector_emptied_is_laid_out_again_in_its_own_run() {
        let mut engine = Engine::new();
        // Its premise is the one collection that finds the keys dead, which the stress switches
        // multiply.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.stressing_gc()
        {
            return;
        }
        // 64 keys held, 1500 not, in a table of 2048 entries.
        engine
            .eval(
                "var kept = [], m = new WeakMap(); \
                 for (var i = 0; i < 64; i++) { var k = { i: i }; kept.push(k); m.set(k, i); } \
                 for (var i = 0; i < 1500; i++) m.set({}, -1); 0",
            )
            .expect("the table");
        let m = crate::heap::object::ObjectId::from_raw(engine.eval("m").expect("m").as_handle());
        let table = |engine: &Engine| {
            let (_, table) = engine.collection(m).expect("a collection");
            table.expect("a table")
        };
        let before = table(&engine);
        assert_eq!((before.capacity(), before.used()), (2048, 1564));
        engine.collect();
        assert_eq!(
            table(&engine).live(),
            64,
            "the collection found the rest dead"
        );
        // Filled to its room and one more, more than half of it holes.
        engine
            .eval("for (var i = 0; i < 485; i++) m.set({}, -2); 0")
            .expect("the fill");
        let after = table(&engine);
        assert_eq!(
            after.word(),
            before.word(),
            "a run of its own, not a new one"
        );
        assert_eq!(
            (after.capacity(), after.used(), after.live()),
            (2048, 549, 549)
        );
        assert_eq!(
            engine
                .eval_to_string(
                    "kept.every(function (k, i) { return m.get(k) === i && m.has(k); }) && !m.has({}) && m.delete(kept[3]) && !m.has(kept[3])"
                )
                .expect("asked"),
            "true"
        );
    }

    #[test]
    fn an_old_collection_shrunk_by_deletes_keeps_its_table_through_minors() {
        let mut engine = Engine::new();
        engine
            .eval(
                "var m = new Map(), s = new Set(), c = new Map(); \
                 for (var i = 0; i < 4096; i++) { m.set(i, { v: i }); s.add('k' + i); c.set(i, i); } 0",
            )
            .expect("the collections");
        // Old, so a minor walks them only where something remembered them.
        engine.collect_major();
        engine.collect_major();
        engine
            .eval("for (var i = 0; i < 4000; i++) { m.delete(i); s.delete('k' + i); } c.clear(); c.set(7, 7); 0")
            .expect("the deletes");
        for _ in 0..4 {
            engine
                .eval("var junk = []; for (var i = 0; i < 50000; i++) junk.push({ i: i, t: 'x' + i }); junk = null; 0")
                .expect("the churn");
            engine.collect();
        }
        assert_eq!(
            engine
                .eval_to_string(
                    "var ok = true; for (var i = 4000; i < 4096; i++) ok = ok && m.get(i).v === i && s.has('k' + i); \
                     [ok, m.size, s.size, c.get(7), [...m.keys()].length].join()"
                )
                .expect("asked")
                .trim_matches(['"', '\'']),
            "true,96,96,7,96"
        );
    }

    #[test]
    fn an_idle_weak_table_the_collector_emptied_gives_its_room_back() {
        let mut engine = Engine::new();
        // Its premise is two majors and nothing between, which the stress switches multiply.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.stressing_gc()
        {
            return;
        }
        engine
            .eval(
                "var kept = [], m = new WeakMap(); \
                 for (var i = 0; i < 64; i++) { var k = { i: i }; kept.push(k); m.set(k, i); } \
                 for (var i = 0; i < 1500; i++) m.set({}, -1); 0",
            )
            .expect("the table");
        let m = crate::heap::object::ObjectId::from_raw(engine.eval("m").expect("m").as_handle());
        let table = |engine: &Engine| {
            let (_, table) = engine.collection(m).expect("a collection");
            table.expect("a table")
        };
        let before = table(&engine).capacity();
        assert!(before >= 1024, "{before} entries of room");
        engine.collect_major();
        assert_eq!(
            (table(&engine).capacity(), table(&engine).live()),
            (before, 64),
            "one major cannot tell an idle table from one refilled between majors"
        );
        engine.collect_major();
        assert_eq!(
            (table(&engine).capacity(), table(&engine).live()),
            (128, 64),
            "idle across two majors, its room goes back"
        );
        assert_eq!(
            engine
                .eval_to_string(
                    "kept.every(function (k, i) { return m.get(k) === i && m.has(k); }) && !m.has({})"
                )
                .expect("asked"),
            "true"
        );
    }

    #[test]
    fn a_table_the_cage_has_no_room_for_is_a_range_error_and_the_old_one_stays() {
        let mut engine = Engine::new();
        ROOM_UP_TO.set(64);
        let said = engine.eval_to_string(
            "const m = new Map(), s = new Set(); let refused = [];
             for (const [c, add] of [[m, (i) => m.set(i, i)], [s, (i) => s.add(i)]]) {
               try { for (let i = 0; i < 1000; i++) add(i); } catch (e) { refused.push(e.message) }
             }
             [refused.join(), m.size, m.get(63), s.size, s.has(63), m.delete(5), m.size].join('|')",
        );
        ROOM_UP_TO.set(u32::MAX);
        assert_eq!(
            said.as_deref().map(|text| text.trim_matches(['"', '\''])),
            Ok("Map maximum size exceeded,Set maximum size exceeded|64|63|64|true|true|63")
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no system generator to ask")]
    fn two_engines_file_a_key_under_two_hashes() {
        let (mut one, mut other) = (Engine::new(), Engine::new());
        for key in [Value::number(1.5), Value::int(7)] {
            assert_eq!(one.table_hash(key), one.table_hash(key));
            assert_ne!(one.table_hash(key), other.table_hash(key));
        }
    }

    #[test]
    fn two_engines_of_one_configured_seed_file_a_key_alike() {
        let seeded = || {
            Engine::with_config(crate::host::Config {
                hash_seed: Some(0x5eed),
                ..crate::host::Config::default()
            })
        };
        let (mut one, mut other) = (seeded(), seeded());
        assert_eq!(one.strings.seed(), 0x5eed);
        let text = Value::from_string(one.strings.from_str("a name"));
        let same = Value::from_string(other.strings.from_str("a name"));
        for (key, other_key) in [
            (Value::number(1.5), Value::number(1.5)),
            (Value::int(7), Value::int(7)),
            (text, same),
        ] {
            assert_eq!(one.table_hash(key), other.table_hash(other_key));
        }
    }
}
