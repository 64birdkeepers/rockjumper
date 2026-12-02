// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Properties made the first time anything asks for them.
//!
//! A window's interface constructors are installed lazily, the object flagged and its waiting names
//! in a table, so caches and compiled code see only what is made. A name is made where a lookup
//! would miss, listed in declaration order whether made or not, and no miss is cached through a
//! flagged object.

use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::ops::property::Property;
use crate::value::Value;

/// What makes a lazy property's value, called once at the first ask, with the engine.
///
/// It may allocate and call JavaScript and must not throw. An interface object is made or is
/// `undefined`.
pub type MakeValue = Rc<dyn Fn(&mut crate::Engine) -> Value>;

/// One name waiting to be made.
struct Waiting {
    /// What it will be defined with.
    attributes: Attributes,
    /// What makes its value.
    make: MakeValue,
}

/// What makes one member of a [`LazyMembers`] on an object, by its index.
///
/// The whole property, data or accessor, called once per object and member at the first ask. It may
/// allocate and must not throw.
pub type MakeMember = Rc<dyn Fn(&mut crate::Engine, ObjectId, u32) -> Property>;

/// Members many objects declare alike, as event handler attributes.
///
/// Their keys are made once for the engine with what makes each, so an object declaring them keeps
/// only a reference to the table.
pub struct LazyMembers {
    keys: Box<[PropertyKey]>,
    index: FxHashMap<PropertyKey, u32>,
    make: MakeMember,
}

impl std::fmt::Debug for LazyMembers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyMembers")
            .field("members", &self.keys.len())
            .finish_non_exhaustive()
    }
}

/// A table's members as one object declared them ([`Engine::declare_lazy_members`]).
///
/// [`Engine::declare_lazy_members`]: crate::Engine::declare_lazy_members
struct Block {
    members: Rc<LazyMembers>,
    /// A bit for each member, set while it waits.
    waiting: Box<[u64]>,
    /// The members made and deleted since, no longer the object's names, nor listed where declared.
    gone: Vec<u32>,
    /// How many of the object's names not declared lazily came before them.
    after: u32,
    /// How many have been made and are in the layout.
    made: usize,
    /// The realm that declared them, whose functions they are, whichever realm asks.
    realm: u32,
}

impl Block {
    fn waits(&self, at: u32) -> bool {
        self.waiting
            .get(at as usize / 64)
            .is_some_and(|word| word & (1 << (at % 64)) != 0)
    }

    /// The member `key` is, where it is one of these and still waits.
    fn waiting_at(&self, key: PropertyKey) -> Option<u32> {
        self.members
            .index
            .get(&key)
            .copied()
            .filter(|&at| self.waits(at))
    }
}

/// What makes a waiting name, its own maker or a table's, in the declaring realm.
enum Make {
    Value(Waiting),
    Member(Rc<LazyMembers>, u32, u32),
}

/// The names declared lazily on one object, waiting or made, in the order declared.
#[derive(Default)]
struct Declared {
    /// Each name, with how many of the object's other names came before it.
    names: Vec<(PropertyKey, u32)>,
    /// How many of them have been made and are in the layout.
    made: usize,
}

/// Every name waiting, by object and key, for lookups the layout does not answer.
///
/// Found at once, though a window has hundreds.
#[derive(Default)]
pub(crate) struct Lazies {
    by_object: FxHashMap<ObjectId, FxHashMap<PropertyKey, Waiting>>,
    /// Where each declared name is listed, by object, while the name is the object's.
    order: FxHashMap<ObjectId, Declared>,
    /// The tables of members each object declared, in the order declared.
    blocks: FxHashMap<ObjectId, Vec<Block>>,
    /// Every table made, whose keys nothing else may hold ([`Lazies::trace`]).
    tables: Vec<Rc<LazyMembers>>,
    /// Every key ever declared lazily, on any object.
    ///
    /// So a lookup of any other name, as an expando, answers at once.
    keys: FxHashSet<PropertyKey>,
}

impl std::fmt::Debug for Lazies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lazies")
            .field("objects", &self.by_object.len())
            .finish_non_exhaustive()
    }
}

impl Lazies {
    /// Whether a name waits on an object.
    pub(crate) fn waits(&self, object: ObjectId, key: PropertyKey) -> bool {
        if !self.keys.contains(&key) {
            return false;
        }
        self.by_object
            .get(&object)
            .is_some_and(|names| names.contains_key(&key))
            || self
                .blocks
                .get(&object)
                .is_some_and(|blocks| blocks.iter().any(|block| block.waiting_at(key).is_some()))
    }

    /// What a name waiting on an object was declared with, known without making it.
    ///
    /// `None` for a table's member, whose attributes only its maker knows, and a name not waiting.
    fn waiting_attributes(&self, object: ObjectId, key: PropertyKey) -> Option<Attributes> {
        if !self.keys.contains(&key) {
            return None;
        }
        Some(self.by_object.get(&object)?.get(&key)?.attributes)
    }

    /// Whether an object has any name waiting, its own or a table's member.
    fn any_waiting(&self, object: ObjectId) -> bool {
        self.by_object.contains_key(&object)
            || self.blocks.get(&object).is_some_and(|blocks| {
                blocks
                    .iter()
                    .any(|block| block.waiting.iter().any(|&word| word != 0))
            })
    }

    /// Takes a waiting name off the table, what makes it.
    fn take(&mut self, object: ObjectId, key: PropertyKey) -> Option<Make> {
        if !self.keys.contains(&key) {
            return None;
        }
        if let Some(names) = self.by_object.get_mut(&object)
            && let Some(waiting) = names.remove(&key)
        {
            if names.is_empty() {
                self.by_object.remove(&object);
            }
            return Some(Make::Value(waiting));
        }
        let block = self
            .blocks
            .get_mut(&object)?
            .iter_mut()
            .find(|block| block.waiting_at(key).is_some())?;
        let at = block.waiting_at(key)?;
        block.waiting[at as usize / 64] &= !(1 << (at % 64));
        block.made += 1;
        Some(Make::Member(Rc::clone(&block.members), at, block.realm))
    }

    /// Takes a waiting name off the table unmade, where its declared property may be deleted.
    ///
    /// Answers whether it could be, and `None` for a table's member, whose attributes only its
    /// maker knows, or a name that does not wait.
    pub(crate) fn drop_waiting(&mut self, object: ObjectId, key: PropertyKey) -> Option<bool> {
        let names = self.by_object.get_mut(&object)?;
        if !names.get(&key)?.attributes.is_configurable() {
            return Some(false);
        }
        names.remove(&key);
        if names.is_empty() {
            self.by_object.remove(&object);
        }
        if let Some(declared) = self.order.get_mut(&object)
            && let Some(at) = declared.names.iter().position(|&(name, _)| name == key)
        {
            declared.names.remove(at);
            if declared.names.is_empty() {
                self.order.remove(&object);
            }
        }
        Some(true)
    }

    /// How many lazily declared names of an object are made and in its layout.
    fn made(&self, object: ObjectId) -> usize {
        self.order.get(&object).map_or(0, |declared| declared.made)
            + self
                .blocks
                .get(&object)
                .map_or(0, |blocks| blocks.iter().map(|block| block.made).sum())
    }

    /// Marks every waiting name's key, held by nothing else.
    ///
    /// The table finds entries by the key's id, which a freed string would leave dangling.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        for &key in self.by_object.values().flat_map(FxHashMap::keys) {
            tracer.key(key);
        }
        for &key in self.tables.iter().flat_map(|table| table.keys.iter()) {
            tracer.key(key);
        }
    }

    /// Forgets every name of objects that died, since a dead object's id is reused.
    pub(crate) fn forget(&mut self, dead: &[ObjectId]) {
        for object in dead {
            // A maker's drop is the host's code, which the sweep runs.
            let makers = (self.by_object.remove(object), self.blocks.remove(object));
            crate::host::door::quietly(move || drop(makers));
            self.order.remove(object);
        }
    }

    /// An object's names in their own order, `names` the layout's.
    ///
    /// Each lazily declared name where it was declared, waiting or made.
    pub(crate) fn list(
        &self,
        object: ObjectId,
        names: impl Iterator<Item = PropertyKey>,
        into: &mut Vec<PropertyKey>,
    ) {
        let (declared, blocks) = (self.order.get(&object), self.blocks.get(&object));
        if declared.is_none() && blocks.is_none() {
            into.extend(names);
            return;
        }
        let names: Vec<PropertyKey> = names.collect();
        let mut placed: Vec<(PropertyKey, u32)> =
            declared.map_or_else(Vec::new, |declared| declared.names.clone());
        let mut lazy: FxHashSet<PropertyKey> = placed.iter().map(|&(key, _)| key).collect();
        // A table's members where it was declared, those waiting, and those made since, which are
        // in the layout, but not one made and deleted.
        if let Some(blocks) = blocks {
            let present: FxHashSet<PropertyKey> = names.iter().copied().collect();
            for block in blocks {
                for (at, &key) in (0..).zip(block.members.keys.iter()) {
                    if block.gone.contains(&at) {
                        continue;
                    }
                    lazy.insert(key);
                    if block.waits(at) || present.contains(&key) {
                        placed.push((key, block.after));
                    }
                }
            }
        }
        // Declared in order of place already, but where an earlier name was deleted in between.
        placed.sort_by_key(|&(_, after)| after);
        let mut placed = placed.into_iter().peekable();
        for (before, name) in names
            .into_iter()
            .filter(|name| !lazy.contains(name))
            .enumerate()
        {
            while let Some((key, _)) = placed.next_if(|&(_, after)| after as usize <= before) {
                into.push(key);
            }
            into.push(name);
        }
        into.extend(placed.map(|(key, _)| key));
    }
}

impl crate::Engine {
    /// The unchecked half of [`Api::define_lazy`](crate::Api::define_lazy).
    ///
    /// For the engine's own callers.
    pub(crate) fn define_lazy(
        &mut self,
        object: ObjectId,
        name: &str,
        attributes: Attributes,
        make: MakeValue,
    ) -> bool {
        if !matches!(
            *self.objects.get(object).data(),
            ObjectData::Ordinary { .. }
        ) {
            return false;
        }
        let key = self.key(name);
        let shape = self.objects.get(object).shape;
        if self.shapes.lookup(shape, key).is_some() || self.lazies.waits(object, key) {
            return false;
        }
        let held = self.objects.get_mut(object);
        if !held.lazy() {
            held.set_lazy();
            // An owner, so that the sweep says when it dies and its names can go.
            self.objects.own(object);
        }
        // Listed after the names the object has now that were not declared lazily.
        if let PropertyKey::Name(_) = key {
            let after = self.lazy_after(object, shape);
            self.lazies
                .order
                .entry(object)
                .or_default()
                .names
                .push((key, after));
        }
        self.lazies
            .by_object
            .entry(object)
            .or_default()
            .insert(key, Waiting { attributes, make });
        self.lazies.keys.insert(key);
        // A cache may have learned the name is absent before the host declared it, so everything
        // learned through the prototypes' generation is learned again.
        self.reshaped_prototype(object);
        true
    }

    /// How many of `object`'s names in layout `shape` were not declared lazily.
    ///
    /// Where a name declared now is listed.
    fn lazy_after(&self, object: ObjectId, shape: crate::heap::shape::ShapeId) -> u32 {
        let names = self
            .shapes
            .properties_of(shape)
            .iter()
            .filter(|(key, _)| matches!(key, PropertyKey::Name(_)))
            .count();
        u32::try_from(names.saturating_sub(self.lazies.made(object))).unwrap_or(u32::MAX)
    }

    /// The unchecked half of [`Api::lazy_members`](crate::Api::lazy_members).
    ///
    /// For the engine's own callers.
    pub(crate) fn lazy_members(&mut self, names: &[&str], make: MakeMember) -> Rc<LazyMembers> {
        let keys: Box<[PropertyKey]> = names.iter().map(|name| self.key(name)).collect();
        let index = (0..).zip(keys.iter()).map(|(at, &key)| (key, at)).collect();
        self.lazies.keys.extend(keys.iter().copied());
        let members = Rc::new(LazyMembers { keys, index, make });
        self.lazies.tables.push(Rc::clone(&members));
        members
    }

    /// The unchecked half of [`Api::declare_lazy_members`](crate::Api::declare_lazy_members).
    ///
    /// For the engine's own callers.
    pub(crate) fn declare_lazy_members(
        &mut self,
        object: ObjectId,
        members: &Rc<LazyMembers>,
    ) -> bool {
        if !matches!(
            *self.objects.get(object).data(),
            ObjectData::Ordinary { .. }
        ) {
            return false;
        }
        let shape = self.objects.get(object).shape;
        let mut waiting = vec![0u64; members.keys.len().div_ceil(64)].into_boxed_slice();
        let mut gone = Vec::new();
        for (at, &key) in (0..).zip(members.keys.iter()) {
            // A name the object has, or one waiting already, is not declared again.
            if self.shapes.lookup(shape, key).is_none() && !self.lazies.waits(object, key) {
                waiting[at as usize / 64] |= 1 << (at % 64);
            } else {
                gone.push(at);
            }
        }
        let held = self.objects.get_mut(object);
        if !held.lazy() {
            held.set_lazy();
            self.objects.own(object);
        }
        let after = self.lazy_after(object, shape);
        let block = Block {
            members: Rc::clone(members),
            waiting,
            gone,
            after,
            made: 0,
            realm: self.realm_index,
        };
        self.lazies.blocks.entry(object).or_default().push(block);
        // As for a name declared alone, what a cache learned of these names' absence is learned
        // again.
        self.reshaped_prototype(object);
        true
    }

    /// Whether `key` waits to be made on `object`, one flag test for objects without any.
    #[inline]
    pub(crate) fn lazy_name(&self, object: ObjectId, key: PropertyKey) -> bool {
        self.objects.get(object).lazy() && self.lazies.waits(object, key)
    }

    /// Whether an object has names waiting.
    #[inline]
    pub(crate) fn has_lazy(&self, object: ObjectId) -> bool {
        self.objects.get(object).lazy()
    }

    /// Whether a name waiting on `object` is enumerable, answered without making it.
    ///
    /// An enumeration asks this first, so walking a global's names makes none of the values it
    /// passes over. `None` where the name does not wait or only its maker knows.
    #[inline]
    pub(crate) fn waiting_enumerable(&self, object: ObjectId, key: PropertyKey) -> Option<bool> {
        if !self.objects.get(object).lazy() {
            return None;
        }
        self.lazies
            .waiting_attributes(object, key)
            .map(Attributes::is_enumerable)
    }

    /// Whether an object's layout leaves out names of its own, those still waiting to be made.
    #[inline]
    pub(crate) fn names_wait(&self, object: ObjectId) -> bool {
        self.objects.get(object).lazy() && self.lazies.any_waiting(object)
    }

    /// Makes a waiting name now, defined as its declared data property.
    ///
    /// Answers whether it did.
    pub(crate) fn make_lazy(&mut self, object: ObjectId, key: PropertyKey) -> bool {
        if !self.objects.get(object).lazy() {
            return false;
        }
        let Some(make) = self.lazies.take(object, key) else {
            return false;
        };
        // The maker may collect. The object is held only by whoever asked.
        let held = self.root_object(object);
        let member = matches!(make, Make::Member(..));
        let property = match make {
            Make::Value(waiting) => {
                let value = self.making_for(object, |engine| {
                    engine.in_host(|engine| (waiting.make)(engine))
                });
                if let Some(declared) = self.lazies.order.get_mut(&object) {
                    declared.made += 1;
                }
                Property::data(value, waiting.attributes)
            }
            // In the realm that declared it, whichever is running, a member of a frame's prototype
            // that its parent's script asks for first is the frame's function.
            Make::Member(members, at, realm) if self.realm_is_alive(realm as usize) => self
                .in_realm(realm as usize, |engine| {
                    engine.making_for(object, |engine| {
                        engine.in_host(|engine| (members.make)(engine, object, at))
                    })
                }),
            Make::Member(members, at, _) => self.making_for(object, |engine| {
                engine.in_host(|engine| (members.make)(engine, object, at))
            }),
        };
        // An accessor's absent half is the empty value, which is no value of a program's.
        for value in [property.value, property.setter]
            .into_iter()
            .filter(|value| !value.is_empty())
        {
            self.door_answer(value, "a lazy property's value");
        }
        let guard = self.root_all(&[property.value, property.setter]);
        if member
            && self
                .shapes
                .lookup(self.objects.get(object).shape, key)
                .is_none()
        {
            // No reshape of a prototype, since nothing learned the member's name through the object
            // while it waited, and every other name keeps its place.
            self.unpristine(object);
            self.add_named(object, key, property);
        } else {
            self.define_named(object, key, property);
        }
        self.unroot(guard);
        self.unroot(held);
        true
    }

    /// A name of an object with lazily declared names is about to be deleted.
    ///
    /// A declared one leaves the order, and another moves the declared names after it up one place.
    pub(crate) fn lazy_owner_deletes(&mut self, object: ObjectId, key: PropertyKey) {
        // A table's member made, no longer the object's, nor listed where declared.
        if let Some(block) = self.lazies.blocks.get_mut(&object).and_then(|blocks| {
            blocks.iter_mut().find(|block| {
                block
                    .members
                    .index
                    .get(&key)
                    .is_some_and(|at| !block.gone.contains(at))
            })
        }) && let Some(&at) = block.members.index.get(&key)
        {
            block.gone.push(at);
            block.made = block.made.saturating_sub(1);
            return;
        }
        if let Some(declared) = self.lazies.order.get_mut(&object)
            && let Some(at) = declared.names.iter().position(|&(name, _)| name == key)
        {
            declared.names.remove(at);
            declared.made = declared.made.saturating_sub(1);
            if declared.names.is_empty() {
                self.lazies.order.remove(&object);
            }
            return;
        }
        let mut lazy: FxHashSet<PropertyKey> = self
            .lazies
            .order
            .get(&object)
            .into_iter()
            .flat_map(|declared| declared.names.iter().map(|&(name, _)| name))
            .collect();
        for block in self.lazies.blocks.get(&object).into_iter().flatten() {
            lazy.extend(
                (0..)
                    .zip(block.members.keys.iter())
                    .filter(|(at, _)| !block.gone.contains(at))
                    .map(|(_, &key)| key),
            );
        }
        let shape = self.objects.get(object).shape;
        let Some(at) = self
            .shapes
            .properties_of(shape)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| matches!(name, PropertyKey::Name(_)) && !lazy.contains(name))
            .position(|name| name == key)
        else {
            return;
        };
        let at = u32::try_from(at).unwrap_or(u32::MAX);
        let afters = self
            .lazies
            .order
            .get_mut(&object)
            .into_iter()
            .flat_map(|declared| declared.names.iter_mut().map(|(_, after)| after));
        let blocks = self
            .lazies
            .blocks
            .get_mut(&object)
            .into_iter()
            .flat_map(|blocks| blocks.iter_mut().map(|block| &mut block.after));
        for after in afters.chain(blocks) {
            if *after > at {
                *after -= 1;
            }
        }
    }
}
