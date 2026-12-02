// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's limits, and what it says about a value's own representation.

use crate::heap::object::{ObjectData, ObjectId, PropertyKey, kind};
use crate::value::Value;

/// The longest string the engine makes, in UTF-16 units, one past it is a `RangeError`.
pub const MOST_STRING_UNITS: u32 = crate::heap::string::MAX_LENGTH;

/// The most bytes one `ArrayBuffer` or `SharedArrayBuffer` may hold.
pub const MOST_BUFFER_BYTES: u64 = crate::builtins::typed::MOST_BUFFER_BYTES;

/// The most bits a `BigInt` may have, one past it is a `RangeError`.
pub const MOST_BIGINT_BITS: u64 = crate::heap::bigint::MAX_BITS as u64;

/// Function kinds, `arguments` objects, weak collections and async iterators.
impl crate::Engine {
    /// An object's own keys that are no array index, in `[[OwnPropertyKeys]]` order.
    ///
    /// As node's `getOwnNonIndexProperties` lists them, only enumerable ones where asked and
    /// symbols where wanted. An ordinary object's come from its layout with their attributes, its
    /// indices never made, a proxy's and an exotic object's from their own keys.
    pub(crate) fn own_non_index_keys(
        &mut self,
        object: ObjectId,
        enumerable_only: bool,
        symbols: bool,
    ) -> crate::JsResult<Vec<PropertyKey>> {
        if let Some(keys) = self.layout_non_index_keys(object, enumerable_only, symbols) {
            return Ok(keys);
        }
        let mut keys = self.own_keys(object)?;
        keys.retain(|key| match key {
            PropertyKey::Name(_) => true,
            PropertyKey::Symbol(_) => symbols,
            PropertyKey::Index(_) | PropertyKey::Private(_) => false,
        });
        if !enumerable_only {
            return Ok(keys);
        }
        // A proxy's trap may collect, and its keys are held by nothing else.
        let floor = self.roots.len();
        self.root_keys(&keys);
        let mut kept = Vec::with_capacity(keys.len());
        for key in keys {
            match self.get_own_property(object, key) {
                Ok(Some(property)) if property.attributes.is_enumerable() => kept.push(key),
                Ok(_) => {}
                Err(error) => {
                    self.roots.truncate(floor);
                    return Err(error);
                }
            }
        }
        self.roots.truncate(floor);
        Ok(kept)
    }

    /// [`Self::own_non_index_keys`] of an object whose keys its layout holds, `None` for another.
    fn layout_non_index_keys(
        &self,
        object: ObjectId,
        enumerable_only: bool,
        symbols: bool,
    ) -> Option<Vec<PropertyKey>> {
        if self.proxy_of(object).is_some()
            || self.sandbox_of(object).is_some()
            || self.is_namespace(object)
            || self.host_exotic(object).is_some()
            || self.has_lazy(object)
        {
            return None;
        }
        let held = self.objects.get(object);
        // `length` comes first among an array's or string wrapper's keys, never enumerable.
        let exotic_length = match *held.data() {
            ObjectData::Array { .. } => true,
            ObjectData::Primitive(value) => value.is_string(),
            _ => false,
        };
        let properties = self.shapes.properties_of(held.shape);
        let marker = self.non_writable_length_key();
        let mut keys = Vec::with_capacity(properties.len() + 1);
        if exotic_length && !enumerable_only {
            keys.push(self.length_key());
        }
        let listed = |enumerable: bool| !enumerable_only || enumerable;
        keys.extend(properties.iter().filter_map(|&(key, location)| {
            (matches!(key, PropertyKey::Name(_))
                && key != marker
                && listed(location.attributes.is_enumerable()))
            .then_some(key)
        }));
        // A sloppy function's legacy `caller` and `arguments` are own accessors no layout holds.
        if !enumerable_only {
            for key in [self.realm.keys.caller, self.realm.keys.arguments] {
                if self.legacy_accessor(object, key).is_some() {
                    keys.push(key);
                }
            }
        }
        if symbols {
            keys.extend(properties.iter().filter_map(|&(key, location)| {
                (matches!(key, PropertyKey::Symbol(_))
                    && !self.hidden_symbol(key)
                    && listed(location.attributes.is_enumerable()))
                .then_some(key)
            }));
        }
        Some(keys)
    }

    /// `%NormalizeElements`, moving an object's elements to the sparse map.
    ///
    /// A later write may make a run again.
    #[doc(hidden)]
    pub fn normalize_elements(&mut self, value: Value) {
        if !value.is_object() {
            return;
        }
        let id = ObjectId::from_raw(value.as_handle());
        if self.objects.try_get(id).is_some_and(|object| {
            matches!(
                *object.data(),
                ObjectData::Ordinary { .. } | ObjectData::Array { .. }
            )
        }) {
            self.objects.get_mut(id).make_elements_sparse();
        }
    }

    /// The kind of an object's elements, by its conventional name, as `PACKED_SMI_ELEMENTS`.
    ///
    /// `None` for a value that is no object. Without elements yet, the narrowest, as an empty
    /// literal's.
    #[must_use]
    #[doc(hidden)]
    pub fn elements_kind_name(&mut self, value: Value) -> Option<&'static str> {
        if !value.is_object() {
            return None;
        }
        let id = ObjectId::from_raw(value.as_handle());
        self.objects.try_get(id)?;
        if let Some(view) = self.typed_array_of(id) {
            use crate::heap::table::ElementKind as Kind;
            return Some(match view.kind {
                Kind::Int8 => "INT8_ELEMENTS",
                Kind::Uint8 => "UINT8_ELEMENTS",
                Kind::Uint8Clamped => "UINT8_CLAMPED_ELEMENTS",
                Kind::Int16 => "INT16_ELEMENTS",
                Kind::Uint16 => "UINT16_ELEMENTS",
                Kind::Int32 => "INT32_ELEMENTS",
                Kind::Uint32 => "UINT32_ELEMENTS",
                Kind::Float16 => "FLOAT16_ELEMENTS",
                Kind::Float32 => "FLOAT32_ELEMENTS",
                Kind::Float64 => "FLOAT64_ELEMENTS",
                Kind::BigInt64 => "BIGINT64_ELEMENTS",
                Kind::BigUint64 => "BIGUINT64_ELEMENTS",
                Kind::Raw => "TYPED_ARRAY_ELEMENTS",
            });
        }
        // A sloppy `arguments` stays one after a property is defined on it that moves its elements
        // to a dictionary, as it stays a mapped one here.
        if matches!(*self.objects.get(id).data(), ObjectData::Arguments { map } if map != u32::MAX)
        {
            return Some("SLOPPY_ARGUMENTS_ELEMENTS");
        }
        // A length past the presized store over unfilled elements is dictionary elements, here a
        // length with little storage.
        if let ObjectData::Array { length } = *self.objects.get(id).data()
            && length > crate::heap::object::MAX_PRESIZE
            && self.objects.get(id).dense_len() <= crate::heap::object::MAX_PRESIZE as usize
        {
            return Some("DICTIONARY_ELEMENTS");
        }
        // Every other object that is not an array has holey object elements, even where there are
        // none, and an `arguments` object packed ones.
        let held = self.objects.get(id);
        if !matches!(*held.data(), ObjectData::Array { .. })
            && held.elements_kind() != kind::DICTIONARY
        {
            return Some(if matches!(*held.data(), ObjectData::Arguments { .. }) {
                "PACKED_ELEMENTS"
            } else {
                "HOLEY_ELEMENTS"
            });
        }
        Some(match self.objects.get(id).elements_kind() {
            kind::NONE | kind::PACKED_SMI => "PACKED_SMI_ELEMENTS",
            kind::HOLEY_SMI => "HOLEY_SMI_ELEMENTS",
            // Numbers held either way are the double kinds.
            kind::PACKED_NUMBER | kind::PACKED_DOUBLE => "PACKED_DOUBLE_ELEMENTS",
            kind::HOLEY_NUMBER | kind::HOLEY_DOUBLE => "HOLEY_DOUBLE_ELEMENTS",
            kind::PACKED => "PACKED_ELEMENTS",
            kind::DICTIONARY => "DICTIONARY_ELEMENTS",
            kind::MAPPED => "SLOPPY_ARGUMENTS_ELEMENTS",
            _ => "HOLEY_ELEMENTS",
        })
    }

    /// Whether an object's names are in a layout other objects may share.
    ///
    /// `false` for no object, for names outside its layout, and for a layout of its own.
    #[must_use]
    #[doc(hidden)]
    pub fn has_shared_layout(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let Some(object) = self.objects.try_get(ObjectId::from_raw(value.as_handle())) else {
            return false;
        };
        object.data().names_in_layout() && !self.shapes.get(object.shape).unique()
    }

    /// Whether an object is young.
    ///
    /// Survivors keep their marks, so an object is young while it carries none. `false` for no
    /// object.
    #[must_use]
    #[doc(hidden)]
    pub fn is_young(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let id = ObjectId::from_raw(value.as_handle());
        self.objects.holds(id) && !self.objects.is_marked(id)
    }

    /// The function a generator object was made by.
    ///
    /// `None` for a value that is no generator.
    #[must_use]
    pub fn generator_function(&self, value: Value) -> Option<Value> {
        if !value.is_object() {
            return None;
        }
        let id = ObjectId::from_raw(value.as_handle());
        self.objects.try_get(id)?;
        self.generator(id).map(|(_, frame)| frame.function())
    }

    /// Whether a value is an async function, async generators included.
    ///
    /// A bound function is not, whatever it binds.
    #[must_use]
    pub fn is_async_function(&self, value: Value) -> bool {
        self.code_flags(value)
            .is_some_and(|flags| flags.contains(crate::bytecode::CodeFlags::ASYNC))
    }

    /// Whether a value is a generator function, async ones included.
    #[must_use]
    pub fn is_generator_function(&self, value: Value) -> bool {
        self.code_flags(value)
            .is_some_and(|flags| flags.contains(crate::bytecode::CodeFlags::GENERATOR))
    }

    /// Whether a value is an `arguments` object.
    #[must_use]
    pub fn is_arguments_object(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let id = ObjectId::from_raw(value.as_handle());
        self.objects
            .try_get(id)
            .is_some_and(|object| matches!(*object.data(), ObjectData::Arguments { .. }))
    }

    /// What kind of code a JavaScript function runs, `None` for any other value.
    ///
    /// A host may ask of a handle that is no longer, or never was, this engine's, as of every other
    /// value here, so the object is found live before it is read.
    fn code_flags(&self, value: Value) -> Option<crate::bytecode::CodeFlags> {
        self.objects.try_get(value.as_object()?)?;
        let code = self.code_of_function(value)?;
        Some(self.codes.get(code).flags)
    }

    /// How many entries a `WeakMap` or `WeakSet` holds.
    ///
    /// Those no collection found dead yet. `None` for no such collection.
    #[must_use]
    pub fn weak_collection_size(&self, value: Value) -> Option<u32> {
        if !value.is_object() {
            return None;
        }
        let id = ObjectId::from_raw(value.as_handle());
        let object = self.objects.try_get(id)?;
        matches!(*object.data(), ObjectData::Table { .. }).then(|| self.table_size(id))
    }

    /// `CreateAsyncFromSyncIterator`, the async iterator `for await` makes of a sync one.
    ///
    /// # Errors
    /// A `TypeError` for a value that is no object, and whatever reading `next` throws.
    pub fn async_from_sync_iterator(&mut self, iterator: Value) -> crate::JsResult<Value> {
        self.door(iterator);
        if !iterator.is_object() {
            return self.throw_type_error(
                crate::message::Message::CalledOnNonObject,
                &["CreateAsyncFromSyncIterator"],
            );
        }
        let key = self.realm.keys.next;
        let next = self.get(ObjectId::from_raw(iterator.as_handle()), key)?;
        self.wrap_sync_iterator(iterator, next)
            .map(|(wrapper, _)| wrapper)
    }
}
