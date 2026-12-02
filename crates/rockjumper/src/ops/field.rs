// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Writing a data property's value into its slot, and giving an object one more field.
//!
//! A field owner records what its field holds ([`Fit`]), and compiled code reading it that way is
//! invalid once it widens. So every write fits the field or widens it first. Interpreter stores
//! store only what fits, and compiled stores leave for the interpreter to widen.

use crate::bytecode::Cache;
use crate::engine::Engine;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::{Attributes, Fit, Rep, ShapeId};
use crate::value::Value;

impl Engine {
    /// What a value is to a field storing it, its representation and maybe layout.
    ///
    /// A shared, stable, named object's layout. An unnamed layout types nothing, but a layout of
    /// arrays (`Shape::array`) types a field of arrays.
    #[must_use]
    pub(crate) fn fit_of_value(&self, value: Value) -> Fit {
        let rep = Rep::of(value);
        if rep == Rep::Object {
            // An object value is a live cell, its record is read, never asked about.
            let shape = self
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape;
            let layout = self.shapes.get(shape);
            if !layout.unique() && (layout.array() || layout.stable() && layout.count > 0) {
                return Fit {
                    rep,
                    field_type: shape,
                };
            }
        }
        Fit::rep(rep)
    }

    /// Whether `value` fits what a field holds, its representation and any named layout.
    #[inline]
    #[must_use]
    pub(crate) fn fits(&self, fit: Fit, value: Value) -> bool {
        // The empty value is a field not written yet, which every field may hold.
        value.is_empty()
            || fit.rep.fits(value)
                && (fit.field_type.is_none()
                    || !value.is_object()
                    || self
                        .objects
                        .get(ObjectId::from_raw(value.as_handle()))
                        .shape
                        == fit.field_type)
    }

    /// Makes a field hold `value`, widened at its owner where it does not fit.
    ///
    /// Every body relying on what it held is invalidated ([`Shapes::widen`]).
    ///
    /// [`Shapes::widen`]: crate::heap::shape::Shapes::widen
    #[inline(always)]
    pub(crate) fn fit_field(&mut self, owner: ShapeId, value: Value) {
        if owner.is_none() {
            return;
        }
        let fit = self.shapes.get(owner).fit();
        if !self.fits(fit, value) {
            self.widen_for(owner, value);
        }
    }

    /// A field widened at its owner to hold `value`, rare.
    ///
    /// Out of line so the writes that fit stay small.
    #[cold]
    #[inline(never)]
    fn widen_for(&mut self, owner: ShapeId, value: Value) {
        let value_fit = self.fit_of_value(value);
        self.shapes.widen(owner, value_fit);
    }

    /// A data property's value written into an object's slot, where its layout names it.
    ///
    /// The engine's one way, widening the field first where needed and writing through
    /// [`Object::set_slot`], which fires the slot's watches.
    ///
    /// [`Object::set_slot`]: crate::heap::object::Object::set_slot
    pub(crate) fn write_field(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        slot: u32,
        value: Value,
    ) {
        let shape = self.objects.get(object).shape;
        // What the field holds comes with the lookup's own answer, the owner's record is read only
        // where the field widens.
        if let Some((owner, fit)) = self.shapes.field_fit(shape, key)
            && !self.fits(fit, value)
        {
            self.widen_for(owner, value);
        }
        self.objects.get_mut(object).set_slot(slot, value);
    }

    /// The same by slot, for an object literal's values.
    ///
    /// Written into the layout its first run made ([`Shapes::slot_owner`]).
    ///
    /// [`Shapes::slot_owner`]: crate::heap::shape::Shapes::slot_owner
    pub(crate) fn write_field_at(&mut self, object: ObjectId, slot: u32, value: Value) {
        let shape = self.objects.get(object).shape;
        if let Some((owner, fit)) = self.shapes.slot_fit(shape, slot)
            && !self.fits(fit, value)
        {
            self.widen_for(owner, value);
        }
        self.objects.get_mut(object).set_slot(slot, value);
    }

    /// An object literal's value, written into its layout's slot on a fresh object.
    ///
    /// No watch can be on it and nothing read the slot. Inline where the value fits.
    #[inline(always)]
    pub(crate) fn init_field(&mut self, object: ObjectId, slot: u32, value: Value) {
        let shape = self.objects.get(object).shape;
        if let Some((_, fit)) = self.shapes.slot_fit(shape, slot)
            && !self.fits(fit, value)
        {
            return self.init_widening(object, slot, value);
        }
        self.objects.get_mut(object).slots_mut()[slot as usize] = value;
    }

    /// The same where the value does not fit, the field widened first.
    #[cold]
    #[inline(never)]
    fn init_widening(&mut self, object: ObjectId, slot: u32, value: Value) {
        self.write_field_at(object, slot, value);
    }

    /// An object literal's value its line did not say the field takes.
    ///
    /// The interpreter's `InitProp` without a [`Cache::literal_mask`] bit, written as
    /// [`Engine::init_field`] writes it, widening the field.
    pub(crate) fn init_literal_field(
        &mut self,
        code: &crate::bytecode::Code,
        site: u32,
        object: ObjectId,
        slot: u16,
        value: Value,
    ) {
        let slot = u32::from(slot);
        self.init_field(object, slot, value);
        if slot >= Cache::LITERAL_FIELDS {
            return;
        }
        let entry = code.caches.line(site as usize);
        let shape = self.objects.get(object).shape;
        if entry.learned != crate::bytecode::Learned::ObjectLiteral || entry.next != shape {
            return;
        }
        // No owner is a layout that keeps no field's fit, whose fields hold anything.
        let fit = self
            .shapes
            .slot_fit(shape, slot)
            .map_or(Fit::TAGGED, |(_, fit)| fit);
        code.caches
            .set(site as usize, entry.with_literal_mask(slot, fit.classes()));
    }

    /// Whether a line may write `value` straight to its slot ([`Cache::stores`]).
    #[inline]
    #[must_use]
    pub(crate) fn line_stores(&self, entry: Cache, value: Value) -> bool {
        entry.stores(value, |value| {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        })
    }

    /// A write its line could not make straight, through the engine.
    ///
    /// Which widens the field and teaches the line what it now holds.
    pub(crate) fn store_past_line(
        &mut self,
        code: &crate::bytecode::Code,
        index: u32,
        object: ObjectId,
        value: Value,
    ) {
        debug_assert!(
            code.caches.is_made(),
            "only a line that answered stores past itself"
        );
        let entry = code.caches.line(index as usize);
        self.write_field_at(object, entry.slot, value);
        let shape = self.objects.get(object).shape;
        if entry.shape == shape
            && let Some(owner) = self.shapes.slot_owner(shape, entry.slot)
        {
            code.caches.set(
                index as usize,
                entry.storing(true, self.shapes.get(owner).fit()),
            );
        }
    }

    /// An object takes an addition its site or the table remembers, to `next`.
    ///
    /// `next` owns the added field, widened to hold `value` first.
    #[inline(always)]
    pub(crate) fn take_addition(
        &mut self,
        object: ObjectId,
        next: ShapeId,
        slot: u32,
        value: Value,
    ) {
        self.fit_field(next, value);
        let target = self.objects.get_mut(object);
        target.shape = next;
        target.set_slot(slot, value);
    }

    /// The layout `key` added to `shape` gives, holding `value`.
    ///
    /// The transition every object of the layout takes, its field widened where walked again.
    pub(crate) fn add_field(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
        value: Value,
    ) -> ShapeId {
        self.add_field_at(shape, key, attributes, value, None)
    }

    /// [`Engine::add_field`] with a slot asked for.
    ///
    /// A new edge takes it where free ([`Shapes::add_at`]).
    ///
    /// [`Shapes::add_at`]: crate::heap::shape::Shapes::add_at
    pub(crate) fn add_field_at(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
        value: Value,
        wanted: Option<u32>,
    ) -> ShapeId {
        // An edge walked before only asks whether the value fits, the value's field type worked out
        // where it does not or the edge is new.
        if let Some(existing) = self.shapes.transition(shape, key, attributes) {
            let held = self.shapes.get(existing);
            if held.unique() || !attributes.is_direct_data() || self.fits(held.fit(), value) {
                return existing;
            }
        }
        // A layout an object has to itself keeps no field's fit, nor does an accessor, so the value
        // is not asked.
        let fit = if !attributes.is_direct_data() || self.shapes.get(shape).unique() {
            Fit::TAGGED
        } else {
            self.fit_of_value(value)
        };
        // An own layout is made for this object alone and freed only by a major, as is a learned
        // dictionary's moved on. A shared layout is made once and kept.
        let dictionary = self.shapes.is_dictionary(shape);
        if self.shapes.get(shape).unique() && !dictionary {
            self.note_layout();
        }
        let next = self.shapes.add_at(shape, key, attributes, fit, wanted);
        if dictionary && next != shape {
            self.note_layout();
        }
        self.note_own_tables();
        next
    }

    /// The layout `key` added to `shape` gives, for a property the engine writes anything into.
    ///
    /// As a function's `name` or an iterator result's `value`, a field holding anything.
    pub(crate) fn add_any_field(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: Attributes,
    ) -> ShapeId {
        self.shapes.add(shape, key, attributes, Fit::TAGGED)
    }
}
