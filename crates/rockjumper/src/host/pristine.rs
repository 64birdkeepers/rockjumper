// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Wrappers a host may let die and make again.
//!
//! A wrapper nothing was done to cannot be told from a new one.
//! [`Engine::make_pristine_host_object`] makes it marked `Object::PRISTINE`, and the first
//! change a program could see, a new layout, an element, a weak use or a host field written, clears
//! the mark and queues it for the host to keep ([`Engine::take_preserved`]).
//!
//! [`Engine::make_pristine_host_object`]: crate::Engine::make_pristine_host_object
//! [`Engine::take_preserved`]: crate::Engine::take_preserved

use crate::heap::object::{Object, ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::{Attributes, ShapeId};
use crate::host::HostClass;

/// Wrappers a host may let die and make again.
impl crate::Engine {
    /// An unchanged instance of `class` with the host's word, at its pristine layout.
    ///
    /// The host may let it die until a program changes it ([`Self::take_preserved`]). An exotic
    /// class's instances are made as [`Api::make_host_object`] makes them.
    ///
    /// # Panics
    /// If `class` or `prototype` is not this engine's.
    ///
    /// [`Api::make_host_object`]: crate::Api::make_host_object
    #[track_caller]
    pub fn make_pristine_host_object(
        &mut self,
        class: HostClass,
        prototype: ObjectId,
        word: u64,
    ) -> ObjectId {
        self.door_object(prototype);
        if class.is_exotic() {
            return self.make_host_object(class, prototype, word);
        }
        let layout = self.host_layout(class, prototype, true);
        let object = self.alloc_object(layout, ObjectData::Ordinary { class, word });
        self.objects.get_mut(object).set_pristine_bits(
            Object::PRISTINE | Object::PRISTINE_LAYOUT | Object::HOST_FIELDS_FIRST,
            true,
        );
        object
    }

    /// The pristine wrappers a program changed since the host last took them, in order.
    ///
    /// The host keeps each as it keeps any wrapper it may not let die.
    pub fn take_preserved(&mut self) -> Vec<ObjectId> {
        std::mem::take(&mut self.host_classes.preserved)
    }

    /// Whether [`Self::take_preserved`] has anything to give.
    #[must_use]
    pub fn has_preserved(&self) -> bool {
        !self.host_classes.preserved.is_empty()
    }

    /// Whether `object` is a wrapper no program has changed.
    ///
    /// # Panics
    /// If `object` is not this engine's.
    #[must_use]
    #[track_caller]
    pub fn is_pristine(&self, object: ObjectId) -> bool {
        self.door_object(object);
        self.objects.get(object).pristine()
    }

    /// Keeps a pristine wrapper of the host's own accord, as a changed one is kept.
    ///
    /// Not queued, since the host calling this keeps it now.
    ///
    /// # Panics
    /// If `object` is not this engine's.
    #[track_caller]
    pub fn keep_host_object(&mut self, object: ObjectId) {
        self.door_object(object);
        self.objects
            .get_mut(object)
            .set_pristine_bits(Object::PRISTINE, false);
    }

    /// Before `object`'s layout, extensibility or elements change, queues a pristine wrapper.
    ///
    /// An object at a pristine layout moves to its class's own. One flag test for every other
    /// object.
    #[inline]
    pub(crate) fn unpristine(&mut self, object: ObjectId) {
        if self.objects.get(object).pristine_any() {
            self.unpristine_slow(object, true);
        }
    }

    /// The same where only the identity is used, as a weak key, the layout staying.
    #[inline]
    pub(crate) fn unpristine_identity(&mut self, object: ObjectId) {
        if self.objects.get(object).pristine() {
            self.unpristine_slow(object, false);
        }
    }

    #[cold]
    #[inline(never)]
    fn unpristine_slow(&mut self, object: ObjectId, layout: bool) {
        let held = self.objects.get(object);
        if held.pristine() {
            self.objects
                .get_mut(object)
                .set_pristine_bits(Object::PRISTINE, false);
            self.host_classes.preserved.push(object);
        }
        let held = self.objects.get(object);
        if !layout || !held.pristine_layout() {
            return;
        }
        let pristine = held.shape;
        let ObjectData::Ordinary { class, .. } = *held.data() else {
            unreachable!("only an ordinary instance is made at a pristine layout")
        };
        let prototype = self.shapes.get(pristine).proto;
        let own = self.host_layout(class, prototype, false);
        let target = self.objects.get_mut(object);
        target.shape = own;
        target.set_pristine_bits(Object::PRISTINE_LAYOUT, false);
        // An object left the layout, whatever compiled code relied on of its staying is undone, as
        // for any object that leaves one.
        self.shapes.leave(pristine);
    }

    /// The layout an instance of `class` is born with under `prototype`, own or pristine.
    ///
    /// Found where a first instance made it, or made as a root of its own with every field in
    /// order, shared by no other maker.
    pub(crate) fn host_layout(
        &mut self,
        class: HostClass,
        prototype: ObjectId,
        pristine: bool,
    ) -> ShapeId {
        let record = self.host_classes.get(class);
        let made = if pristine {
            &record.pristine
        } else {
            &record.layouts
        };
        if let Some(&(_, shape)) = made.iter().find(|&&(made_for, _)| made_for == prototype) {
            return shape;
        }
        let count = record.field_count();
        // Room for the fields and nothing more, so an added property goes to the spilled run.
        let capacity = u8::try_from(count).unwrap_or(u8::MAX);
        self.note_prototype(prototype);
        let mut shape = self
            .shapes
            .fresh_root(prototype, rockjumper_jit::layout::Capacity::full(capacity));
        for at in 0..count {
            let symbol = self.host_classes.get(class).field(at);
            // A field holds whatever its host puts in it, which is written at its index without a
            // fit asked (`Engine::set_host_field`).
            shape = self.add_any_field(shape, PropertyKey::Private(symbol), Attributes::WRITABLE);
        }
        if let Some(record) = self.host_classes.record_mut(class) {
            if pristine {
                record.pristine.push((prototype, shape));
            } else {
                record.layouts.push((prototype, shape));
            }
        }
        shape
    }
}
