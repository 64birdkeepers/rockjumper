// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hidden classes, an object's layout kept apart from its contents.
//!
//! A [`Shape`] is a layout objects share, so `p.x` is the shape's slot for `x`, the question an
//! inline cache answers by the shape's identity. Shapes form a transition tree including the
//! prototype, and one past [`TABLE_THRESHOLD`] properties builds a shared map.

/// The layout tables' hash map, seeded per process so a page cannot arrange collisions.
pub(crate) type KeyMap<K, V> = std::collections::HashMap<K, V, crate::os::random::Seeded>;

/// How far past what an object needs [`Shapes::room_after`] looks.
const AHEAD: usize = 8;

use super::arena::{Arena, Id};
use super::object::{ObjectId, PropertyKey};
use super::string::StringId;

/// A handle to a shape.
pub(crate) type ShapeId = Id<Shape>;

/// What a property is allowed to do.
///
/// The three the specification names, plus internal storage flags. A lazy function prototype
/// reserves one slot but cannot be read as data until its object has been materialized.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Attributes(u8);

impl Attributes {
    /// The property may be assigned to.
    pub const WRITABLE: Self = Self(1 << 0);
    /// The property shows up in `for…in` and `Object.keys`.
    pub const ENUMERABLE: Self = Self(1 << 1);
    /// The property may be deleted or redefined.
    pub const CONFIGURABLE: Self = Self(1 << 2);
    /// The slot holds a getter and a setter rather than a value.
    pub const ACCESSOR: Self = Self(1 << 3);
    /// An ordinary function prototype not yet allocated, materialized before any descriptor.
    pub(crate) const LAZY_PROTOTYPE: Self = Self(1 << 4);

    /// What a plain assignment creates, all three, and not an accessor.
    pub const DEFAULT: Self = Self(0b111);
    /// Most standard library properties, writable and configurable but not enumerable.
    pub const BUILTIN: Self = Self(0b101);
    /// Nothing, not writable, not enumerable, not configurable.
    pub const NONE: Self = Self(0);

    /// Whether every flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// This set with `other` added.
    #[inline]
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// This set with `other` removed.
    #[inline]
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// This set with `other` added or removed according to `on`.
    #[inline]
    #[must_use]
    pub const fn set(self, other: Self, on: bool) -> Self {
        if on {
            self.with(other)
        } else {
            self.without(other)
        }
    }

    /// Whether the property may be assigned to.
    #[inline]
    #[must_use]
    pub const fn is_writable(self) -> bool {
        self.contains(Self::WRITABLE)
    }

    /// Whether the property is enumerable.
    #[inline]
    #[must_use]
    pub const fn is_enumerable(self) -> bool {
        self.contains(Self::ENUMERABLE)
    }

    /// Whether the property may be deleted or redefined.
    #[inline]
    #[must_use]
    pub const fn is_configurable(self) -> bool {
        self.contains(Self::CONFIGURABLE)
    }

    /// Whether the slot holds a getter/setter pair.
    #[inline]
    #[must_use]
    pub const fn is_accessor(self) -> bool {
        self.contains(Self::ACCESSOR)
    }

    /// Whether the named slot already holds the value a read must return.
    #[inline]
    #[must_use]
    pub(crate) const fn is_direct_data(self) -> bool {
        self.0 & (Self::ACCESSOR.0 | Self::LAZY_PROTOTYPE.0) == 0
    }

    /// The raw bits, for a hash key.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

impl std::fmt::Debug for Attributes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        out.push(if self.is_writable() { 'w' } else { '-' });
        out.push(if self.is_enumerable() { 'e' } else { '-' });
        out.push(if self.is_configurable() { 'c' } else { '-' });
        if self.is_accessor() {
            out.push('a');
        }
        if self.contains(Self::LAZY_PROTOTYPE) {
            out.push('l');
        }
        f.write_str(&out)
    }
}

/// Where a property's value lives, and what it is allowed to do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Location {
    /// The index into the object's value run, an accessor taking two slots.
    pub slot: u32,
    /// The property's attributes.
    pub attributes: Attributes,
}

/// What a field holds, kept on the layout that added it.
///
/// Every representation is held in place, since NaN-boxing keeps all in one word.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u8)]
#[non_exhaustive]
pub enum Rep {
    /// Nothing yet, a field made before its first value.
    None = 0,
    /// An int32.
    Smi = 1,
    /// A number, an int32 or a double.
    Number = 2,
    /// `null` or `undefined` and nothing else yet.
    Nullish = 3,
    /// An object of the owner's field type, read with nothing to check.
    Object = 4,
    /// An object, `null` or `undefined`.
    ObjectOrNullish = 5,
    /// Anything.
    #[default]
    Tagged = 6,
}

impl Rep {
    /// The narrowest representation that holds `value`.
    #[must_use]
    pub fn of(value: crate::value::Value) -> Self {
        if value.is_int() {
            Self::Smi
        } else if value.is_number() {
            Self::Number
        } else if value.is_object() {
            Self::Object
        } else if value.is_nullish() {
            Self::Nullish
        } else {
            Self::Tagged
        }
    }

    /// Whether `value` fits this representation.
    #[inline]
    #[must_use]
    pub fn fits(self, value: crate::value::Value) -> bool {
        match self {
            Self::None => false,
            Self::Smi => value.is_int(),
            Self::Number => value.is_number(),
            Self::Nullish => value.is_nullish(),
            Self::Object => value.is_object(),
            Self::ObjectOrNullish => value.is_object() || value.is_nullish(),
            Self::Tagged => true,
        }
    }

    /// The narrowest representation holding what either holds.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::None, other) | (other, Self::None) => other,
            (Self::Smi, Self::Number) | (Self::Number, Self::Smi) => Self::Number,
            (
                Self::Nullish | Self::Object | Self::ObjectOrNullish,
                Self::Nullish | Self::Object | Self::ObjectOrNullish,
            ) => Self::ObjectOrNullish,
            _ => Self::Tagged,
        }
    }
}

/// What a field is to hold, its representation and, for objects, their layout.
///
/// [`ShapeId::NONE`] for any.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Fit {
    pub rep: Rep,
    pub(crate) field_type: ShapeId,
}

impl Fit {
    /// Anything, as an accessor's pair, a lazy prototype's slot or an own layout's field.
    pub const TAGGED: Self = Self {
        rep: Rep::Tagged,
        field_type: ShapeId::NONE,
    };

    /// In a mask of [`Fit::classes`], `null` and `undefined` fit too.
    pub(crate) const NULLISH: u8 = 1 << 5;
    /// In a [`Fit::classes`] mask, an object fits where it is of the field's type.
    pub(crate) const TYPED: u8 = 1 << 6;

    /// The value classes the field holds with nothing more to ask, a bit each.
    #[must_use]
    pub const fn classes(self) -> u8 {
        const DOUBLE: u8 = 1 << 0;
        const INT: u8 = 1 << 1;
        const SINGLETON: u8 = 1 << 2;
        const OBJECT: u8 = 1 << 3;
        const OTHER: u8 = 1 << 4;
        let object = if self.field_type.is_none() {
            OBJECT
        } else {
            Self::TYPED
        };
        match self.rep {
            Rep::None => 0,
            Rep::Smi => INT,
            Rep::Number => INT | DOUBLE,
            Rep::Nullish => Self::NULLISH,
            Rep::Object => object,
            Rep::ObjectOrNullish => object | Self::NULLISH,
            Rep::Tagged => DOUBLE | INT | SINGLETON | OBJECT | OTHER,
        }
    }

    /// Nothing yet ([`Rep::None`]).
    pub const NONE: Self = Self {
        rep: Rep::None,
        field_type: ShapeId::NONE,
    };

    /// A representation with no layout named.
    #[must_use]
    pub const fn rep(rep: Rep) -> Self {
        Self {
            rep,
            field_type: ShapeId::NONE,
        }
    }

    /// What holds both, the representations joined and the shared layout kept.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        let rep = self.rep.join(other.rep);
        let field_type = match (self.rep, other.rep) {
            _ if !matches!(rep, Rep::Object | Rep::ObjectOrNullish) => ShapeId::NONE,
            (Rep::None | Rep::Nullish, _) => other.field_type,
            (_, Rep::None | Rep::Nullish) => self.field_type,
            _ if self.field_type == other.field_type => self.field_type,
            _ => ShapeId::NONE,
        };
        Self { rep, field_type }
    }

    /// Whether everything `other` holds, this holds too.
    #[must_use]
    pub fn holds(self, other: Self) -> bool {
        self.join(other) == self
    }
}

/// Whether a [`Fit::classes`] mask takes `value` with nothing more to ask.
#[inline(always)]
#[must_use]
pub(crate) const fn fit_admits(mask: u8, value: crate::value::Value) -> bool {
    mask >> value.class() & 1 != 0 || mask & Fit::NULLISH != 0 && value.is_nullish()
}

/// What an own layout says, as another thread's reader gets it ([`Shapes::own_table`]).
#[derive(Clone, Debug)]
pub(crate) struct OwnTable {
    /// What the layout held when its table was last made whole.
    base: std::rc::Rc<KeyMap<PropertyKey, Location>>,
    /// The properties added since, at most [`OwnTable::ADDED_MOST`], looked through singly.
    added: std::rc::Rc<[(PropertyKey, Location)]>,
}

impl OwnTable {
    /// How many properties are kept beside the table before it is made whole again.
    const ADDED_MOST: usize = 64;

    fn whole(properties: impl IntoIterator<Item = (PropertyKey, Location)>) -> Self {
        Self {
            base: std::rc::Rc::new(properties.into_iter().collect()),
            added: std::rc::Rc::from([]),
        }
    }

    /// Where `key` is, if the layout has it.
    #[must_use]
    pub(crate) fn get(&self, key: PropertyKey) -> Option<Location> {
        self.added
            .iter()
            .find(|held| held.0 == key)
            .map(|held| held.1)
            .or_else(|| self.base.get(&key).copied())
    }

    /// The table of the layout that adds `key` to this one's.
    ///
    /// Grown in place where no reader holds it any more, else copied whole every
    /// [`OwnTable::ADDED_MOST`] additions.
    fn with(mut self, key: PropertyKey, location: Location) -> Self {
        if self.added.is_empty()
            && let Some(base) = std::rc::Rc::get_mut(&mut self.base)
        {
            base.insert(key, location);
            return self;
        }
        let added = self.added.iter().copied().chain([(key, location)]);
        if self.added.len() < Self::ADDED_MOST {
            return Self {
                base: std::rc::Rc::clone(&self.base),
                added: added.collect(),
            };
        }
        let mut base = (*self.base).clone();
        base.extend(added);
        Self {
            base: std::rc::Rc::new(base),
            added: std::rc::Rc::from([]),
        }
    }
}

/// A layout's place in the transition tree ([`Shapes::lineage`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Lineage {
    parent: ShapeId,
    key: u64,
    attributes: u8,
    proto: ObjectId,
}

/// One object layout.
#[non_exhaustive]
pub struct Shape {
    /// The layout before this property was added, or [`ShapeId::NONE`] for the empty one.
    pub parent: ShapeId,
    /// The property this shape adds. Meaningless on the root.
    pub key: PropertyKey,
    /// Where that property's value goes.
    pub location: Location,
    /// The object's prototype, or [`ObjectId::NONE`] for `null`.
    pub proto: ObjectId,
    /// How many properties an object of this shape has.
    pub count: u32,
    /// How many value slots it needs, one per property, two per accessor.
    pub(crate) slot_count: u32,
    /// How many slots the record holds itself, fixed at the root.
    pub capacity: rockjumper_jit::layout::Capacity,
    /// The shapes reached by adding one more property, shared between objects.
    transitions: Transitions,
    /// Built once the chain is long enough that walking it stops being cheap, see [`Table`].
    table: Option<Table>,
    /// [`Shape::UNIQUE`] and [`Shape::STABLE`] in one byte, keeping the record small.
    flags: u8,
    /// What this shape's property holds, for this layout and all below it.
    ///
    /// Read through [`Shape::fit`], apart from its type to keep the record small.
    rep: Rep,
    field_type: ShapeId,
}

/// The layouts reached by adding one more property, none, one inline, or a table.
enum Transitions {
    None,
    One((PropertyKey, u8), ShapeId),
    Many(Box<KeyMap<(PropertyKey, u8), ShapeId>>),
}

impl Transitions {
    /// The layout the edge leads to, if it has been made.
    fn get(&self, edge: (PropertyKey, u8)) -> Option<ShapeId> {
        match self {
            Self::None => None,
            Self::One(held, target) => (*held == edge).then_some(*target),
            Self::Many(map) => map.get(&edge).copied(),
        }
    }

    /// Adds an edge, or points it at another layout.
    fn insert(&mut self, edge: (PropertyKey, u8), target: ShapeId) {
        match self {
            Self::None => *self = Self::One(edge, target),
            Self::One(held, existing) if *held == edge => *existing = target,
            Self::One(held, existing) => {
                let mut map = KeyMap::default();
                map.insert(*held, *existing);
                map.insert(edge, target);
                *self = Self::Many(Box::new(map));
            }
            Self::Many(map) => {
                map.insert(edge, target);
            }
        }
    }

    /// Every edge, its name and attributes' bits, with the layout it leads to.
    fn edges(&self) -> impl Iterator<Item = ((PropertyKey, u8), ShapeId)> + '_ {
        let (one, many) = match self {
            Self::None => (None, None),
            Self::One(edge, target) => (Some((*edge, *target)), None),
            Self::Many(map) => (
                None,
                Some(map.iter().map(|(edge, target)| (*edge, *target))),
            ),
        };
        one.into_iter().chain(many.into_iter().flatten())
    }

    /// Every layout an edge leads to.
    fn targets(&self) -> impl Iterator<Item = ShapeId> + '_ {
        let (one, many) = match self {
            Self::None => (None, None),
            Self::One(_, target) => (Some(*target), None),
            Self::Many(map) => (None, Some(map.values().copied())),
        };
        one.into_iter().chain(many.into_iter().flatten())
    }

    /// Keeps the edges whose layout `keep` accepts.
    fn retain(&mut self, mut keep: impl FnMut(ShapeId) -> bool) {
        match self {
            Self::None => {}
            Self::One(_, target) => {
                if !keep(*target) {
                    *self = Self::None;
                }
            }
            Self::Many(map) => {
                map.retain(|_, target| keep(*target));
                if map.is_empty() {
                    *self = Self::None;
                }
            }
        }
    }
}

/// A layout's lookup table, shared along a chain or owned by one object.
///
/// A shared layout sees its chain's entries up to its count.
enum Table {
    Own(Box<OwnMap>),
    Shared(std::rc::Rc<ChainTable>),
}

/// An own layout's table, its properties in the order they were added.
///
/// The order is the table's and not a chain's, so adding to an object used as a dictionary makes no
/// longer chain, and a deleted property's slot goes to the next one added. A deleted property
/// leaves a gap in the order, closed once the gaps outnumber the properties, with the index
/// renumbered rather than hashed again, so adding and deleting stay constant time on average and
/// a walk reads the order front to back.
#[derive(Clone, Default)]
struct OwnMap {
    /// Where each property is in `order`.
    index: KeyMap<PropertyKey, u32>,
    /// The properties in the order they were added, `None` where one was deleted.
    order: Vec<Option<(PropertyKey, Location)>>,
    /// The single slots deleted properties left, for the next data property.
    free: Vec<u32>,
    /// How many properties the object lost, counted to [`u8::MAX`], the table moving on with it.
    deletes: u8,
    /// How many times a dictionary's table moved to a fresh layout, as [`Shape::OBSERVED`] makes it.
    moves: u8,
    /// Where each place in the order goes when the gaps close, kept for the next time.
    moved: Vec<u32>,
    /// The bytes of the table the collector was told of ([`OwnMap::newly_held`]).
    charged: usize,
}

/// How many more gaps than properties an own table keeps before it closes them.
const GAPS: usize = 16;

impl OwnMap {
    /// A table of these properties, in this order.
    fn ordered(properties: impl IntoIterator<Item = (PropertyKey, Location)>) -> Self {
        let properties = properties.into_iter();
        let mut map = Self {
            index: KeyMap::with_capacity_and_hasher(
                properties.size_hint().0,
                crate::os::random::Seeded,
            ),
            order: Vec::with_capacity(properties.size_hint().0),
            free: Vec::new(),
            deletes: 0,
            moves: 0,
            moved: Vec::new(),
            charged: 0,
        };
        for (key, location) in properties {
            map.insert(key, location);
        }
        map
    }

    fn get(&self, key: PropertyKey) -> Option<Location> {
        let at = *self.index.get(&key)?;
        self.order[at as usize].map(|(_, location)| location)
    }

    fn get_mut(&mut self, key: PropertyKey) -> Option<&mut Location> {
        let at = *self.index.get(&key)?;
        self.order[at as usize]
            .as_mut()
            .map(|(_, location)| location)
    }

    fn contains_key(&self, key: PropertyKey) -> bool {
        self.index.contains_key(&key)
    }

    fn len(&self) -> usize {
        self.index.len()
    }

    /// Adds a property the table does not have, last in the order.
    fn insert(&mut self, key: PropertyKey, location: Location) {
        let at = u32::try_from(self.order.len()).expect("four billion properties");
        self.order.push(Some((key, location)));
        self.index.insert(key, at);
    }

    /// Takes a property out where `keep` lets it, answering where it was.
    ///
    /// `Err` with the property where `keep` refuses, one lookup for both.
    fn remove_unless(
        &mut self,
        key: PropertyKey,
        keep: impl FnOnce(Location) -> bool,
    ) -> Option<Result<Location, Location>> {
        let at = self.index.remove(&key)?;
        let (_, location) = self.order[at as usize].expect("an indexed property is in the order");
        // Kept the rare way, put back, so the common way is one lookup.
        if keep(location) {
            self.index.insert(key, at);
            return Some(Err(location));
        }
        self.vacate(at, location);
        Some(Ok(location))
    }

    /// Takes a property out, its slots kept for the next property added.
    fn remove(&mut self, key: PropertyKey) -> Option<Location> {
        let at = self.index.remove(&key)?;
        let (_, location) = self.order[at as usize].expect("an indexed property is in the order");
        self.vacate(at, location);
        Some(location)
    }

    /// Leaves a gap at `at` in the order and keeps the property's slots for the next one.
    fn vacate(&mut self, at: u32, location: Location) {
        self.deletes = self.deletes.saturating_add(1);
        self.order[at as usize] = None;
        self.free.push(location.slot);
        if location.attributes.is_accessor() {
            self.free.push(location.slot + 1);
        }
        if self.order.len() > 2 * self.index.len() + GAPS {
            self.close_gaps();
        }
    }

    /// Closes the gaps in the order, each property's place moved back by the gaps before it.
    fn close_gaps(&mut self) {
        let mut moved = std::mem::take(&mut self.moved);
        moved.clear();
        let mut kept = 0;
        for entry in &self.order {
            moved.push(kept);
            kept += u32::from(entry.is_some());
        }
        self.order.retain(Option::is_some);
        for at in self.index.values_mut() {
            *at = moved[*at as usize];
        }
        self.moved = moved;
    }

    /// A slot a deleted property left, for a property of one slot.
    fn take_slot(&mut self) -> Option<u32> {
        self.free.pop()
    }

    /// Every property in the order it was added.
    fn iter(&self) -> impl Iterator<Item = (PropertyKey, Location)> + '_ {
        self.order.iter().flatten().copied()
    }

    /// The bytes the table holds.
    fn memory(&self) -> usize {
        self.index.capacity() * (size_of::<(PropertyKey, u32)>() + 1)
            + self.order.capacity() * size_of::<Option<(PropertyKey, Location)>>()
            + (self.free.capacity() + self.moved.capacity()) * size_of::<u32>()
    }

    /// The bytes the table took from the allocator since the collector was last told, now told.
    ///
    /// A list that doubles takes a new one of the whole new size, twice what it grew by, and gives
    /// the old one back, which the allocator keeps for a while.
    fn newly_held(&mut self) -> usize {
        let held = self.memory();
        let grown = held.saturating_sub(self.charged);
        self.charged = self.charged.max(held);
        grown * 2
    }
}

/// The table one chain of shared layouts shares, and its entry count.
struct ChainTable {
    /// Each property the chain added, where it is, and the position it was added at.
    map: std::cell::RefCell<KeyMap<PropertyKey, (Location, u32)>>,
    /// The owner of each slot, the layout that added it ([`Shape::fit`]).
    slots: std::cell::RefCell<Vec<ShapeId>>,
    len: std::cell::Cell<u32>,
}

impl Table {
    /// Where the table puts a property and who added it, in one lookup.
    fn field(&self, key: PropertyKey, count: u32) -> (Option<Location>, ShapeId) {
        match self {
            Self::Own(map) => (map.get(key), ShapeId::NONE),
            Self::Shared(chain) => match chain.map.borrow().get(&key) {
                Some(&(location, at)) if at < count => (
                    Some(location),
                    chain
                        .slots
                        .borrow()
                        .get(location.slot as usize)
                        .copied()
                        .unwrap_or(ShapeId::NONE),
                ),
                _ => (None, ShapeId::NONE),
            },
        }
    }

    /// Every entry a layout of `count` properties sees, as a table of its own in the order added.
    fn visible(&self, count: u32) -> OwnMap {
        match self {
            Self::Own(map) => map.as_ref().clone(),
            Self::Shared(chain) => {
                let mut entries: Vec<(u32, PropertyKey, Location)> = chain
                    .map
                    .borrow()
                    .iter()
                    .filter(|&(_, &(_, at))| at < count)
                    .map(|(&key, &(location, at))| (at, key, location))
                    .collect();
                entries.sort_unstable_by_key(|&(at, _, _)| at);
                OwnMap::ordered(
                    entries
                        .into_iter()
                        .map(|(_, key, location)| (key, location)),
                )
            }
        }
    }

    /// A chain table holding `map`, in the order its properties were added.
    fn chain(map: KeyMap<PropertyKey, (Location, u32, ShapeId)>, len: u32) -> Self {
        let mut slots = Vec::new();
        for &(location, _, owner) in map.values() {
            let width = if location.attributes.is_accessor() {
                2
            } else {
                1
            };
            let end = (location.slot + width) as usize;
            if slots.len() < end {
                slots.resize(end, ShapeId::NONE);
            }
            slots[location.slot as usize..end].fill(owner);
        }
        let map = map
            .into_iter()
            .map(|(key, (location, at, _))| (key, (location, at)))
            .collect();
        Self::Shared(std::rc::Rc::new(ChainTable {
            map: std::cell::RefCell::new(map),
            slots: std::cell::RefCell::new(slots),
            len: std::cell::Cell::new(len),
        }))
    }

    /// The layout that added the property at `slot`, for a layout of `slot_count` slots.
    fn slot_owner(&self, slot: u32, slot_count: u32) -> Option<ShapeId> {
        match self {
            Self::Own(_) => None,
            Self::Shared(chain) => (slot < slot_count)
                .then(|| chain.slots.borrow().get(slot as usize).copied())
                .flatten()
                .filter(|owner| owner.is_some()),
        }
    }
}

/// How many properties a shape may have before it builds a lookup table.
///
/// Below this a walk is a handful of compares over hot memory.
pub(crate) const TABLE_THRESHOLD: u32 = 8;

/// How many removals [`Shapes::removal`] remembers before it forgets them all.
const REMOVALS_MOST: usize = 4096;

/// A shared layout with one key deleted, as [`Shapes::remove`] rebuilt it, for the next object of
/// that layout to take as it is.
pub(crate) struct Removal {
    /// The layout without the key.
    pub(crate) reduced: ShapeId,
    /// How many slots the reduced layout has.
    pub(crate) slots: u32,
    /// Each slot kept, an accessor's getter and setter one each.
    pub(crate) kept: Box<[Kept]>,
}

/// One slot a [`Removal`] keeps.
pub(crate) struct Kept {
    /// Its slot in the layout the key was deleted from.
    pub(crate) from: u32,
    /// Its slot in the reduced layout.
    pub(crate) to: u32,
    /// The owner of its field in the layout the key was deleted from.
    source: ShapeId,
    /// The owner of its field in the reduced layout, widened to hold what the source holds.
    owner: ShapeId,
}

/// How many properties a watched own layout may have to keep its plain run.
const KEPT_UNIQUE_RUN: u32 = 64;

/// How many properties an object gathers before its layout stops being shared.
pub(crate) const DICTIONARY_THRESHOLD: u32 = 1020;

/// How many times a learned dictionary's table moves to a fresh layout before no cache may learn it.
const DICTIONARY_MOVES: u8 = 16;

/// How many properties an own layout's object loses before its next edit makes it a dictionary.
///
/// One that lost fewer keeps a layout per edit, as a map read far more often than edited needs.
pub(crate) const DICTIONARY_DELETES: u8 = 8;

/// How many bytes dictionaries' tables grow by between two looks at whether they bring a major.
const OWN_ASKED_EVERY: usize = 1 << 20;

/// How far past [`DICTIONARY_THRESHOLD`] a layout stays shared while growing at the tip.
pub(crate) const CHAIN_THRESHOLD: u32 = 4096;

impl Shape {
    /// In the flags, a shape nothing may share, its object reshaped in place.
    pub(crate) const UNIQUE: u8 = 1;
    /// In the flags, no object has ever left this layout.
    pub(crate) const STABLE: u8 = 2;
    /// In the flags, a layout of arrays ([`Shapes::array_root_for`]).
    pub(crate) const ARRAY: u8 = 4;
    /// In the flags, a layout of typed arrays ([`Shapes::view_root_for`]).
    pub(crate) const VIEW: u8 = 8;
    /// In the flags, the layout of one object used as a dictionary, its table edited in place.
    ///
    /// Its id names the same object whatever it holds, so nothing may learn anything by it.
    pub(crate) const DICTIONARY: u8 = 16;
    /// In the flags, a dictionary whose table took a key since the last collection.
    const FRESH_KEYS: u8 = 32;
    /// In the flags, a dictionary some cache learned, whose next edit gives its object a fresh
    /// layout, the table moving to it, so what the cache learned stays true of the old.
    const OBSERVED: u8 = 64;
    /// In the flags, a dictionary moved so often while learned that no cache may learn it again,
    /// its table edited in place for good.
    const UNLEARNED: u8 = 128;
    /// The flags a layout hands to every layout built from it.
    const KIND: u8 = Self::ARRAY | Self::VIEW;

    /// Whether nothing else may share this shape ([`Shape::UNIQUE`]).
    #[inline]
    #[must_use]
    pub fn unique(&self) -> bool {
        self.flags & Self::UNIQUE != 0
    }

    /// Whether no object has ever left this layout ([`Shape::STABLE`]).
    #[inline]
    #[must_use]
    pub fn stable(&self) -> bool {
        self.flags & Self::STABLE != 0
    }

    /// Whether this is a dictionary's layout ([`Shape::DICTIONARY`]).
    #[inline]
    #[must_use]
    pub fn dictionary(&self) -> bool {
        self.flags & Self::DICTIONARY != 0
    }

    /// Whether this is a dictionary's layout no cache may learn ([`Shape::UNLEARNED`]).
    #[inline]
    #[must_use]
    pub(crate) fn unlearnable(&self) -> bool {
        self.flags & Self::UNLEARNED != 0
    }

    /// Whether this is a dictionary's layout no cache has learned, edited in place.
    #[inline]
    #[must_use]
    pub(crate) fn unlearned_dictionary(&self) -> bool {
        self.flags & (Self::DICTIONARY | Self::OBSERVED) == Self::DICTIONARY
    }

    /// Whether only an array has this layout ([`Shape::ARRAY`]).
    #[inline]
    #[must_use]
    pub fn array(&self) -> bool {
        self.flags & Self::ARRAY != 0
    }

    /// Whether only a typed array has this layout ([`Shape::VIEW`]).
    #[inline]
    #[must_use]
    pub fn view(&self) -> bool {
        self.flags & Self::VIEW != 0
    }
    /// Whether this layout's own property lies on `slot`, its one slot, or an accessor's two.
    #[must_use]
    pub fn covers(&self, slot: u32) -> bool {
        let width = if self.location.attributes.is_accessor() {
            2
        } else {
            1
        };
        (self.location.slot..self.location.slot + width).contains(&slot)
    }

    /// Whether this is the empty layout at the root of a tree.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    /// What this shape's property holds ([`Shape::rep`]).
    #[inline(always)]
    #[must_use]
    pub const fn fit(&self) -> Fit {
        Fit {
            rep: self.rep,
            field_type: self.field_type,
        }
    }

    /// Makes this shape's property hold `fit`.
    fn set_fit(&mut self, fit: Fit) {
        self.rep = fit.rep;
        self.field_type = fit.field_type;
    }
}

impl std::fmt::Debug for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shape")
            .field("count", &self.count)
            .field("proto", &self.proto)
            .field("unique", &self.unique())
            .finish_non_exhaustive()
    }
}

/// Every shape in the engine.
///
/// A shape is old from birth, so only a major collection frees one.
pub(crate) struct Shapes {
    arena: Arena<Shape>,
    /// The empty layout per prototype, capacity and kind, where a fresh object starts.
    ///
    /// The kind is `0`, [`Shape::ARRAY`] or [`Shape::VIEW`].
    roots: KeyMap<(ObjectId, rockjumper_jit::layout::Capacity, u8), ShapeId>,
    /// Every shape made since the last collection, for a minor to hold ([`Shapes::fresh`]).
    fresh: Vec<ShapeId>,
    /// The dictionaries whose tables took a key since the last collection, a key no fresh layout
    /// names, for a minor to hold their keys. Once each ([`Shape::FRESH_KEYS`]).
    fresh_tables: Vec<ShapeId>,
    /// How many dictionaries' layouts live, so the caches' writers ask a layout only while one does.
    dictionaries: u32,
    /// The last answers [`Shapes::lookup`] gave.
    recent: Box<[std::cell::Cell<Recent>]>,
    /// The names `Object.keys` answers per layout.
    enumerable: KeyMap<ShapeId, std::rc::Rc<[StringId]>>,
    /// The last of them asked for, so a loop over objects of one layout hashes nothing.
    last_enumerable: Option<(ShapeId, std::rc::Rc<[StringId]>)>,
    /// An own layout's own table, for the builder's thread ([`Shapes::own_table`]).
    own_tables: std::cell::RefCell<KeyMap<ShapeId, OwnTable>>,
    /// What a copy of an object's own properties reads ([`Shapes::plain_run`]).
    plain: KeyMap<ShapeId, Option<std::rc::Rc<[PlainProperty]>>>,
    /// The sealed or frozen layout of each layout ([`Shapes::with_integrity`]).
    integrity: KeyMap<(ShapeId, bool), ShapeId>,
    /// What deleting a key from a shared layout gave before ([`Shapes::removal`]).
    ///
    /// Weak, dropped where a layout it names dies, and bounded by [`REMOVALS_MOST`].
    removals: KeyMap<(ShapeId, PropertyKey), std::rc::Rc<Removal>>,
    /// Bounded, weak whole-copy plans. Released before a sweep can reuse layout IDs.
    pub(crate) copies: Option<Box<crate::runtime::copy::CopyPlans>>,
    /// The registry of what compiled code relied on ([`Watches`]).
    ///
    /// [`Watches`]: super::watch::Watches
    watches: Option<std::ptr::NonNull<super::watch::Watches>>,
    /// The last owners [`Shapes::slot_owner`] found, by layout and slot.
    slot_recent: Box<[std::cell::Cell<SlotRecent>]>,
    /// The last roots [`Shapes::root_made`] answered, in front of [`Shapes::roots`].
    root_recent: Box<[RootRecent; ROOT_RECENT]>,
    /// The base of each layout, the nearest where a constructor finished an instance.
    bases: Vec<std::sync::atomic::AtomicU32, super::reserve::Reserve>,
    /// How many layouts each base has been the base of ([`Shapes::bases`]).
    widths: Vec<std::sync::atomic::AtomicU32, super::reserve::Reserve>,
    /// The constructor whose `new` made a tree's objects, by its root, weak in both.
    made_by: KeyMap<ShapeId, MadeBy>,
    /// The root a made tree goes on at under another prototype, by old root, prototype, capacity
    /// and kind, as [`Shapes::roots`] are. A root serves records of the size it was made for, and a
    /// tree's records shrink when its constructor's slack settles.
    made_roots: KeyMap<(ShapeId, ObjectId, rockjumper_jit::layout::Capacity, u8), ShapeId>,
    /// The bytes dictionaries' tables grew by since the last major ([`Shapes::own_made`]).
    own_made: usize,
    /// What [`Shapes::own_made`] was when the engine last asked ([`Shapes::own_owes`]).
    own_asked: usize,
}

/// The constructor that made a tree's objects, which V8's `GetConstructorName` answers first.
#[derive(Clone, Debug)]
pub(crate) struct MadeBy {
    /// The constructor while it lives, [`ObjectId::NONE`] once it died.
    pub(crate) constructor: ObjectId,
    /// Its name when the root was made, for after it died.
    pub(crate) name: std::rc::Rc<str>,
}

/// A [`Shapes::bases`] entry for an own layout, which has no base and never will.
pub(crate) const UNIQUE_BASE: u32 = u32::MAX - 1;
const _: () = assert!(
    UNIQUE_BASE != ShapeId::NONE.raw(),
    "a layout of its own is told apart from one with no base"
);

/// A word-per-layout table made to stay put, `false` where room could not be had.
fn pin_table(
    table: &mut Vec<std::sync::atomic::AtomicU32, super::reserve::Reserve>,
    slots: usize,
) -> bool {
    use std::sync::atomic::AtomicU32;
    use std::sync::atomic::Ordering::Relaxed;
    let room = slots * size_of::<u32>();
    if table.allocator().reach() >= room {
        return true;
    }
    let mut fresh = Vec::new_in(super::reserve::Reserve::room(room));
    if fresh.try_reserve(table.len().max(1)).is_err() {
        return false;
    }
    fresh.extend(table.iter().map(|held| AtomicU32::new(held.load(Relaxed))));
    *table = fresh;
    true
}

/// The base an entry of [`Shapes::bases`] names, none for [`UNIQUE_BASE`].
#[inline]
#[must_use]
pub(crate) fn base_of(raw: u32) -> ShapeId {
    if raw == UNIQUE_BASE {
        ShapeId::NONE
    } else {
        ShapeId::from_raw(raw)
    }
}

/// One remembered [`Shapes::slot_owner`] answer, layout, slot and owner.
#[derive(Clone, Copy)]
struct SlotRecent {
    shape: u32,
    slot: u32,
    owner: ShapeId,
}

impl SlotRecent {
    const EMPTY: Self = Self {
        shape: u32::MAX,
        slot: 0,
        owner: ShapeId::NONE,
    };
}

/// One remembered [`Shapes::lookup`] answer, layout, name and where, or nowhere.
#[derive(Clone, Copy)]
struct Recent {
    shape: u32,
    /// The property's owner ([`Shapes::owner`]), or none on a layout an object has to itself.
    owner: ShapeId,
    key: u64,
    /// Where it was, or [`Recent::NOWHERE`], not an `Option`, which is wider.
    found: Location,
}

impl Recent {
    /// No layout has this id.
    const EMPTY: Self = Self {
        shape: u32::MAX,
        owner: ShapeId::NONE,
        key: 0,
        found: Self::NOWHERE,
    };
    /// Where a property the layout does not have is, a slot no object has.
    const NOWHERE: Location = Location {
        slot: u32::MAX,
        attributes: Attributes::DEFAULT,
    };

    /// Where it was, if anywhere.
    #[inline(always)]
    fn location(self) -> Option<Location> {
        (self.found.slot != u32::MAX).then_some(self.found)
    }
}

// The record's size is asserted, since every walk reads it.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<Shape>() == 72,
    "compiled code lays `Shape` out in 72 bytes"
);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(
    size_of::<Recent>() == 24,
    "compiled code lays `Recent` out in 24 bytes"
);

/// One own data property of a shared layout, as [`Shapes::plain_run`] lists it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PlainProperty {
    pub(crate) key: PropertyKey,
    /// Where its value is in an object of the layout.
    pub(crate) slot: u32,
    pub(crate) enumerable: bool,
}

/// How many answers [`Shapes::recent`] holds.
///
/// One line for each pair of layout and name, so two hot pairs that share a line are walked for
/// at every ask.
const RECENT: usize = 4096;

/// How many roots [`Shapes::root_recent`] remembers.
///
/// A parser that makes each token under its kind's entry of a table (`Object.create`) goes
/// through a few hundred prototypes in turn.
const ROOT_RECENT: usize = 256;

/// One of [`Shapes::root_recent`], empty where `shape` is none.
#[derive(Clone, Copy)]
struct RootRecent {
    proto: ObjectId,
    capacity: rockjumper_jit::layout::Capacity,
    kind: u8,
    shape: ShapeId,
}

impl RootRecent {
    const EMPTY: Self = Self {
        proto: ObjectId::NONE,
        capacity: rockjumper_jit::layout::Capacity::full(0),
        kind: 0,
        shape: ShapeId::NONE,
    };
}

impl Shapes {
    /// A new tree, with no roots yet.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            arena: Arena::with_capacity(256),
            roots: KeyMap::default(),
            fresh: Vec::new(),
            fresh_tables: Vec::new(),
            own_made: 0,
            own_asked: 0,
            dictionaries: 0,
            recent: vec![std::cell::Cell::new(Recent::EMPTY); RECENT].into_boxed_slice(),
            enumerable: KeyMap::default(),
            last_enumerable: None,
            own_tables: std::cell::RefCell::default(),
            plain: KeyMap::default(),
            integrity: KeyMap::default(),
            removals: KeyMap::default(),
            copies: None,
            watches: None,
            slot_recent: vec![std::cell::Cell::new(SlotRecent::EMPTY); RECENT].into_boxed_slice(),
            root_recent: Box::new([RootRecent::EMPTY; ROOT_RECENT]),
            bases: Vec::new_in(super::reserve::Reserve::default()),
            widths: Vec::new_in(super::reserve::Reserve::default()),
            made_by: KeyMap::default(),
            made_roots: KeyMap::default(),
        }
    }

    /// Where the layouts' slab begins, for a test that it stays put.
    #[cfg(all(test, not(miri)))]
    pub(crate) fn slab_base(&self) -> Option<usize> {
        self.arena.addresses().map(|at| at.base)
    }

    /// Reserves room for the layouts now, so the slab never moves ([`Arena::pin_now`]).
    pub(crate) fn pin_now(&mut self, bytes: usize) -> bool {
        if !self.arena.pin_now(bytes) {
            return false;
        }
        // The bases, which compiled code reads by id, and their widths, which a build off the
        // engine's thread does, pinned for every slot the slab may have.
        let slots = self.arena.reach();
        pin_table(&mut self.bases, slots) && pin_table(&mut self.widths, slots)
    }

    /// The enumerable string names of a layout in addition order ([`Shapes::enumerable`]).
    pub(crate) fn enumerable_names(
        &mut self,
        shape: ShapeId,
        watched: bool,
    ) -> Option<std::rc::Rc<[StringId]>> {
        if shape.is_none() {
            return None;
        }
        if let Some((last, names)) = &self.last_enumerable
            && *last == shape
        {
            return Some(std::rc::Rc::clone(names));
        }
        // A small watched own layout is kept too, its names fixed under its id.
        let held = self.arena.get(shape);
        let kept = !held.unique() || watched && held.count <= KEPT_UNIQUE_RUN && !held.dictionary();
        if kept && let Some(held) = self.enumerable.get(&shape) {
            let held = std::rc::Rc::clone(held);
            self.last_enumerable = Some((shape, std::rc::Rc::clone(&held)));
            return Some(held);
        }
        let mut names = Vec::new();
        for (key, location) in self.properties_of(shape) {
            match key {
                PropertyKey::Name(name) if location.attributes.is_enumerable() => names.push(name),
                PropertyKey::Index(_) => return None,
                _ => {}
            }
        }
        let names: std::rc::Rc<[StringId]> = names.into();
        if kept {
            self.enumerable.insert(shape, std::rc::Rc::clone(&names));
            self.last_enumerable = Some((shape, std::rc::Rc::clone(&names)));
        }
        Some(names)
    }

    /// A shared layout's own data properties in `[[OwnPropertyKeys]]` order.
    pub(crate) fn plain_run(
        &mut self,
        shape: ShapeId,
        watched: bool,
    ) -> Option<std::rc::Rc<[PlainProperty]>> {
        if shape.is_none() {
            return None;
        }
        let held = self.arena.get(shape);
        let kept = !held.unique() || watched && held.count <= KEPT_UNIQUE_RUN && !held.dictionary();
        if kept && let Some(held) = self.plain.get(&shape) {
            return held.clone();
        }
        let (mut names, mut symbols) = (Vec::new(), Vec::new());
        let mut plain = true;
        for (key, location) in self.properties_of(shape) {
            if !location.attributes.is_direct_data() || matches!(key, PropertyKey::Index(_)) {
                plain = false;
                break;
            }
            let property = PlainProperty {
                key,
                slot: location.slot,
                enumerable: location.attributes.is_enumerable(),
            };
            match key {
                PropertyKey::Name(_) => names.push(property),
                PropertyKey::Symbol(_) => symbols.push(property),
                PropertyKey::Index(_) | PropertyKey::Private(_) => {}
            }
        }
        let run = plain.then(|| {
            names.extend(symbols);
            std::rc::Rc::<[PlainProperty]>::from(names)
        });
        if kept {
            self.plain.insert(shape, run.clone());
        }
        run
    }

    /// A new shape noted as made since the last collection, with its parent's base.
    fn alloc(&mut self, shape: Shape) -> ShapeId {
        let base = if shape.unique() {
            UNIQUE_BASE
        } else if shape.parent.is_none() {
            ShapeId::NONE.raw()
        } else {
            self.base(shape.parent).raw()
        };
        let id = self.arena.alloc(shape);
        self.fresh.push(id);
        let at = id.raw() as usize;
        if self.bases.len() <= at {
            self.bases.resize_with(at + 1, || {
                std::sync::atomic::AtomicU32::new(ShapeId::NONE.raw())
            });
            self.widths
                .resize_with(at + 1, || std::sync::atomic::AtomicU32::new(0));
        }
        self.bases[at].store(base, std::sync::atomic::Ordering::Relaxed);
        // A reused id is a new layout, the base of none yet.
        self.widths[at].store(0, std::sync::atomic::Ordering::Relaxed);
        if let Some(width) = self.widths.get(base as usize) {
            width.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        id
    }

    /// How many layouts have been made with `base` for theirs ([`Shapes::widths`]).
    #[must_use]
    pub(crate) fn width(&self, base: ShapeId) -> u32 {
        self.widths
            .get(base.raw() as usize)
            .map_or(0, |held| held.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The base of a layout ([`Shapes::bases`]), or [`ShapeId::NONE`].
    #[inline]
    #[must_use]
    pub(crate) fn base(&self, id: ShapeId) -> ShapeId {
        self.bases
            .get(id.raw() as usize)
            .map_or(ShapeId::NONE, |held| {
                base_of(held.load(std::sync::atomic::Ordering::Relaxed))
            })
    }

    /// Makes layout `id` its own base, as a constructor finished an instance of it.
    #[inline(always)]
    pub(crate) fn construction_ended(&self, id: ShapeId) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(slot) = self.bases.get(id.raw() as usize) {
            let held = slot.load(Relaxed);
            if held != id.raw() && held != UNIQUE_BASE {
                slot.store(id.raw(), Relaxed);
            }
        }
    }

    /// Where compiled code reads a layout's base, `bases + id * 4`, thirty-two bits.
    #[must_use]
    pub(crate) fn bases_base(&self) -> *const u32 {
        self.bases.as_ptr().cast()
    }

    /// The bases' table as an off-thread build reaches it.
    pub(crate) fn bases(&self) -> (*const std::sync::atomic::AtomicU32, u32) {
        (
            self.bases.as_ptr(),
            u32::try_from(self.bases.len()).unwrap_or(u32::MAX),
        )
    }

    /// The widths' table as [`Shapes::bases`] gives the bases'.
    pub(crate) fn widths(&self) -> (*const std::sync::atomic::AtomicU32, u32) {
        (
            self.widths.as_ptr(),
            u32::try_from(self.widths.len()).unwrap_or(u32::MAX),
        )
    }

    /// The shapes made since the last collection, left to be taken ([`Shapes::take_fresh`]).
    pub(crate) fn fresh_ids(&self) -> &[ShapeId] {
        &self.fresh
    }

    /// The dictionaries whose tables took a key since the last collection, left as the fresh are.
    pub(crate) fn fresh_table_ids(&self) -> &[ShapeId] {
        &self.fresh_tables
    }

    /// Cuts off those of `made` whose prototype is not `alive`, and says how many.
    ///
    /// No object has such a layout, since an object keeps its prototype alive. The layouts stay
    /// until a sweep, so nothing may find them by the dead prototype's id, which the next object
    /// made may be given.
    pub(crate) fn forget_dead_protos(
        &mut self,
        made: &[ShapeId],
        alive: impl Fn(ObjectId) -> bool,
    ) -> u32 {
        let mut gone = 0;
        for &id in made {
            if !self.arena.holds(id) {
                continue;
            }
            let shape = self.arena.get_mut(id);
            if shape.proto.is_some() && !alive(shape.proto) {
                shape.proto = ObjectId::NONE;
                gone += 1;
            }
        }
        if gone > 0 {
            self.roots
                .retain(|&(proto, ..), _| proto.is_none() || alive(proto));
            self.root_recent.fill(RootRecent::EMPTY);
            self.made_roots
                .retain(|&(_, proto, ..), _| proto.is_none() || alive(proto));
        }
        gone
    }

    /// What the shapes made since the last collection point at, for a minor to hold.
    pub(crate) fn take_fresh(&mut self) -> Vec<(ObjectId, PropertyKey)> {
        let fresh = std::mem::take(&mut self.fresh);
        let tables = std::mem::take(&mut self.fresh_tables);
        let mut held: Vec<(ObjectId, PropertyKey)> = fresh
            .into_iter()
            .map(|id| {
                let shape = self.arena.get(id);
                (shape.proto, shape.key)
            })
            .collect();
        for id in tables {
            let shape = self.arena.get_mut(id);
            shape.flags &= !Shape::FRESH_KEYS;
            // The property last added, which a delete may have taken out of the table while the
            // layout still names it, and a major walks it there.
            held.push((ObjectId::NONE, shape.key));
            held.extend(self.own_keys(id).map(|key| (ObjectId::NONE, key)));
        }
        held
    }

    /// The shapes made since the last collection, for a cycle's marking (`engine::cycle`).
    pub(crate) fn take_fresh_ids(&mut self) -> Vec<ShapeId> {
        // A cycle's finish marks every dictionary's keys through its table.
        for id in std::mem::take(&mut self.fresh_tables) {
            self.arena.get_mut(id).flags &= !Shape::FRESH_KEYS;
        }
        std::mem::take(&mut self.fresh)
    }

    /// How many shapes there are.
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        self.arena.len()
    }

    /// The bytes one layout takes.
    pub(crate) const LAYOUT_BYTES: usize = size_of::<Shape>();

    /// The bytes dictionaries' tables grew by since the last major, which only a major frees.
    #[must_use]
    pub(crate) fn own_made(&self) -> usize {
        self.own_made
    }

    /// Starts [`Shapes::own_made`] over, at a major.
    pub(crate) fn forget_own_made(&mut self) {
        self.own_made = 0;
        self.own_asked = 0;
    }

    /// Whether dictionaries' tables grew by [`OWN_ASKED_EVERY`] more bytes since the engine last
    /// asked.
    ///
    /// A dictionary's table grows in place, its object making no new layout to count.
    #[inline]
    #[must_use]
    pub(crate) fn own_owes(&self) -> bool {
        self.own_made - self.own_asked >= OWN_ASKED_EVERY
    }

    /// Notes that the engine asked ([`Shapes::own_owes`]).
    pub(crate) fn own_answered(&mut self) {
        self.own_asked = self.own_made;
    }

    /// How many bytes the shapes occupy.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        self.arena.memory() + self.copies.as_ref().map_or(0, |plans| plans.memory())
    }

    /// Every layout there is, for the memory report.
    pub(crate) fn ids(&self) -> impl Iterator<Item = ShapeId> + '_ {
        self.arena.ids()
    }

    /// Whether a layout is still there.
    ///
    /// An id whose shape has been swept is handed to the next shape made, so anything that kept an
    /// id across a collection has to ask.
    #[must_use]
    pub(crate) fn holds(&self, id: ShapeId) -> bool {
        self.arena.try_get(id).is_some()
    }

    /// Where the layouts' slab begins and how many it has ([`Arena::slab`]).
    pub(crate) fn slab(&self) -> (*const Shape, u32) {
        self.arena.slab()
    }

    /// One shape.
    #[inline]
    #[must_use]
    pub(crate) fn get(&self, id: ShapeId) -> &Shape {
        self.arena.get(id)
    }

    /// One shape, or nothing if the id no longer points at one.
    #[inline]
    #[must_use]
    pub(crate) fn try_get(&self, id: ShapeId) -> Option<&Shape> {
        self.arena.try_get(id)
    }

    /// The empty layout for this prototype and capacity, where one has been made.
    pub(crate) fn root_of(
        &self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> Option<ShapeId> {
        self.roots.get(&(proto, capacity, 0)).copied()
    }

    /// The empty layout for this prototype and capacity, made if new.
    pub(crate) fn root_for(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ShapeId {
        self.root_made(proto, capacity, 0)
    }

    /// The empty layout of a plain array with this prototype, where one exists.
    pub(crate) fn array_root_of(&self, proto: ObjectId) -> Option<ShapeId> {
        self.roots
            .get(&(proto, crate::heap::object::capacity::ARRAY, Shape::ARRAY))
            .copied()
    }

    /// The empty layout for arrays with this prototype and capacity, made if new.
    pub(crate) fn array_root_for(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ShapeId {
        self.root_made(proto, capacity, Shape::ARRAY)
    }

    /// The empty layout for typed arrays with this prototype and capacity, made if new.
    ///
    /// Not an ordinary object's, since a typed array answers canonical numeric names itself and
    /// what a read by name found is kept by layout.
    pub(crate) fn view_root_for(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ShapeId {
        self.root_made(proto, capacity, Shape::VIEW)
    }

    /// The root a layout rebuilt from `shape` starts at with `proto`, its maker kept.
    fn root_as(&mut self, shape: ShapeId, proto: ObjectId) -> ShapeId {
        let held = self.arena.get(shape);
        let (capacity, kind) = (held.capacity, held.flags & Shape::KIND);
        if !self.made_by.is_empty() {
            let source = self.tree_root(shape);
            if let Some(made) = self.made_by.get(&source).cloned() {
                if let Some(&id) = self.made_roots.get(&(source, proto, capacity, kind)) {
                    return id;
                }
                let id = self.fresh_root(proto, capacity);
                self.arena.get_mut(id).flags |= kind;
                self.made_by.insert(id, made);
                self.made_roots.insert((source, proto, capacity, kind), id);
                return id;
            }
        }
        self.root_made(proto, capacity, kind)
    }

    /// The first layout of `shape`'s tree.
    fn tree_root(&self, shape: ShapeId) -> ShapeId {
        let mut at = shape;
        while self.arena.get(at).parent.is_some() {
            at = self.arena.get(at).parent;
        }
        at
    }

    /// Notes the constructor whose `new` makes a fresh root's objects.
    pub(crate) fn note_made_by(
        &mut self,
        root: ShapeId,
        constructor: ObjectId,
        name: std::rc::Rc<str>,
    ) {
        self.made_by.insert(root, MadeBy { constructor, name });
    }

    /// The constructor that made the objects of `shape`'s tree.
    #[must_use]
    pub(crate) fn made_by(&self, shape: ShapeId) -> Option<&MadeBy> {
        if self.made_by.is_empty() {
            return None;
        }
        self.made_by.get(&self.tree_root(shape))
    }

    /// Forgets each maker that died, its name kept.
    pub(crate) fn forget_dead_makers(&mut self, alive: impl Fn(ObjectId) -> bool) {
        for made in self.made_by.values_mut() {
            if made.constructor.is_some() && !alive(made.constructor) {
                made.constructor = ObjectId::NONE;
            }
        }
    }

    fn root_made(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
        kind: u8,
    ) -> ShapeId {
        // A handle counts granules, and objects come in sizes of several, the top bits of a product
        // spread them, where its low bits would put most prototypes in one entry.
        let at =
            (proto.raw().wrapping_mul(0x9e37_79b9) >> (32 - ROOT_RECENT.trailing_zeros())) as usize;
        let recent = self.root_recent[at];
        if recent.shape != ShapeId::NONE
            && recent.proto == proto
            && recent.capacity == capacity
            && recent.kind == kind
        {
            return recent.shape;
        }
        let id = if let Some(&id) = self.roots.get(&(proto, capacity, kind)) {
            id
        } else {
            let id = self.fresh_root(proto, capacity);
            self.arena.get_mut(id).flags |= kind;
            self.roots.insert((proto, capacity, kind), id);
            id
        };
        self.root_recent[at] = RootRecent {
            proto,
            capacity,
            kind,
            shape: id,
        };
        id
    }

    /// An empty layout no other maker shares, in no table of roots.
    pub(crate) fn fresh_root(
        &mut self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> ShapeId {
        self.alloc(Shape {
            parent: ShapeId::NONE,
            key: PropertyKey::Index(0),
            location: Location {
                slot: 0,
                attributes: Attributes::NONE,
            },
            proto,
            count: 0,
            slot_count: 0,
            capacity,
            transitions: Transitions::None,
            table: None,
            flags: Shape::STABLE,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        })
    }

    /// The slots an object of `shape` will likely come to, where leavers agreed.
    #[must_use]
    pub(crate) fn room_after(&self, shape: ShapeId, needed: usize) -> usize {
        let mut at = shape;
        for _ in 0..AHEAD {
            match self.arena.get(at).transitions {
                Transitions::None => return needed.max(self.arena.get(at).slot_count as usize),
                Transitions::One(_, next) => at = next,
                Transitions::Many(_) => return needed,
            }
        }
        needed
    }

    /// Every layout a root's transitions reach, the root first.
    #[must_use]
    pub(crate) fn tree(&self, root: ShapeId) -> Vec<ShapeId> {
        let mut tree = vec![root];
        let mut at = 0;
        while let Some(&shape) = tree.get(at) {
            tree.extend(self.arena.get(shape).transitions.targets());
            at += 1;
        }
        tree
    }

    /// Makes a layout's records hold `capacity` slots, for a shrinking tree.
    pub(crate) fn set_capacity(
        &mut self,
        shape: ShapeId,
        capacity: rockjumper_jit::layout::Capacity,
    ) {
        self.arena.get_mut(shape).capacity = capacity;
    }

    /// Where a shape puts a property, or `None` if it does not have one.
    ///
    /// The hot path in the whole engine, every property read that is not cached comes here.
    #[must_use]
    pub(crate) fn lookup(&self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        self.recent(shape, key).location()
    }

    /// The owner of a layout's property and what its field holds, in one cached answer.
    #[inline]
    #[must_use]
    pub(crate) fn field_fit(&self, shape: ShapeId, key: PropertyKey) -> Option<(ShapeId, Fit)> {
        let held = self.recent(shape, key);
        // What the field holds is the owner's to say, read where it is asked, an answer that
        // carried it would be out of date the moment the field widened.
        (held.location().is_some() && held.owner.is_some())
            .then(|| (held.owner, self.arena.get(held.owner).fit()))
    }

    /// The remembered answer for a layout and a name, walked for where there is none.
    #[inline]
    fn recent(&self, shape: ShapeId, key: PropertyKey) -> Recent {
        let word = key.word();
        let recent = self.recent_line(shape, word);
        let held = recent.get();
        if held.shape == shape.raw() && held.key == word {
            return held;
        }
        self.remember(recent, shape, key, word)
    }

    /// [`Shapes::lookup`] where a miss is not worth remembering, for a dictionary's chain.
    #[inline]
    pub(crate) fn lookup_unremembered(&self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        let word = key.word();
        let held = self.recent_line(shape, word).get();
        if held.shape == shape.raw() && held.key == word {
            return held.location();
        }
        self.walk(shape, key).0
    }

    /// The line of [`Shapes::recent`] a layout and a name's word share.
    #[inline]
    fn recent_line(&self, shape: ShapeId, word: u64) -> &std::cell::Cell<Recent> {
        let mixed = (u64::from(shape.raw()) << 32 ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        &self.recent[(mixed >> (64 - RECENT.trailing_zeros())) as usize]
    }

    /// Drops what [`Shapes::recent`] remembers of a dictionary's name, which its edit made wrong.
    fn forget_recent(&self, shape: ShapeId, key: PropertyKey) {
        let word = key.word();
        let recent = self.recent_line(shape, word);
        let held = recent.get();
        if held.shape == shape.raw() && held.key == word {
            recent.set(Recent::EMPTY);
        }
    }

    /// Where a dictionary's table keeps `key`, asked of the table alone.
    ///
    /// [`Shapes::recent`] keeps nothing of a dictionary for long, its every edit forgetting it.
    #[inline]
    pub(crate) fn dictionary_lookup(&self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        match &self.arena.get(shape).table {
            Some(Table::Own(map)) => map.get(key),
            _ => None,
        }
    }

    /// Deletes `key` from a dictionary's table in place where it may be deleted.
    ///
    /// `None` where the table has no such key, `Err` where its property is not configurable.
    pub(crate) fn dictionary_delete(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<Result<(ShapeId, Location), Location>> {
        // Unlearned, one lookup takes the property out or puts back one that stays.
        if self.arena.get(shape).flags & Shape::OBSERVED == 0 {
            let held = self.arena.get_mut(shape);
            let Some(Table::Own(map)) = held.table.as_mut() else {
                return None;
            };
            let answer =
                map.remove_unless(key, |location| !location.attributes.is_configurable())?;
            if answer.is_ok() {
                held.count -= 1;
                self.forget_recent(shape, key);
            }
            return Some(answer.map(|gone| (shape, gone)));
        }
        let Some(Table::Own(map)) = &self.arena.get(shape).table else {
            return None;
        };
        let location = map.get(key)?;
        if !location.attributes.is_configurable() {
            return Some(Err(location));
        }
        let shape = self.editable(shape);
        let held = self.arena.get_mut(shape);
        let Some(Table::Own(map)) = held.table.as_mut() else {
            unreachable!("a dictionary has a table of its own")
        };
        let gone = map.remove(key).expect("the key, just seen");
        held.count -= 1;
        self.forget_recent(shape, key);
        Some(Ok((shape, gone)))
    }

    /// Whether a layout is its object's own with a table, as a dictionary's becomes.
    #[must_use]
    pub(crate) fn owns_table(&self, shape: ShapeId) -> bool {
        let held = self.arena.get(shape);
        held.unique() && matches!(held.table, Some(Table::Own(_)))
    }

    /// The layout of one object used as a dictionary from now on, its table moved to it.
    ///
    /// A fresh id, which nothing has learned anything by, and which keeps it while the table is
    /// edited in place.
    pub(crate) fn make_dictionary(&mut self, shape: ShapeId) -> ShapeId {
        debug_assert!(
            self.owns_table(shape),
            "a dictionary's layout is made from an own table"
        );
        let table = self.arena.get_mut(shape).table.take();
        self.leave(shape);
        let source = self.arena.get(shape);
        let copy = Shape {
            parent: source.parent,
            key: source.key,
            location: source.location,
            proto: source.proto,
            count: source.count,
            slot_count: source.slot_count,
            capacity: source.capacity,
            transitions: Transitions::None,
            table,
            flags: Shape::UNIQUE | Shape::DICTIONARY | source.flags & Shape::KIND,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        };
        self.dictionaries += 1;
        let id = self.alloc(copy);
        self.carry_maker(shape, id);
        id
    }

    /// Whether any dictionary's layout lives.
    #[inline]
    pub(crate) fn any_dictionary(&self) -> bool {
        self.dictionaries != 0
    }

    /// Whether `shape` is a dictionary's, the layout read only while any lives.
    #[inline]
    pub(crate) fn is_dictionary(&self, shape: ShapeId) -> bool {
        self.any_dictionary() && self.arena.get(shape).dictionary()
    }

    /// Whether a cache may learn `shape`, a dictionary's marked learned where it may.
    ///
    /// A dead layout answers as it did, its id learned by nothing that still runs.
    pub(crate) fn observe(&mut self, shape: ShapeId) -> bool {
        if self
            .arena
            .try_get(shape)
            .is_none_or(|held| held.flags & Shape::DICTIONARY == 0)
        {
            return true;
        }
        let held = self.arena.get_mut(shape);
        if held.flags & Shape::UNLEARNED != 0 {
            return false;
        }
        held.flags |= Shape::OBSERVED;
        true
    }

    /// The layout an edit of a dictionary changes in place, a fresh one where a cache learned it.
    ///
    /// The fresh one takes the table, so the learned layout keeps what it held, and after
    /// [`DICTIONARY_MOVES`] moves no cache learns the dictionary again.
    #[inline]
    fn editable(&mut self, shape: ShapeId) -> ShapeId {
        if self.arena.get(shape).flags & Shape::OBSERVED == 0 {
            return shape;
        }
        self.move_dictionary(shape)
    }

    /// [`Shapes::editable`] for a dictionary some cache learned.
    #[inline(never)]
    fn move_dictionary(&mut self, shape: ShapeId) -> ShapeId {
        let mut table = self.arena.get_mut(shape).table.take();
        let Some(Table::Own(map)) = table.as_mut() else {
            unreachable!("a dictionary has a table of its own")
        };
        map.moves = map.moves.saturating_add(1);
        let unlearned = if map.moves >= DICTIONARY_MOVES {
            Shape::UNLEARNED
        } else {
            0
        };
        self.leave(shape);
        let source = self.arena.get(shape);
        let copy = Shape {
            parent: source.parent,
            key: source.key,
            location: source.location,
            proto: source.proto,
            count: source.count,
            slot_count: source.slot_count,
            capacity: source.capacity,
            transitions: Transitions::None,
            table,
            // The keys it took since the last collection are a minor's to hold through the new id.
            flags: Shape::UNIQUE
                | Shape::DICTIONARY
                | Shape::FRESH_KEYS
                | unlearned
                | source.flags & Shape::KIND,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        };
        self.dictionaries += 1;
        let fresh = self.alloc(copy);
        self.fresh_tables.push(fresh);
        fresh
    }

    /// How many properties an own layout's object lost, as its table counts them.
    #[inline]
    pub(crate) fn deletes_of(&self, shape: ShapeId) -> u8 {
        match &self.arena.get(shape).table {
            Some(Table::Own(map)) => map.deletes,
            _ => 0,
        }
    }

    /// Adds a property to a dictionary's table in place, the layout keeping its id.
    pub(crate) fn add_to_dictionary(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
    ) -> (ShapeId, Location) {
        let shape = self.editable(shape);
        let width = if attributes.is_accessor() { 2 } else { 1 };
        let held = self.arena.get_mut(shape);
        let Some(Table::Own(map)) = held.table.as_mut() else {
            unreachable!("a dictionary has a table of its own")
        };
        let slot = if width == 1 { map.take_slot() } else { None }.unwrap_or(held.slot_count);
        let location = Location { slot, attributes };
        map.insert(key, location);
        let grown = map.newly_held();
        self.own_made = self.own_made.saturating_add(grown);
        held.count += 1;
        held.slot_count = held.slot_count.max(slot + width);
        // The property last added, as an added layout's own names it.
        held.key = key;
        held.location = location;
        if held.flags & Shape::FRESH_KEYS == 0 {
            held.flags |= Shape::FRESH_KEYS;
            self.fresh_tables.push(shape);
        }
        self.forget_recent(shape, key);
        (shape, location)
    }

    /// The answer walked for, and remembered.
    #[cold]
    #[inline(never)]
    fn remember(
        &self,
        recent: &std::cell::Cell<Recent>,
        shape: ShapeId,
        key: PropertyKey,
        word: u64,
    ) -> Recent {
        let (location, owner) = self.walk(shape, key);
        let owner = if self.arena.get(shape).unique() {
            ShapeId::NONE
        } else {
            owner
        };
        let held = Recent {
            shape: shape.raw(),
            owner,
            key: word,
            found: location.unwrap_or(Recent::NOWHERE),
        };
        recent.set(held);
        held
    }

    /// Where a shape puts a property and who added it, walking to the first table.
    fn walk(&self, shape: ShapeId, key: PropertyKey) -> (Option<Location>, ShapeId) {
        let mut at = shape;
        loop {
            let current = self.arena.get(at);
            if let Some(table) = &current.table {
                return table.field(key, current.count);
            }
            if current.parent.is_none() {
                return (None, ShapeId::NONE);
            }
            if current.key == key {
                return (Some(current.location), at);
            }
            at = current.parent;
        }
    }

    /// The layout in this one's chain that added a property.
    #[must_use]
    pub(crate) fn owner(&self, shape: ShapeId, key: PropertyKey) -> Option<ShapeId> {
        self.try_get(shape)?;
        let held = self.recent(shape, key);
        held.location()
            .and_then(|_| held.owner.is_some().then_some(held.owner))
    }

    /// The owner of the property at `slot` ([`Shapes::owner`]), for slot-addressed writes.
    #[must_use]
    pub(crate) fn slot_owner(&self, shape: ShapeId, slot: u32) -> Option<ShapeId> {
        self.slot_fit(shape, slot).map(|(owner, _)| owner)
    }

    /// The owner at `slot` and what its field holds, remembered.
    #[inline]
    #[must_use]
    pub(crate) fn slot_fit(&self, shape: ShapeId, slot: u32) -> Option<(ShapeId, Fit)> {
        let mixed =
            (u64::from(shape.raw()) << 32 ^ u64::from(slot)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let recent = &self.slot_recent[(mixed >> (64 - RECENT.trailing_zeros())) as usize];
        let held = recent.get();
        if held.shape == shape.raw() && held.slot == slot {
            return held
                .owner
                .is_some()
                .then(|| (held.owner, self.arena.get(held.owner).fit()));
        }
        self.remember_slot(recent, shape, slot)
    }

    /// The owner of a slot walked for, and remembered.
    #[cold]
    #[inline(never)]
    fn remember_slot(
        &self,
        recent: &std::cell::Cell<SlotRecent>,
        shape: ShapeId,
        slot: u32,
    ) -> Option<(ShapeId, Fit)> {
        let owner = self.walk_slot(shape, slot).unwrap_or(ShapeId::NONE);
        recent.set(SlotRecent {
            shape: shape.raw(),
            slot,
            owner,
        });
        owner
            .is_some()
            .then(|| (owner, self.arena.get(owner).fit()))
    }

    /// The owner of a slot, walked for.
    fn walk_slot(&self, shape: ShapeId, slot: u32) -> Option<ShapeId> {
        if self.try_get(shape)?.unique() {
            return None;
        }
        let mut at = shape;
        loop {
            let current = self.arena.get(at);
            if let Some(table) = &current.table {
                // A chain's table names each slot's owner for the whole chain, one a layout further
                // down put into a gap this layout still has is not this layout's.
                return table
                    .slot_owner(slot, current.slot_count)
                    .filter(|&owner| self.arena.get(owner).count <= current.count);
            }
            if current.parent.is_none() || slot >= current.slot_count {
                return None;
            }
            // The owner is the layout whose property lies on the slot.
            if current.covers(slot) {
                return Some(at);
            }
            at = current.parent;
        }
    }

    /// What a layout's property holds, its owner's fit, anything for own layouts.
    #[must_use]
    pub(crate) fn fit_of(&self, shape: ShapeId, key: PropertyKey) -> Fit {
        self.try_get(shape)
            .and_then(|_| self.field_fit(shape, key))
            .map_or(Fit::TAGGED, |(_, fit)| fit)
    }

    /// Where a layout puts a property and what it holds, in one [`Shapes::lookup`] probe.
    #[inline]
    #[must_use]
    pub(crate) fn lookup_fit(&self, shape: ShapeId, key: PropertyKey) -> (Option<Location>, Fit) {
        let held = self.recent(shape, key);
        (
            held.location(),
            if held.owner.is_some() {
                self.arena.get(held.owner).fit()
            } else {
                Fit::TAGGED
            },
        )
    }

    /// Widens a field to hold `fit` too, at its owner.
    ///
    /// Every body that relied on the narrower field is invalidated.
    pub(crate) fn widen(&mut self, owner: ShapeId, fit: Fit) -> bool {
        let held = self.arena.get(owner).fit();
        if held.holds(fit) {
            return false;
        }
        // In place, the remembered answers naming the owner staying true.
        self.arena.get_mut(owner).set_fit(held.join(fit));
        self.integrity.clear();
        if let Some(watches) = self.watches {
            // SAFETY: the engine's registry, which outlives its shapes. Nothing else holds it now.
            unsafe { (*watches.as_ptr()).field_changed(owner.raw()) };
        }
        true
    }

    /// An object leaves a layout (`Map::NotifyLeafMapLayoutChange`), so it is stable no more.
    pub(crate) fn leave(&mut self, shape: ShapeId) {
        let Some(held) = self.arena.try_get(shape) else {
            return;
        };
        if !held.stable() {
            return;
        }
        self.arena.get_mut(shape).flags &= !Shape::STABLE;
        if let Some(watches) = self.watches {
            // SAFETY: as in `widen`.
            unsafe { (*watches.as_ptr()).layout_left(shape.raw()) };
        }
    }

    /// Attaches the registry of what compiled code relied on.
    pub(crate) fn attach(&mut self, watches: *mut super::watch::Watches) {
        self.watches = std::ptr::NonNull::new(watches);
    }

    /// Whether a shape has a property at all.
    #[must_use]
    pub(crate) fn has(&self, shape: ShapeId, key: PropertyKey) -> bool {
        self.lookup(shape, key).is_some()
    }

    /// The names added to `shape` with the default attributes, each with the layout it leads to.
    pub(crate) fn default_transitions(&self, shape: ShapeId) -> Vec<(PropertyKey, ShapeId)> {
        let bits = Attributes::DEFAULT.bits();
        self.arena
            .get(shape)
            .transitions
            .edges()
            .filter(|&((_, held), _)| held == bits)
            .map(|((key, _), target)| (key, target))
            .collect()
    }

    /// The shape `key` with `attributes` gives, reusing an existing transition.
    pub(crate) fn transition(
        &self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
    ) -> Option<ShapeId> {
        self.arena
            .get(shape)
            .transitions
            .get((key, attributes.bits()))
    }

    /// The layout `key` added to `shape` gives, holding `fit`, widened or made as needed.
    pub(crate) fn add(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
        fit: Fit,
    ) -> ShapeId {
        self.add_at(shape, key, attributes, fit, None)
    }

    /// [`Shapes::add`] with the property asked to sit at slot `wanted` where free.
    pub(crate) fn add_at(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
        fit: Fit,
        wanted: Option<u32>,
    ) -> ShapeId {
        debug_assert!(
            self.lookup(shape, key).is_none(),
            "adding a property the shape already has"
        );
        if self.is_dictionary(shape) {
            return self.add_to_dictionary(shape, key, attributes).0;
        }
        let fit = if attributes.is_direct_data() {
            fit
        } else {
            Fit::TAGGED
        };
        let edge = (key, attributes.bits());
        if let Some(existing) = self.arena.get(shape).transitions.get(edge) {
            if !self.arena.get(existing).unique() {
                self.widen(existing, fit);
            }
            return existing;
        }
        self.leave(shape);

        let parent = self.arena.get(shape);
        let width = if attributes.is_accessor() { 2 } else { 1 };
        let count = parent.count + 1;
        let proto = parent.proto;
        let capacity = parent.capacity;
        let parent_unique = parent.unique();
        let parent_slots = parent.slot_count;
        let of_kind = parent.flags & Shape::KIND;
        // An object this large shares its layout with nothing, so the table may move.
        let at_tip =
            matches!(&parent.table, Some(Table::Shared(chain)) if chain.len.get() == parent.count);
        let unique =
            parent_unique || count > CHAIN_THRESHOLD || count > DICTIONARY_THRESHOLD && !at_tip;
        // An own table goes on to the layout made from it, below the same parent, so the chain does
        // not grow with the object, and a slot a deleted property left is taken first.
        let owned = parent_unique && matches!(parent.table, Some(Table::Own(_)));
        let link = if owned { parent.parent } else { shape };
        let mut own = if owned {
            match self.arena.get_mut(shape).table.take() {
                Some(Table::Own(map)) => Some(map),
                _ => unreachable!("an own table, just seen"),
            }
        } else {
            None
        };
        let slot = match own.as_mut() {
            Some(map) if width == 1 => map.take_slot().unwrap_or(parent_slots),
            Some(_) => parent_slots,
            None => wanted
                .filter(|&wanted| !unique && self.free(shape, wanted, width))
                .unwrap_or(parent_slots),
        };
        let slot_count = parent_slots.max(slot + width);
        let location = Location { slot, attributes };

        let table = if let Some(mut map) = own {
            map.insert(key, location);
            Some(Table::Own(map))
        } else if count > TABLE_THRESHOLD {
            let index = count - 1;
            Some(if unique {
                // The properties so far in the order they were added, from the chain's table or the
                // chain itself.
                let mut map = match &self.arena.get(shape).table {
                    Some(existing) => existing.visible(index),
                    None => OwnMap::ordered(self.properties_of(shape)),
                };
                map.insert(key, location);
                Table::Own(Box::new(map))
            } else {
                // A shared layout, the chain's table, appended to where the parent is its tip, a
                // copy of what the parent sees where the chain has branched here.
                match &self.arena.get(shape).table {
                    Some(Table::Shared(chain)) if chain.len.get() == index => {
                        // Its owner is the layout being made, named once it has an id.
                        chain.map.borrow_mut().insert(key, (location, index));
                        // Never cut, a property put into a gap ends below the chain's last slot.
                        let mut owners = chain.slots.borrow_mut();
                        if owners.len() < (slot + width) as usize {
                            owners.resize((slot + width) as usize, ShapeId::NONE);
                        }
                        drop(owners);
                        chain.len.set(index + 1);
                        Table::Shared(std::rc::Rc::clone(chain))
                    }
                    held => {
                        let mut map: KeyMap<PropertyKey, (Location, u32, ShapeId)> = match held {
                            Some(Table::Shared(chain)) => {
                                let owners = chain.slots.borrow();
                                let owner = |location: Location| {
                                    owners
                                        .get(location.slot as usize)
                                        .copied()
                                        .unwrap_or(ShapeId::NONE)
                                };
                                chain
                                    .map
                                    .borrow()
                                    .iter()
                                    .filter(|&(_, &(_, at))| at < index)
                                    .map(|(&key, &(location, at))| {
                                        (key, (location, at, owner(location)))
                                    })
                                    .collect()
                            }
                            _ => self.walked_in_order(shape),
                        };
                        map.insert(key, (location, index, ShapeId::NONE));
                        Table::chain(map, index + 1)
                    }
                }
            })
        } else {
            None
        };

        let id = self.alloc(Shape {
            parent: link,
            key,
            location,
            proto,
            count,
            slot_count,
            capacity,
            transitions: Transitions::None,
            table,
            flags: Shape::STABLE | of_kind | if unique { Shape::UNIQUE } else { 0 },
            rep: if unique { Rep::Tagged } else { fit.rep },
            field_type: if unique {
                ShapeId::NONE
            } else {
                fit.field_type
            },
        });
        // An old own layout's handed-out table becomes this one's, one property more.
        if parent_unique && let Some(held) = self.own_tables.get_mut().remove(&shape) {
            self.own_tables
                .get_mut()
                .insert(id, held.with(key, Location { slot, attributes }));
        }
        // A unique shape is not shared, so caching the edge would hand it to somebody else.
        if !unique {
            self.arena.get_mut(shape).transitions.insert(edge, id);
            if let Some(Table::Shared(chain)) = &self.arena.get(id).table
                && chain.map.borrow().contains_key(&key)
            {
                chain.slots.borrow_mut()[slot as usize..(slot + width) as usize].fill(id);
            }
        }
        id
    }

    /// Whether `width` slots from `slot` hold nothing in a shared layout.
    fn free(&self, shape: ShapeId, slot: u32, width: u32) -> bool {
        let held = self.arena.get(shape);
        !held.unique()
            && (slot..slot + width)
                .all(|at| at >= held.slot_count || self.walk_slot(shape, at).is_none())
    }

    /// The shape with one property's attributes changed, rebuilt keeping its position.
    ///
    /// Answers the layout and whether every property kept its slot.
    pub(crate) fn change_attributes(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
    ) -> (ShapeId, bool) {
        // A layout shared past [`DICTIONARY_THRESHOLD`] is made the object's own first.
        let held = self.arena.get(shape);
        let shape = if !held.unique() && held.count > DICTIONARY_THRESHOLD {
            self.fresh_unique(shape)
        } else {
            shape
        };
        // An own layout's table entry changes in place, the table moving on.
        let same_width = self
            .lookup(shape, key)
            .is_some_and(|held| held.attributes.is_accessor() == attributes.is_accessor());
        if same_width && self.is_dictionary(shape) {
            let shape = self.editable(shape);
            let held = self.arena.get_mut(shape);
            if let Some(Table::Own(map)) = held.table.as_mut()
                && let Some(location) = map.get_mut(key)
            {
                location.attributes = attributes;
                if held.key == key {
                    held.location.attributes = attributes;
                }
            }
            self.forget_recent(shape, key);
            return (shape, true);
        }
        if same_width
            && self.arena.get(shape).unique()
            && matches!(self.arena.get(shape).table, Some(Table::Own(_)))
            && let Some(Table::Own(mut map)) = self.arena.get_mut(shape).table.take()
        {
            if let Some(location) = map.get_mut(key) {
                location.attributes = attributes;
                let source = self.arena.get(shape);
                let mut location = source.location;
                if source.key == key {
                    location.attributes = attributes;
                }
                let copy = Shape {
                    parent: source.parent,
                    key: source.key,
                    location,
                    proto: source.proto,
                    count: source.count,
                    slot_count: source.slot_count,
                    capacity: source.capacity,
                    transitions: Transitions::None,
                    table: Some(Table::Own(map)),
                    flags: Shape::STABLE | Shape::UNIQUE | source.flags & Shape::KIND,
                    rep: Rep::Tagged,
                    field_type: ShapeId::NONE,
                };
                return (self.alloc(copy), true);
            }
            // Not a property this shape has after all. Put the table back and rebuild.
            self.arena.get_mut(shape).table = Some(Table::Own(map));
        }
        let properties = self.properties_of(shape);
        let proto = self.arena.get(shape).proto;
        let unique = self.arena.get(shape).unique();
        let mut rebuilt = self.root_as(shape, proto);
        if unique {
            rebuilt = self.make_unique(rebuilt);
        }
        // Each field holds at least what it held, the object's values fit their old owners.
        let mut kept = true;
        for (existing_key, location) in properties {
            let attrs = if existing_key == key {
                attributes
            } else {
                location.attributes
            };
            let fit = self.fit_of(shape, existing_key);
            rebuilt = self.add_at(rebuilt, existing_key, attrs, fit, Some(location.slot));
            kept &= self.arena.get(rebuilt).location.slot == location.slot;
        }
        self.leave(shape);
        (rebuilt, kept)
    }

    /// The sealed or frozen layout of `shape` in one step.
    pub(crate) fn with_integrity(&mut self, shape: ShapeId, frozen: bool) -> Option<ShapeId> {
        // A layout whose records shrank since keeps a sealed one of the old size, so a cached
        // answer holds only while both still describe records of one size.
        if let Some(&known) = self.integrity.get(&(shape, frozen))
            && self.arena.get(known).capacity == self.arena.get(shape).capacity
        {
            return Some(known);
        }
        let held = self.arena.get(shape);
        // Past the bound a change of attributes makes the layout the object's own
        // ([`Shapes::change_attributes`]).
        if held.count > DICTIONARY_THRESHOLD {
            return None;
        }
        let properties = self.properties_of(shape);
        let proto = held.proto;
        let mut rebuilt = self.root_as(shape, proto);
        for (key, location) in properties {
            if location.attributes.contains(Attributes::LAZY_PROTOTYPE) {
                return None;
            }
            // A private name is no property, nothing seals it, and a frozen object's is written
            // still.
            let mut attributes = location.attributes;
            if !matches!(key, PropertyKey::Private(_)) {
                attributes = attributes.without(Attributes::CONFIGURABLE);
                if frozen && !attributes.is_accessor() {
                    attributes = attributes.without(Attributes::WRITABLE);
                }
            }
            let fit = self.fit_of(shape, key);
            rebuilt = self.add_at(rebuilt, key, attributes, fit, Some(location.slot));
            if self.arena.get(rebuilt).location.slot != location.slot {
                return None;
            }
        }
        if !self.is_dictionary(shape) {
            self.integrity.insert((shape, frozen), rebuilt);
        }
        Some(rebuilt)
    }

    /// The shape with one property removed in place, for an own layout with a table.
    pub(crate) fn remove_in_place(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ShapeId, Location)> {
        if self.is_dictionary(shape) {
            if !matches!(&self.arena.get(shape).table, Some(Table::Own(map)) if map.contains_key(key))
            {
                return None;
            }
            let shape = self.editable(shape);
            let held = self.arena.get_mut(shape);
            let Some(Table::Own(map)) = held.table.as_mut() else {
                unreachable!("a dictionary has a table of its own")
            };
            let gone = map.remove(key).expect("the key, just seen");
            held.count -= 1;
            self.forget_recent(shape, key);
            return Some((shape, gone));
        }
        let held = self.arena.get(shape);
        let Some(Table::Own(table)) = held.table.as_ref().filter(|_| held.unique()) else {
            return None;
        };
        if held.slot_count as usize > 2 * table.len() + 16 || !table.contains_key(key) {
            return None;
        }
        let Some(Table::Own(mut map)) = self.arena.get_mut(shape).table.take() else {
            unreachable!("a table of its own, just seen")
        };
        let gone = map.remove(key).expect("the key, just seen");
        let source = self.arena.get(shape);
        let copy = Shape {
            parent: source.parent,
            key: source.key,
            location: source.location,
            proto: source.proto,
            count: source.count - 1,
            slot_count: source.slot_count,
            capacity: source.capacity,
            transitions: Transitions::None,
            table: Some(Table::Own(map)),
            flags: Shape::STABLE | Shape::UNIQUE | source.flags & Shape::KIND,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        };
        self.leave(shape);
        Some((self.alloc(copy), gone))
    }

    /// The own layout of a shared one past [`TABLE_THRESHOLD`] with one property gone.
    ///
    /// Its table is built at once and every other property kept in its slot, the deleted one's
    /// slot left for the next property, where a rebuild would make a layout a property and move
    /// every value.
    pub(crate) fn remove_to_own(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ShapeId, Location)> {
        let held = self.arena.get(shape);
        if held.unique() || held.count <= TABLE_THRESHOLD {
            return None;
        }
        let mut map = OwnMap::ordered(self.properties_of(shape));
        let gone = map.remove(key)?;
        let source = self.arena.get(shape);
        let copy = Shape {
            parent: source.parent,
            key: source.key,
            location: source.location,
            proto: source.proto,
            count: source.count - 1,
            slot_count: source.slot_count,
            capacity: source.capacity,
            transitions: Transitions::None,
            table: Some(Table::Own(Box::new(map))),
            flags: Shape::STABLE | Shape::UNIQUE | source.flags & Shape::KIND,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        };
        self.leave(shape);
        Some((self.alloc(copy), gone))
    }

    /// The parent layout where the deleted property was the last added.
    pub(crate) fn remove_last(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ShapeId, Location)> {
        let held = self.arena.get(shape);
        if held.key != key || held.parent.is_none() || matches!(held.table, Some(Table::Own(_))) {
            return None;
        }
        let (parent, location) = (held.parent, held.location);
        self.leave(shape);
        Some((parent, location))
    }

    /// The root a shared layout's chain begins at, where it roots records of the layout's size.
    fn own_root(&self, shape: ShapeId) -> Option<ShapeId> {
        let held = self.arena.get(shape);
        let mut at = shape;
        while self.arena.get(at).parent.is_some() {
            at = self.arena.get(at).parent;
        }
        let root = self.arena.get(at);
        (root.count == 0
            && root.table.is_none()
            && !root.unique()
            && root.proto == held.proto
            && root.capacity == held.capacity
            && root.flags & Shape::KIND == held.flags & Shape::KIND)
            .then_some(at)
    }

    /// The shape with one property gone, rebuilt from the transition tree where small.
    ///
    /// A shared layout's rebuild is remembered for the next object of the layout that loses the
    /// same key ([`Shapes::removal`]).
    pub(crate) fn remove(&mut self, shape: ShapeId, key: PropertyKey) -> ShapeId {
        let properties = self.properties_of(shape);
        let proto = self.arena.get(shape).proto;
        // The layout's own root, so a rebuild in a constructor's tree stays there and settles with
        // its records (`Engine::settle_instances`). Else the prototype's root of its size, through
        // `root_as`, since a collection may have dropped the cached root.
        let base = self
            .own_root(shape)
            .unwrap_or_else(|| self.root_as(shape, proto));
        let shared =
            !self.arena.get(shape).unique() && self.arena.get(shape).count <= TABLE_THRESHOLD;
        let mut rebuilt = if shared { base } else { self.make_unique(base) };
        for &(existing_key, location) in &properties {
            if existing_key == key {
                continue;
            }
            // Each field holds at least what it held, the object's values fit their old owners.
            let fit = if shared {
                self.fit_of(shape, existing_key)
            } else {
                Fit::TAGGED
            };
            rebuilt = self.add(rebuilt, existing_key, location.attributes, fit);
        }
        if shared && !self.arena.get(rebuilt).unique() {
            self.remember_removal(shape, key, rebuilt, &properties);
        }
        self.leave(shape);
        rebuilt
    }

    /// Notes a shared layout's rebuild without `key`, where every property kept is data or an
    /// accessor whose field has an owner in both layouts.
    ///
    /// An object made observable has each data property deleted and defined again as an accessor,
    /// so every delete after its first is from a layout holding accessors.
    fn remember_removal(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        reduced: ShapeId,
        properties: &[(PropertyKey, Location)],
    ) {
        let mut kept = Vec::with_capacity(properties.len());
        for &(existing_key, location) in properties {
            if existing_key == key {
                continue;
            }
            // Data and accessors are copied slot for slot. A function's prototype not yet made is
            // left to the rebuild.
            if location.attributes.contains(Attributes::LAZY_PROTOTYPE) {
                return;
            }
            let (Some((source, _)), Some((owner, _)), Some(to)) = (
                self.field_fit(shape, existing_key),
                self.field_fit(reduced, existing_key),
                self.lookup(reduced, existing_key),
            ) else {
                return;
            };
            if to.attributes != location.attributes {
                return;
            }
            let width = if location.attributes.is_accessor() {
                2
            } else {
                1
            };
            for at in 0..width {
                kept.push(Kept {
                    from: location.slot + at,
                    to: to.slot + at,
                    source,
                    owner,
                });
            }
        }
        if self.removals.len() >= REMOVALS_MOST {
            self.removals.clear();
        }
        let removal = Removal {
            reduced,
            slots: self.arena.get(reduced).slot_count,
            kept: kept.into_boxed_slice(),
        };
        self.removals
            .insert((shape, key), std::rc::Rc::new(removal));
    }

    /// The layout [`Shapes::remove`] rebuilt the last time `key` was deleted from `shape`.
    ///
    /// Each field of the reduced layout is widened to hold what the same field holds in `shape`
    /// now, as the rebuild widens it, and the object leaves `shape` as it does.
    pub(crate) fn removal(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<std::rc::Rc<Removal>> {
        let removal = std::rc::Rc::clone(self.removals.get(&(shape, key))?);
        // A layout whose instances settled smaller since is the size of its records, the reduced
        // one still the size they had, so the delete builds it again.
        if self.arena.get(removal.reduced).capacity != self.arena.get(shape).capacity {
            self.removals.remove(&(shape, key));
            return None;
        }
        for kept in &removal.kept {
            let fit = self.arena.get(kept.source).fit();
            self.widen(kept.owner, fit);
        }
        self.leave(shape);
        Some(removal)
    }

    /// The shape with a different prototype.
    pub(crate) fn with_proto(&mut self, shape: ShapeId, proto: ObjectId) -> (ShapeId, bool) {
        if self.arena.get(shape).proto == proto {
            return (shape, true);
        }
        let properties = self.properties_of(shape);
        let unique = self.arena.get(shape).unique();
        let mut rebuilt = self.root_as(shape, proto);
        // A private lineage must not rejoin the shared transition tree.
        if unique {
            rebuilt = self.make_unique(rebuilt);
        }
        // Each property where it was, as [`Shapes::change_attributes`] rebuilds, whether all are.
        let mut kept = true;
        for (key, location) in properties {
            let fit = self.fit_of(shape, key);
            rebuilt = self.add_at(rebuilt, key, location.attributes, fit, Some(location.slot));
            kept &= self.arena.get(rebuilt).location.slot == location.slot;
        }
        self.leave(shape);
        (rebuilt, kept)
    }

    /// Every property of a layout's chain with the position it was added at, for a chain's table.
    fn walked_in_order(&self, shape: ShapeId) -> KeyMap<PropertyKey, (Location, u32, ShapeId)> {
        let mut map = KeyMap::default();
        let mut at = shape;
        while self.arena.get(at).parent.is_some() {
            let node = self.arena.get(at);
            map.entry(node.key)
                .or_insert((node.location, node.count - 1, at));
            at = node.parent;
        }
        map
    }

    /// Every property, in the order it was added.
    ///
    /// The chain runs newest-first, and insertion order is what `Object.keys` reports, so the walk
    /// is reversed before it is handed back.
    #[must_use]
    pub(crate) fn properties_of(&self, shape: ShapeId) -> Vec<(PropertyKey, Location)> {
        let held = self.arena.get(shape);
        // An own table keeps the order itself.
        if let Some(Table::Own(table)) = &held.table {
            return table.iter().collect();
        }
        let mut out = Vec::with_capacity(held.count as usize);
        let mut at = shape;
        while self.arena.get(at).parent.is_some() {
            let node = self.arena.get(at);
            out.push((node.key, node.location));
            at = node.parent;
        }
        out.reverse();
        out
    }

    /// The keys an own table holds, which no chain does, for a collection to mark.
    pub(crate) fn own_keys(&self, shape: ShapeId) -> impl Iterator<Item = PropertyKey> + '_ {
        let table = match &self.arena.get(shape).table {
            Some(Table::Own(table)) => Some(table),
            _ => None,
        };
        table
            .into_iter()
            .flat_map(|table| table.iter().map(|(key, _)| key))
    }

    /// Every property of an own layout and where it is ([`Shapes::own_tables`]).
    pub(crate) fn own_table(&self, shape: ShapeId) -> OwnTable {
        if self.is_dictionary(shape) {
            return OwnTable::whole(self.properties_of(shape));
        }
        let mut tables = self.own_tables.borrow_mut();
        tables
            .entry(shape)
            .or_insert_with(|| OwnTable::whole(self.properties_of(shape)))
            .clone()
    }

    /// Where a layout stands in the transition tree ([`Shapes::fresh_unique`]).
    pub(crate) fn lineage(&self, shape: ShapeId) -> Lineage {
        let held = self.arena.get(shape);
        Lineage {
            parent: held.parent,
            key: held.key.word(),
            attributes: held.location.attributes.bits(),
            proto: held.proto,
        }
    }

    /// A copy of a shape that nothing else shares.
    fn make_unique(&mut self, shape: ShapeId) -> ShapeId {
        if shape.is_none() {
            return shape;
        }
        let source = self.arena.get(shape);
        if source.unique() {
            return shape;
        }
        self.fresh_unique(shape)
    }

    /// A fresh private identity with the same properties, slots and prototype.
    pub(crate) fn fresh_unique(&mut self, shape: ShapeId) -> ShapeId {
        self.leave(shape);
        let source = self.arena.get(shape);
        let copy = Shape {
            parent: source.parent,
            key: source.key,
            location: source.location,
            proto: source.proto,
            count: source.count,
            slot_count: source.slot_count,
            capacity: source.capacity,
            transitions: Transitions::None,
            // A private lineage keeps a table of its own, it moves and is edited in place.
            table: source
                .table
                .as_ref()
                .map(|table| Table::Own(Box::new(table.visible(source.count)))),
            flags: Shape::STABLE | Shape::UNIQUE | source.flags & Shape::KIND,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        };
        let id = self.alloc(copy);
        self.carry_maker(shape, id);
        id
    }

    /// Gives a root's copy the root's maker.
    fn carry_maker(&mut self, from: ShapeId, to: ShapeId) {
        if self.made_by.is_empty() || self.arena.get(from).parent.is_some() {
            return;
        }
        if let Some(made) = self.made_by.get(&from).cloned() {
            self.made_by.insert(to, made);
        }
    }

    /// How many layouts there is room for, live and free, every id is below it.
    #[must_use]
    pub(crate) fn capacity(&self) -> usize {
        self.arena.capacity()
    }

    /// Marks a shape reachable, answering its parent, prototype and every property key.
    pub(crate) fn mark(&self, id: ShapeId) -> Option<(ShapeId, ObjectId, PropertyKey, ShapeId)> {
        if id.is_none() || self.arena.mark(id) {
            return None;
        }
        let shape = self.arena.get(id);
        // A field type is held strongly, the layout it names outlives it, so its id is never
        // another layout's while a store may still be checked against it.
        Some((shape.parent, shape.proto, shape.key, shape.field_type))
    }

    /// Whether a shape was reached.
    #[must_use]
    pub(crate) fn is_marked(&self, id: ShapeId) -> bool {
        self.arena.is_marked(id)
    }

    /// Frees the shapes nothing reached, and forgets the transition edges that pointed at them.
    pub(crate) fn sweep(&mut self) -> u32 {
        self.copies = None;
        self.integrity.clear();
        // Edges to dead shapes are cut before the sweep.
        if self.arena.all_marked() {
            return 0;
        }
        let alive = self.arena.mark_words();
        let lives = |id: ShapeId| {
            alive
                .get(id.raw() as usize / 64)
                .is_some_and(|word| word >> (id.raw() % 64) & 1 != 0)
        };
        let cut = |target: ShapeId| target == ShapeId::NONE || !lives(target);
        let ids: Vec<ShapeId> = self
            .arena
            .ids()
            .filter(|&id| lives(id) && self.arena.get(id).transitions.targets().any(cut))
            .collect();
        // A dead layout's id is the next layout's, nothing remembered by id may outlive it.
        for recent in &self.recent {
            recent.set(Recent::EMPTY);
        }
        for recent in &self.slot_recent {
            recent.set(SlotRecent::EMPTY);
        }
        for id in ids {
            self.arena
                .get_mut(id)
                .transitions
                .retain(|target| !cut(target));
        }
        self.roots.retain(|_, &mut id| lives(id));
        self.root_recent.fill(RootRecent::EMPTY);
        self.made_by.retain(|&id, _| lives(id));
        self.made_roots
            .retain(|&(source, ..), &mut id| lives(source) && lives(id));
        self.enumerable.retain(|&id, _| lives(id));
        if self
            .last_enumerable
            .as_ref()
            .is_some_and(|(id, _)| !lives(*id))
        {
            self.last_enumerable = None;
        }
        self.own_tables.get_mut().retain(|&id, _| lives(id));
        self.plain.retain(|&id, _| lives(id));
        self.removals.retain(|&(id, _), removal| {
            lives(id)
                && lives(removal.reduced)
                && removal
                    .kept
                    .iter()
                    .all(|kept| lives(kept.source) && lives(kept.owner))
        });
        if let Some(watches) = self.watches {
            // SAFETY: as in `widen`.
            unsafe { (*watches.as_ptr()).forget_shapes(|shape| !lives(ShapeId::from_raw(shape))) };
        }
        let mut gone = 0;
        let freed = self
            .arena
            .sweep(|_, shape| gone += u32::from(shape.dictionary()));
        self.dictionaries -= gone;
        freed
    }

    /// Clears the marks without freeing anything.
    pub(crate) fn clear_marks(&mut self) {
        self.arena.clear_marks();
    }

    /// The arena itself, for a heap verifier that keeps its marks and puts them back.
    pub(crate) fn arena_mut(&mut self) -> &mut Arena<Shape> {
        &mut self.arena
    }
}

impl Default for Shapes {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Shapes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shapes")
            .field("count", &self.arena.len())
            .finish_non_exhaustive()
    }
}

impl Shape {
    /// An empty shape, what a vacated slot holds.
    fn empty() -> Self {
        Self {
            parent: ShapeId::NONE,
            key: PropertyKey::Index(0),
            location: Location {
                slot: 0,
                attributes: Attributes::NONE,
            },
            proto: ObjectId::NONE,
            count: 0,
            slot_count: 0,
            capacity: rockjumper_jit::layout::Capacity::full(0),
            transitions: Transitions::None,
            table: None,
            flags: Shape::STABLE,
            rep: Rep::Tagged,
            field_type: ShapeId::NONE,
        }
    }
}

/// A vacated shape has no parent, prototype or properties, its two tables released.
impl crate::heap::arena::Vacant for Shape {
    fn vacate(&mut self) {
        *self = Self::empty();
    }
    const INERT: bool = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(raw: u32) -> PropertyKey {
        PropertyKey::Name(StringId::from_raw(raw))
    }

    #[test]
    fn a_dictionary_table_is_charged_each_size_it_took() {
        let mut shapes = Shapes::new();
        let mut layout = shapes.root_for(
            ObjectId::from_raw(8),
            rockjumper_jit::layout::Capacity::full(4),
        );
        let smi = Fit {
            rep: Rep::Smi,
            field_type: ShapeId::NONE,
        };
        // A shared layout past where it keeps a table, one property taken out of it for a table of
        // its own, as a delete does, and then a dictionary.
        for raw in 1..=TABLE_THRESHOLD + 2 {
            layout = shapes.add(layout, name(raw), Attributes::DEFAULT, smi);
        }
        let (own, _) = shapes
            .remove_to_own(layout, name(1))
            .expect("past the threshold");
        let mut layout = shapes.make_dictionary(own);
        let table = |shapes: &Shapes, id: ShapeId| match &shapes.arena.get(id).table {
            Some(Table::Own(map)) => map.memory(),
            _ => 0,
        };
        let (charged, held) = (shapes.own_made(), table(&shapes, layout));
        for raw in 100..=5000 {
            layout = shapes
                .add_to_dictionary(layout, name(raw), Attributes::DEFAULT)
                .0;
        }
        // Grown by doubling, each size taken anew and the last given back, which comes to about
        // twice what the table ends at.
        let (charged, held) = (shapes.own_made() - charged, table(&shapes, layout) - held);
        assert!(charged >= held * 3 / 2, "{charged} charged for {held} held");
        assert!(charged <= held * 3, "{charged} charged for {held} held");
    }

    #[test]
    fn a_removal_is_taken_again_widened_and_forgotten_once_its_reduced_layout_dies() {
        let mut shapes = Shapes::new();
        let mut layout = shapes.root_for(
            ObjectId::from_raw(8),
            rockjumper_jit::layout::Capacity::full(4),
        );
        let smi = Fit {
            rep: Rep::Smi,
            field_type: ShapeId::NONE,
        };
        for raw in 1..=4 {
            layout = shapes.add(layout, name(raw), Attributes::DEFAULT, smi);
        }
        let reduced = shapes.remove(layout, name(1));
        let taken = shapes
            .removal(layout, name(1))
            .expect("the rebuild is remembered");
        assert_eq!(taken.reduced, reduced);
        let moved: Vec<(u32, u32)> = taken.kept.iter().map(|kept| (kept.from, kept.to)).collect();
        assert_eq!(moved, [(1, 0), (2, 1), (3, 2)]);
        // A field of the layout that came to hold doubles after the rebuild, which the reduced
        // layout's field holds once the removal is taken again.
        let (source, _) = shapes.field_fit(layout, name(3)).expect("a field");
        shapes.widen(
            source,
            Fit {
                rep: Rep::Number,
                field_type: ShapeId::NONE,
            },
        );
        assert!(shapes.removal(layout, name(1)).is_some());
        assert_eq!(shapes.fit_of(reduced, name(3)).rep, Rep::Number);
        // Only the layout the key was deleted from reached, the reduced one dies, and so does
        // what named it, before its id is another layout's.
        let mut at = layout;
        while let Some((parent, ..)) = shapes.mark(at) {
            at = parent;
        }
        shapes.sweep();
        assert!(
            shapes.removal(layout, name(1)).is_none(),
            "a removal naming a dead layout"
        );
    }

    #[test]
    fn a_removal_beside_an_accessor_moves_its_getter_and_its_setter() {
        let mut shapes = Shapes::new();
        let mut layout = shapes.root_for(
            ObjectId::from_raw(8),
            rockjumper_jit::layout::Capacity::full(6),
        );
        let accessor = Attributes::ENUMERABLE
            .with(Attributes::CONFIGURABLE)
            .with(Attributes::ACCESSOR);
        layout = shapes.add(layout, name(1), Attributes::DEFAULT, Fit::TAGGED);
        layout = shapes.add(layout, name(2), accessor, Fit::TAGGED);
        layout = shapes.add(layout, name(3), Attributes::DEFAULT, Fit::TAGGED);
        let reduced = shapes.remove(layout, name(1));
        let taken = shapes
            .removal(layout, name(1))
            .expect("a rebuild beside an accessor is remembered");
        assert_eq!(taken.reduced, reduced);
        let moved: Vec<(u32, u32)> = taken.kept.iter().map(|kept| (kept.from, kept.to)).collect();
        assert_eq!(moved, [(1, 0), (2, 1), (3, 2)]);
        assert_eq!(taken.slots, 3);
    }

    #[test]
    fn a_root_asked_for_again_is_the_same_root() {
        let mut shapes = Shapes::new();
        let (four, six) = (
            rockjumper_jit::layout::Capacity::full(4),
            rockjumper_jit::layout::Capacity::full(6),
        );
        let protos: Vec<ObjectId> = (1..=40)
            .map(|k| ObjectId::from_raw(8 * k))
            .chain([ObjectId::NONE])
            .collect();
        let first: Vec<(ShapeId, ShapeId, ShapeId)> = protos
            .iter()
            .map(|&proto| {
                (
                    shapes.root_for(proto, four),
                    shapes.root_for(proto, six),
                    shapes.array_root_for(proto, four),
                )
            })
            .collect();
        for _ in 0..3 {
            for (&proto, &(at_four, at_six, array)) in protos.iter().zip(&first) {
                // Each asked right after another of the same prototype, which the entry holds.
                assert_eq!(shapes.root_for(proto, four), at_four, "{proto:?} at four");
                assert_eq!(
                    shapes.array_root_for(proto, four),
                    array,
                    "{proto:?}'s arrays"
                );
                assert_eq!(
                    shapes.root_for(proto, four),
                    at_four,
                    "{proto:?} at four after its arrays"
                );
                assert_eq!(shapes.root_for(proto, six), at_six, "{proto:?} at six");
                assert_eq!(
                    shapes.root_for(proto, four),
                    at_four,
                    "{proto:?} at four after six"
                );
                assert_eq!(
                    shapes.root_of(proto, four),
                    Some(at_four),
                    "and the map says the same"
                );
            }
        }
        let all: std::collections::BTreeSet<u32> = first
            .iter()
            .flat_map(|&(a, b, c)| [a.raw(), b.raw(), c.raw()])
            .collect();
        assert_eq!(
            all.len(),
            3 * protos.len(),
            "a root for each prototype, capacity and kind"
        );
    }

    #[test]
    fn a_grown_layouts_own_table_is_its_parents_with_the_property_added() {
        let mut shapes = Shapes::new();
        let root = shapes.root_for(
            ObjectId::from_raw(8),
            rockjumper_jit::layout::Capacity::full(4),
        );
        let mut layout = shapes.fresh_unique(root);
        let agrees = |shapes: &Shapes, layout: ShapeId, upto: u32| {
            let table = shapes.own_table(layout);
            for raw in 0..upto + 2 {
                assert_eq!(
                    table.get(name(raw)),
                    shapes.lookup(layout, name(raw)),
                    "name {raw} of {upto}"
                );
            }
        };
        for raw in 0..3 {
            layout = shapes.add(layout, name(raw), Attributes::DEFAULT, Fit::NONE);
        }
        // Asked for once, every layout grown from here takes the table on.
        agrees(&shapes, layout, 3);
        for raw in 3..3 + 3 * OwnTable::ADDED_MOST as u32 {
            let grown = shapes.add(layout, name(raw), Attributes::DEFAULT, Fit::NONE);
            assert!(
                shapes.own_tables.borrow().contains_key(&grown),
                "taken on at {raw}"
            );
            assert!(
                !shapes.own_tables.borrow().contains_key(&layout),
                "and not kept for the layout left"
            );
            layout = grown;
            if raw % 37 == 0 {
                agrees(&shapes, layout, raw + 1);
            }
        }
        let most = 3 + 3 * OwnTable::ADDED_MOST as u32;
        agrees(&shapes, layout, most);
        // Changed, not grown, a table of its own, made whole when it is asked for.
        let (changed, _) = shapes.change_attributes(
            layout,
            name(5),
            Attributes::DEFAULT.without(Attributes::WRITABLE),
        );
        assert!(!shapes.own_tables.borrow().contains_key(&changed));
        agrees(&shapes, changed, most);
        let removed = shapes.remove(changed, name(7));
        agrees(&shapes, removed, most);
        assert_eq!(shapes.own_table(removed).get(name(7)), None);
    }

    #[test]
    fn a_layout_of_arrays_is_built_again_among_arrays_and_nothing_else_is() {
        let mut shapes = Shapes::new();
        let (proto, other) = (ObjectId::from_raw(8), ObjectId::from_raw(16));
        let record = crate::heap::object::capacity::ARRAY;
        let arrays = shapes.array_root_for(proto, record);
        let others = shapes.root_for(proto, record);
        assert_ne!(
            arrays, others,
            "a promise's root with an array's prototype is not the array's"
        );
        assert_eq!(shapes.array_root_of(proto), Some(arrays));
        assert_eq!(shapes.root_of(proto, record), Some(others));
        assert_eq!(shapes.array_root_for(proto, record), arrays, "made once");
        for (root, array) in [(arrays, true), (others, false)] {
            let (key, next) = (name(1), name(2));
            let one = shapes.add(root, key, Attributes::DEFAULT, Fit::NONE);
            let two = shapes.add(one, next, Attributes::DEFAULT, Fit::NONE);
            let removed = shapes.remove(two, key);
            let (changed, _) = shapes.change_attributes(
                two,
                key,
                Attributes::DEFAULT.without(Attributes::WRITABLE),
            );
            let (moved, _) = shapes.with_proto(two, other);
            let (back, _) = shapes.with_proto(moved, proto);
            let frozen = shapes.with_integrity(two, true).expect("two plain fields");
            let own = shapes.fresh_unique(two);
            let own_removed = shapes.remove(own, next);
            for (layout, what) in [
                (one, "added"),
                (two, "added"),
                (removed, "removed"),
                (changed, "reconfigured"),
                (moved, "moved"),
                (back, "moved back"),
                (frozen, "frozen"),
                (own, "its own"),
                (own_removed, "its own, removed"),
            ] {
                assert_eq!(shapes.get(layout).array(), array, "{what}");
            }
            // The prototype changed and nothing left, the plain root of that prototype, of its
            // kind.
            let (bare, _) = shapes.with_proto(root, other);
            assert_eq!(shapes.get(bare).array(), array);
            assert_eq!(
                if array {
                    shapes.array_root_of(other)
                } else {
                    shapes.root_of(other, record)
                },
                Some(bare)
            );
        }
        assert_ne!(shapes.array_root_of(other), shapes.root_of(other, record));
    }

    #[test]
    fn a_layout_of_typed_arrays_is_built_again_among_typed_arrays_and_nothing_else_is() {
        let mut shapes = Shapes::new();
        let (proto, other) = (ObjectId::from_raw(8), ObjectId::from_raw(16));
        let record = crate::heap::object::capacity::ORDINARY;
        let views = shapes.view_root_for(proto, record);
        let others = shapes.root_for(proto, record);
        let arrays = shapes.array_root_for(proto, record);
        assert_ne!(
            views, others,
            "a typed array shares no layout with an ordinary object"
        );
        assert_ne!(views, arrays);
        assert_eq!(shapes.view_root_for(proto, record), views, "made once");
        assert_eq!(shapes.root_of(proto, record), Some(others));
        for (root, view) in [(views, true), (others, false), (arrays, false)] {
            let (key, next) = (name(1), name(2));
            let one = shapes.add(root, key, Attributes::DEFAULT, Fit::NONE);
            let two = shapes.add(one, next, Attributes::DEFAULT, Fit::NONE);
            let removed = shapes.remove(two, key);
            let (moved, _) = shapes.with_proto(two, other);
            let (back, _) = shapes.with_proto(moved, proto);
            let frozen = shapes.with_integrity(two, true).expect("two plain fields");
            let own = shapes.fresh_unique(two);
            let (bare, _) = shapes.with_proto(root, other);
            for layout in [one, two, removed, moved, back, frozen, own, bare] {
                assert_eq!(shapes.get(layout).view(), view);
            }
        }
        let (bare, _) = shapes.with_proto(views, other);
        assert_eq!(shapes.view_root_for(other, record), bare);
    }

    #[test]
    fn a_property_takes_the_slot_asked_for_and_a_gap_has_no_owner() {
        let mut shapes = Shapes::new();
        let root = shapes.root_for(ObjectId::NONE, rockjumper_jit::layout::Capacity::full(16));
        let (key, value, left, right) = (name(1), name(2), name(3), name(4));
        let mut base = shapes.add(root, key, Attributes::DEFAULT, Fit::NONE);
        base = shapes.add(base, value, Attributes::DEFAULT, Fit::NONE);

        // `left` then `right`, each where it would have gone anyway.
        let with_left = shapes.add_at(base, left, Attributes::DEFAULT, Fit::NONE, Some(2));
        let left_right = shapes.add_at(with_left, right, Attributes::DEFAULT, Fit::NONE, Some(3));
        // `right` first, in its own slot, a gap where `left` belongs, which `left` fills.
        let with_right = shapes.add_at(base, right, Attributes::DEFAULT, Fit::NONE, Some(3));
        let right_left = shapes.add_at(with_right, left, Attributes::DEFAULT, Fit::NONE, Some(2));

        for layout in [left_right, right_left] {
            assert_eq!(shapes.lookup(layout, left).map(|held| held.slot), Some(2));
            assert_eq!(shapes.lookup(layout, right).map(|held| held.slot), Some(3));
            assert_eq!(shapes.get(layout).slot_count, 4);
            assert_eq!(shapes.get(layout).count, 4);
        }
        assert_eq!(
            (
                shapes.get(with_right).slot_count,
                shapes.get(with_right).count
            ),
            (4, 3)
        );
        assert_eq!(
            shapes.slot_owner(with_right, 2),
            None,
            "the gap has no owner"
        );
        assert_eq!(shapes.slot_owner(with_right, 3), Some(with_right));
        assert_eq!(shapes.slot_owner(right_left, 2), Some(right_left));
        assert_eq!(
            shapes.slot_owner(right_left, 3),
            Some(with_right),
            "not the layout that filled the gap below it"
        );
        assert_eq!(shapes.slot_owner(left_right, 2), Some(with_left));
        // The order of the properties is the chain's, whatever the slots.
        let order = |layout| {
            shapes
                .properties_of(layout)
                .into_iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(right_left), vec![key, value, right, left]);
        assert_eq!(order(left_right), vec![key, value, left, right]);

        // A slot that is taken is not given again, and an edge walked before leads where it led.
        let taken = shapes.add_at(with_left, name(5), Attributes::DEFAULT, Fit::NONE, Some(2));
        assert_eq!(shapes.get(taken).location.slot, 3);
        assert_eq!(
            shapes.add_at(base, right, Attributes::DEFAULT, Fit::NONE, Some(9)),
            with_right
        );

        // Past the threshold the chain shares a table, a gap left there, filled further down.
        let mut long = left_right;
        for raw in 10..10 + TABLE_THRESHOLD {
            long = shapes.add(long, name(raw), Attributes::DEFAULT, Fit::NONE);
        }
        let end = shapes.get(long).slot_count;
        let gapped = shapes.add_at(
            long,
            name(40),
            Attributes::DEFAULT,
            Fit::NONE,
            Some(end + 1),
        );
        let filled = shapes.add_at(gapped, name(41), Attributes::DEFAULT, Fit::NONE, Some(end));
        assert!(shapes.get(gapped).table.is_some(), "a layout with a table");
        assert_eq!(
            shapes.lookup(filled, name(41)).map(|held| held.slot),
            Some(end)
        );
        assert_eq!(
            shapes.lookup(filled, name(40)).map(|held| held.slot),
            Some(end + 1)
        );
        assert_eq!(shapes.lookup(gapped, name(41)), None);
        assert_eq!(
            shapes.slot_owner(gapped, end),
            None,
            "the ancestor's gap, though the chain's table has an owner there"
        );
        assert_eq!(shapes.slot_owner(filled, end), Some(filled));
        assert_eq!(shapes.slot_owner(filled, end + 1), Some(gapped));
        assert_eq!(
            shapes.slot_owner(filled, 3),
            Some(left_right),
            "an earlier slot keeps its owner past the fill"
        );
        assert_eq!(shapes.owner(filled, name(40)), Some(gapped));
    }
}
