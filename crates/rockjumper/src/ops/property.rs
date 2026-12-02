// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading, writing, defining and deleting properties.
//!
//! The specification's `[[Get]]`, `[[Set]]`, `[[GetOwnProperty]]`, `[[DefineOwnProperty]]`,
//! `[[Delete]]` and `[[OwnPropertyKeys]]`. Each takes the object searched up the prototype chain
//! and the receiver, which a getter runs with as `this`. An array's `length` and a string object's
//! indices are handled before the ordinary path.

use crate::engine::{Engine, JsResult};
use crate::heap::object::{ElementsRef, ObjectData, ObjectId, PropertyKey, SparseElement};
use crate::heap::scope::ScopeId;
use crate::heap::shape::Attributes;
use crate::host::exotic::{Exotic, HostExotic};
use crate::message::Message;
use crate::value::Value;

/// How many elements of an applied list are kept without an allocation.
pub(crate) const APPLIED_INLINE: usize = 16;

/// What a sparse element costs the heap the collector cannot see, its entry and the map's share.
const SPARSE_ELEMENT_BYTES: usize = size_of::<SparseElement>() + size_of::<u32>() + 32;

/// The elements an `apply` hands its callee, copied out of the array that held them.
pub(crate) type AppliedList = smallvec::SmallVec<[Value; APPLIED_INLINE]>;

/// One property, as it is stored.
///
/// An accessor keeps its getter in `value` and its setter in `setter`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Property {
    /// The value, or an accessor's getter, [`Value::EMPTY`] for none.
    pub value: Value,
    /// The setter, when this is an accessor.
    pub setter: Value,
    /// What the property is allowed to do.
    pub attributes: Attributes,
}

impl Property {
    /// A plain data property.
    #[must_use]
    pub const fn data(value: Value, attributes: Attributes) -> Self {
        Self {
            value,
            setter: Value::EMPTY,
            attributes,
        }
    }

    /// A getter and a setter, either of which may be absent.
    #[must_use]
    pub const fn accessor(get: Value, set: Value, attributes: Attributes) -> Self {
        Self {
            value: get,
            setter: set,
            attributes: attributes.with(Attributes::ACCESSOR),
        }
    }

    /// Whether the property is a getter/setter pair.
    #[inline]
    #[must_use]
    pub const fn is_accessor(self) -> bool {
        self.attributes.is_accessor()
    }
}

/// The most keys `Reflect.ownKeys` and `Object.getOwnPropertyNames` list, as other engines do.
pub(crate) const MOST_LISTED_KEYS: usize = 1 << 24;

/// The heap a listed key takes, its string and its slot in the array the list becomes.
const LISTED_KEY_BYTES: usize = 48;

/// Defining properties.
impl Engine {
    /// The unchecked half of [`Api::ordinary_own_property`](crate::Api::ordinary_own_property).
    pub(crate) fn ordinary_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> Option<Property> {
        // An ordinary object answers both questions below by its tag alone.
        if matches!(
            *self.objects.get(object).data(),
            ObjectData::Ordinary { .. }
        ) && let PropertyKey::Name(_) | PropertyKey::Symbol(_) | PropertyKey::Private(_) = key
        {
            let target = self.objects.get(object);
            let Some(location) = self.shapes.lookup(target.shape, key) else {
                // A name waiting to be made is made where a lookup would miss it.
                if self.make_lazy(object, key) {
                    return self.ordinary_own_property(object, key);
                }
                return None;
            };
            let target = self.objects.get(object);
            let value = target.slot(location.slot);
            let setter = if location.attributes.is_accessor() {
                target.slot(location.slot + 1)
            } else {
                Value::EMPTY
            };
            return Some(Property {
                value,
                setter,
                attributes: location.attributes,
            });
        }
        // A function's own property its layout holds answers as an ordinary object's, since its
        // legacy pair is never in the layout and a deferred prototype is marked there.
        if matches!(
            *self.objects.get(object).data(),
            ObjectData::Function { .. }
        ) && let PropertyKey::Name(_) | PropertyKey::Symbol(_) | PropertyKey::Private(_) = key
            && let Some(location) = self.shapes.lookup(self.objects.get(object).shape, key)
            && !location.attributes.contains(Attributes::LAZY_PROTOTYPE)
        {
            let target = self.objects.get(object);
            let setter = if location.attributes.is_accessor() {
                target.slot(location.slot + 1)
            } else {
                Value::EMPTY
            };
            return Some(Property {
                value: target.slot(location.slot),
                setter,
                attributes: location.attributes,
            });
        }
        if key == self.realm.keys.prototype {
            self.materialize_function_prototype(object, key);
        }
        if let Some(exotic) = self.exotic_own_property(object, key) {
            return exotic;
        }
        match key {
            PropertyKey::Index(index) => {
                let mut property = self.element_property(object, index)?;
                // A mapped `arguments` element answers with what its parameter holds now, not with
                // what the caller passed.
                if let Some((scope, slot)) = self.argument_slot(object, key) {
                    property.value = self.scopes.get(scope).values[slot as usize];
                }
                Some(property)
            }
            PropertyKey::Name(_) | PropertyKey::Symbol(_) | PropertyKey::Private(_) => {
                let shape = self.objects.get(object).shape;
                let Some(location) = self.shapes.lookup(shape, key) else {
                    // An object that stopped being ordinary keeps the names it was given to make
                    // later, as a context's global keeps `Intl` and `Temporal`.
                    if self.make_lazy(object, key) {
                        return self.ordinary_own_property(object, key);
                    }
                    return None;
                };
                let target = self.objects.get(object);
                let value = target.slot(location.slot);
                let setter = if location.attributes.is_accessor() {
                    target.slot(location.slot + 1)
                } else {
                    Value::EMPTY
                };
                Some(Property {
                    value,
                    setter,
                    attributes: location.attributes,
                })
            }
        }
    }

    /// A data property's value along the chain with nothing run.
    pub(crate) fn data_value_on_chain(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> Option<Value> {
        let mut at = object;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                return None;
            }
            if let Some(property) = self.ordinary_own_property(at, key) {
                return (!property.is_accessor()).then_some(property.value);
            }
            at = self.ordinary_prototype_of(at);
        }
        None
    }

    /// Completes a deferred own function prototype without running JavaScript.
    ///
    /// A representation change, not `DefineOwnProperty`.
    #[cold]
    fn materialize_function_prototype(&mut self, object: ObjectId, key: PropertyKey) {
        let ObjectData::Function {
            state: function, ..
        } = *self.objects.get(object).data()
        else {
            return;
        };
        let shape = self.objects.get(object).shape;
        let Some(location) = self.shapes.lookup(shape, key) else {
            return;
        };
        if !location.attributes.contains(Attributes::LAZY_PROTOTYPE) {
            return;
        }
        let held = self.functions.get(function);
        let flags = match held.kind {
            crate::function::FunctionKind::Js { code, .. } => self.codes.get(code).flags,
            _ => crate::bytecode::CodeFlags::empty(),
        };
        let realm = self
            .realm_at(held.realm)
            .expect("a live function keeps its creation realm");
        // A generator function's inherits what its generators do and has no back-link, since a
        // generator is never constructed.
        let (inherits, constructor_key) = match crate::realm::ClosureLayout::of(flags) {
            crate::realm::ClosureLayout::Generator => (realm.generator_prototype, None),
            crate::realm::ClosureLayout::AsyncGenerator => (realm.async_generator_prototype, None),
            _ => (realm.object_prototype, Some(realm.keys.constructor)),
        };
        // The function's, whoever read it first, a watched evaluation does not make it its own.
        let prototype = self.making_for(object, |engine| engine.new_object(inherits));
        if let Some(constructor_key) = constructor_key {
            let backlink = Property::data(Value::object(object.raw()), Attributes::BUILTIN);
            self.define_on_new(prototype, constructor_key, backlink);
        }

        // Lazy and materialized data both occupy one slot. Existing names keep their offsets and
        // order, but the new shape makes every previously learned layout distinguish the two.
        let attributes = location.attributes.without(Attributes::LAZY_PROTOTYPE);
        let (materialized, kept) = self.shapes.change_attributes(shape, key, attributes);
        self.note_reshape(object);
        if kept {
            self.objects.get_mut(object).shape = materialized;
        } else {
            self.move_slots(object, shape, materialized);
        }
        let slot = self
            .shapes
            .lookup(materialized, key)
            .map_or(location.slot, |held| held.slot);
        self.write_field(object, key, slot, Value::object(prototype.raw()));
    }

    /// The exotic own properties, an array's `length`, a string object's characters.
    ///
    /// Returns `Some(None)` where the object *is* exotic for this key but has nothing there, so
    /// that the caller does not then look at the ordinary storage and find something stale.
    pub(crate) fn exotic_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> Option<Option<Property>> {
        match self.objects.get(object).data() {
            ObjectData::Array { length } => {
                let length = *length;
                if key == self.length_key() {
                    let attributes = self.array_length_attributes(object);
                    return Some(Some(Property::data(Value::from(length), attributes)));
                }
                None
            }
            // A typed array's elements are bytes, absent rather than inherited out of range.
            ObjectData::Internal(_) => {
                let view = self.typed_array_of(object)?;
                let index = self.canonical_index(key)?;
                let attributes = if self.view_immutable(view) {
                    Attributes::ENUMERABLE
                } else {
                    Attributes::DEFAULT
                };
                Some(index.and_then(|index| {
                    self.read_element(view, index)
                        .map(|value| Property::data(value, attributes))
                }))
            }
            // A sloppy ordinary function's `caller` and `arguments` are the realm's two pairs.
            ObjectData::Function { .. } => {
                let which = self.legacy_accessor(object, key)?;
                Some(Some(Property::accessor(
                    Value::object(which[0].raw()),
                    Value::object(which[1].raw()),
                    Attributes::CONFIGURABLE,
                )))
            }
            ObjectData::Primitive(value) if value.is_string() => {
                let string = crate::heap::string::StringId::from_raw(value.as_handle());
                let len = self.strings.len_of(string);
                if key == self.length_key() {
                    return Some(Some(Property::data(Value::from(len), Attributes::NONE)));
                }
                if let PropertyKey::Index(index) = key {
                    if index >= len {
                        // Past the end it is an ordinary property again, so fall through.
                        return None;
                    }
                    let unit = self.strings.unit_at(string, index).unwrap_or(0);
                    let piece = self.strings.from_unit(unit);
                    let attributes = Attributes::ENUMERABLE;
                    return Some(Some(Property::data(Value::string(piece.raw()), attributes)));
                }
                None
            }
            _ => None,
        }
    }

    /// The accessor pair a function's legacy `caller` or `arguments` is, if it has one.
    ///
    /// Only a sloppy ordinary function has them.
    pub(crate) fn legacy_accessor(
        &self,
        object: ObjectId,
        key: PropertyKey,
    ) -> Option<[ObjectId; 2]> {
        let which = if key == self.realm.keys.caller {
            self.realm.legacy_caller
        } else if key == self.realm.keys.arguments {
            self.realm.legacy_arguments
        } else {
            return None;
        };
        if which[0].is_none() {
            return None;
        }
        // A property a program defined of that name is a property, not this.
        let shape = self.objects.get(object).shape;
        if self.shapes.lookup(shape, key).is_some() {
            return None;
        }
        self.has_legacy_properties(object).then_some(which)
    }

    /// Whether a function is a sloppy ordinary one, the only kind with a legacy `caller` and
    /// `arguments`, and the only `this` their accessors answer for.
    pub(crate) fn has_legacy_properties(&self, object: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(object).data() else {
            return false;
        };
        let held = self.functions.get(state);
        // Not a host's function either, as Web IDL's built-ins have none.
        if held.this_mode != crate::function::ThisMode::Global {
            return false;
        }
        let crate::function::FunctionKind::Js { code, home, .. } = held.kind else {
            return false;
        };
        // A method has a home object, and a method is not one of these however sloppy it is.
        if home.is_some() {
            return false;
        }
        let flags = self.codes.get(code).flags;
        let excluded = crate::bytecode::CodeFlags::STRICT
            .union(crate::bytecode::CodeFlags::ARROW)
            .union(crate::bytecode::CodeFlags::METHOD)
            .union(crate::bytecode::CodeFlags::GENERATOR)
            .union(crate::bytecode::CodeFlags::ASYNC)
            .union(crate::bytecode::CodeFlags::CONSTRUCTOR);
        !flags.intersects(excluded)
    }

    /// The element index a key names on a typed array.
    ///
    /// `None` for an ordinary name, `Some(None)` for a canonical numeric string that is no valid
    /// index.
    fn canonical_index(&mut self, key: PropertyKey) -> Option<Option<usize>> {
        match key {
            PropertyKey::Index(index) => Some(Some(index as usize)),
            PropertyKey::Name(id) => {
                // Most names asked of a typed array are no number by their first unit.
                if !self.strings.unit_at(id, 0).is_some_and(starts_a_number) {
                    return None;
                }
                let text = self.strings.to_rust_string(id);
                if !is_canonical_numeric(&text) {
                    return None;
                }
                // `"-0"` is canonical numeric but no valid index.
                if text == "-0" {
                    return Some(None);
                }
                // A canonical numeric string that is not an index, negative, fractional, or past
                // the range, is still an element access, and it finds nothing.
                Some(text.parse::<f64>().ok().and_then(|number| {
                    let whole = number.trunc();
                    (whole == number && (0.0..9.007_199_254_740_992e15).contains(&whole))
                        .then_some(whole as usize)
                }))
            }
            _ => None,
        }
    }

    /// Whether a name is a number's canonical string, which a typed array answers itself.
    ///
    /// Asked of a key that is no index. A name that cannot be read in place counts as one, which
    /// only sends the read the long way.
    pub(crate) fn canonical_numeric_name(&self, id: crate::heap::string::StringId) -> bool {
        use rockjumper_syntax::TextRef;
        match self.strings.flat_of(id) {
            Some(TextRef::Latin1(bytes)) => {
                bytes
                    .first()
                    .is_some_and(|&unit| starts_a_number(u16::from(unit)))
                    && std::str::from_utf8(bytes).is_ok_and(is_canonical_numeric)
            }
            Some(TextRef::Utf16(_)) | None => true,
        }
    }

    /// Whether a typed array's layout and chain alone answer a read of `key`.
    ///
    /// Every name but the canonical numeric strings, which are elements or nothing, and the
    /// symbols, so a layout may hold the answer for one ([`Engine::ordinary_named`]).
    fn view_names(&self, key: PropertyKey) -> bool {
        match key {
            PropertyKey::Name(id) => !self.canonical_numeric_name(id),
            PropertyKey::Symbol(_) => true,
            PropertyKey::Index(_) | PropertyKey::Private(_) => false,
        }
    }

    /// The property at an index, from whichever element storage the object has.
    fn element_property(&self, object: ObjectId, index: u32) -> Option<Property> {
        match self.objects.get(object).elements.view() {
            ElementsRef::None => None,
            ElementsRef::Dense(values) => match values.get(index as usize) {
                Some(&value) if !value.is_empty() => {
                    Some(Property::data(value, Attributes::DEFAULT))
                }
                _ => None,
            },
            ElementsRef::Doubles(words) => words
                .get(index as usize)
                .filter(|&&word| word != crate::heap::object::HOLE_NAN)
                .map(|&word| {
                    Property::data(crate::heap::object::double_value(word), Attributes::DEFAULT)
                }),
            ElementsRef::Sparse(map) => map.get(&index).map(|element| Property {
                value: element.value,
                setter: element.setter,
                attributes: element.attributes,
            }),
        }
    }

    /// The `length` key, which every array operation needs.
    ///
    /// Interned once at bootstrap. This is asked for on every property access on an array, so
    /// looking it up by text each time would be a hash and a probe on the hottest path there is.
    #[inline]
    #[must_use]
    pub(crate) fn length_key(&self) -> PropertyKey {
        self.realm.keys.length
    }

    /// An array's `length` is writable unless something made it not.
    #[inline]
    pub(crate) fn array_length_attributes(&self, object: ObjectId) -> Attributes {
        // Stored as a hidden own property only once non-writable, which is rare.
        let shape = self.objects.get(object).shape;
        if self.shapes.get(shape).slot_count == 0 {
            return Attributes::WRITABLE;
        }
        let key = self.non_writable_length_key();
        if self.shapes.has(shape, key) {
            Attributes::NONE
        } else {
            Attributes::WRITABLE
        }
    }

    /// The key of the hidden marker that says an array's `length` was frozen.
    #[inline]
    pub(crate) fn non_writable_length_key(&self) -> PropertyKey {
        self.realm.keys.frozen_length
    }

    /// The internal methods of a host exotic object's class, or `None` for any other object.
    ///
    /// A clone of the class's handle, because the methods are handed the engine.
    #[inline]
    pub(crate) fn host_exotic(&self, object: ObjectId) -> Option<std::rc::Rc<dyn HostExotic>> {
        match *self.objects.get(object).data() {
            ObjectData::HostExotic { class, .. } => self.host_classes.get(class).exotic.clone(),
            _ => None,
        }
    }

    /// Whether an object answers for itself where no layout records it.
    #[inline]
    pub(crate) fn answers_itself(&self, object: ObjectId) -> bool {
        self.is_host_exotic(object) || self.proxy_of(object).is_some()
    }

    /// The unchecked half of [`Api::is_host_exotic`](crate::Api::is_host_exotic).
    #[inline]
    #[must_use]
    pub(crate) fn is_host_exotic(&self, object: ObjectId) -> bool {
        matches!(
            *self.objects.get(object).data(),
            ObjectData::HostExotic { .. }
        )
    }

    /// One link's own property, after proxies, typed arrays and namespaces are dealt with.
    ///
    /// # Errors
    /// Whatever the host throws.
    pub(crate) fn link_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Property>> {
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.sandbox_own_property(object, sandbox, key);
        }
        if let Some(exotic) = self.host_exotic(object) {
            // The host may run anything, and what it is asked about is held only here.
            let held = self.root_object(object);
            let answer = self.in_host(|engine| exotic.get_own_property(engine, object, key));
            self.unroot(held);
            self.door_exotic(&answer, |engine, found| {
                found
                    .as_ref()
                    .is_none_or(|property| engine.admits_property(property))
            });
            return match answer? {
                Exotic::Answer(found) => Ok(found),
                Exotic::Ordinary => Ok(self.ordinary_own_property(object, key)),
            };
        }
        Ok(self.ordinary_own_property(object, key))
    }

    /// One link's prototype, a host exotic object's `[[GetPrototypeOf]]` or the ordinary one.
    ///
    /// # Errors
    /// Whatever the host throws.
    pub(crate) fn link_prototype(&mut self, object: ObjectId) -> JsResult<ObjectId> {
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            let answer = self.in_host(|engine| exotic.get_prototype_of(engine, object));
            self.unroot(held);
            self.door_exotic(&answer, |engine, proto| {
                proto.is_none() || engine.admits_object(*proto)
            });
            if let Exotic::Answer(proto) = answer? {
                return Ok(proto);
            }
        }
        Ok(self.ordinary_prototype_of(object))
    }

    // The internal methods, fallible since a proxy's trap can throw.

    /// The unchecked half of [`Api::get_own_property`](crate::Api::get_own_property).
    pub(crate) fn get_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Property>> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_get_own_property(proxy, key);
        }
        if self.is_host_exotic(object) {
            return self.link_own_property(object, key);
        }
        // A contextified global's own properties are the intrinsics it was built with and whatever
        // the sandbox holds, the sandbox winning. See `crate::host::context`.
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.sandbox_own_property(object, sandbox, key);
        }
        if self.is_namespace(object) {
            return self.namespace_own_property(object, key);
        }
        Ok(self.ordinary_own_property(object, key))
    }

    /// The unchecked half of [`Api::get_prototype_of`](crate::Api::get_prototype_of).
    pub(crate) fn get_prototype_of(&mut self, object: ObjectId) -> JsResult<ObjectId> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_get_prototype_of(proxy);
        }
        self.link_prototype(object)
    }

    /// The unchecked half of [`Api::set_prototype_of`](crate::Api::set_prototype_of).
    pub(crate) fn set_prototype_of(&mut self, object: ObjectId, proto: ObjectId) -> JsResult<bool> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_set_prototype_of(proxy, proto);
        }
        // A namespace's prototype is `null` and stays `null`. Setting it to `null` again is not an
        // error, it changes nothing, and setting it to anything else is refused.
        if self.is_namespace(object) {
            return Ok(proto.is_none());
        }
        if proto != self.ordinary_prototype_of(object) {
            self.unpristine(object);
        }
        if let Some(class) = self.host_class_of(object) {
            // An immutable prototype exotic object, `Window`, `Location` and the objects on their
            // chains, `SetImmutablePrototype`, which agrees only to the prototype it has.
            if self.host_classes.get(class).immutable_prototype {
                return Ok(self.ordinary_prototype_of(object) == proto);
            }
            if let Some(exotic) = self.host_exotic(object) {
                let held = self.root_object(object);
                let answer = self.in_host(|engine| exotic.set_prototype_of(engine, object, proto));
                self.unroot(held);
                self.door_exotic(&answer, |_, _| true);
                if let Exotic::Answer(done) = answer? {
                    return Ok(done);
                }
            }
        }
        Ok(self.ordinary_set_prototype_of(object, proto))
    }

    /// The unchecked half of [`Api::own_keys`](crate::Api::own_keys), for the engine's own callers.
    pub(crate) fn own_keys(&mut self, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_own_keys(proxy);
        }
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.sandbox_keys(object, sandbox);
        }
        if self.is_namespace(object) {
            return self.namespace_own_keys(object);
        }
        // No key list is longer than an array's elements can be.
        if let Some(view) = self.typed_array_of(object)
            && self.view_length(view) > crate::heap::object::MAX_DENSE as usize
        {
            return self.throw_range_error(Message::InvalidArrayLength, &[]);
        }
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            // The whole list, where the host answers it (`CrossOriginOwnPropertyKeys`).
            let whole = self.in_host(|engine| exotic.all_own_keys(engine, object));
            self.door_all_keys_answer(&whole);
            if let Exotic::Answer(keys) = whole.inspect_err(|_| self.unroot(held))? {
                self.unroot(held);
                return Ok(keys);
            }
            // WebIDL's order, what the host computes, supported indices, then supported names, and
            // then what was defined on the object, as an ordinary object lists it.
            let computed = self.in_host(|engine| exotic.own_keys(engine, object));
            self.unroot(held);
            self.door_keys_answer(&computed);
            let mut keys = computed?;
            keys.extend(self.ordinary_own_keys(object));
            return Ok(keys);
        }
        Ok(self.ordinary_own_keys(object))
    }

    /// The keys `Reflect.ownKeys` and `Object.getOwnPropertyNames` list, as [`Engine::own_keys`]
    /// has them, refused past [`MOST_LISTED_KEYS`] and past what the heap's budget leaves for their
    /// strings and their array.
    ///
    /// A typed array's indices are counted before any is listed.
    ///
    /// # Errors
    /// `RangeError: Too many properties to enumerate`, the heap's `RangeError`, or what the
    /// object's own keys throw.
    pub(crate) fn listed_keys(&mut self, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        if let Some(view) = self.typed_array_of(object)
            && self.view_length(view) > MOST_LISTED_KEYS
        {
            return self.throw_range_error(Message::TooManyProperties, &[]);
        }
        let keys = self.own_keys(object)?;
        if keys.len() > MOST_LISTED_KEYS {
            return self.throw_range_error(Message::TooManyProperties, &[]);
        }
        // An index's key becomes a string of its own and a slot of the array.
        let room = keys.len().saturating_mul(LISTED_KEY_BYTES);
        if self.past_budget(self.heap_figure().saturating_add(room)) {
            return Err(self.heap_limit_error());
        }
        Ok(keys)
    }

    /// The unchecked half of [`Api::is_extensible`](crate::Api::is_extensible).
    pub(crate) fn is_extensible(&mut self, object: ObjectId) -> JsResult<bool> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_is_extensible(proxy);
        }
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            let answer = self.in_host(|engine| exotic.is_extensible(engine, object));
            self.unroot(held);
            self.door_exotic(&answer, |_, _| true);
            if let Exotic::Answer(extensible) = answer? {
                return Ok(extensible);
            }
        }
        Ok(self.objects.get(object).extensible())
    }

    /// The unchecked half of [`Api::prevent_extensions`](crate::Api::prevent_extensions).
    pub(crate) fn prevent_extensions(&mut self, object: ObjectId) -> JsResult<bool> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_prevent_extensions(proxy);
        }
        self.unpristine(object);
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            let answer = self.in_host(|engine| exotic.prevent_extensions(engine, object));
            self.unroot(held);
            self.door_exotic(&answer, |_, _| true);
            if let Exotic::Answer(done) = answer? {
                return Ok(done);
            }
        }
        // A typed array whose length can still change refuses.
        if let Some(view) = self.typed_array_of(object)
            && !self.typed_array_fixed_length(&view)
        {
            return Ok(false);
        }
        self.objects.get_mut(object).set_extensible(false);
        Ok(true)
    }

    /// `IsTypedArrayFixedLength`, whether a typed array's length can no longer change.
    fn typed_array_fixed_length(&self, view: &crate::heap::table::View) -> bool {
        let Some(held) = self.buffer(view.buffer) else {
            return true;
        };
        let resizable = held.max_length.is_some();
        match view.length {
            None => !resizable,
            Some(_) => !resizable || held.shared,
        }
    }

    /// The unchecked half of [`Api::define_own_property`](crate::Api::define_own_property).
    pub(crate) fn define_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> JsResult<bool> {
        if let Some(proxy) = self.proxy_of(object) {
            let descriptor = Descriptor::from_property(&property);
            return self.proxy_define_own_property(proxy, key, &descriptor);
        }
        // Every write lands on the sandbox, which is what makes a context live rather than a copy.
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.sandbox_define(sandbox, key, property);
        }
        if let Some(exotic) = self.host_exotic(object) {
            let descriptor = Descriptor::from_property(&property);
            let held = self.root_object(object);
            let answer =
                self.in_host(|engine| exotic.define_own_property(engine, object, key, &descriptor));
            self.unroot(held);
            self.door_exotic(&answer, |_, _| true);
            if let Exotic::Answer(done) = answer? {
                return Ok(done);
            }
        }
        if self.is_namespace(object) && !self.namespace_answers_itself(object, key) {
            let descriptor = Descriptor::from_property(&property);
            return self.namespace_define(object, key, &descriptor);
        }
        self.ordinary_define_own_property(object, key, property)
    }

    /// The unchecked half of [`Api::delete_property`](crate::Api::delete_property).
    pub(crate) fn delete_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool> {
        if let Some(done) = self.dictionary_delete(object, key) {
            return Ok(done);
        }
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_delete(proxy, key);
        }
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            let answer = self.in_host(|engine| exotic.delete(engine, object, key));
            self.unroot(held);
            self.door_exotic(&answer, |_, _| true);
            if let Exotic::Answer(done) = answer? {
                return Ok(done);
            }
        }
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.sandbox_delete(object, sandbox, key);
        }
        // A name a namespace offers cannot be deleted. Anything else was never there.
        if self.is_namespace(object) && !self.namespace_answers_itself(object, key) {
            return Ok(!self.namespace_offers(object, key)?);
        }
        Ok(self.ordinary_delete_property(object, key))
    }

    // The forms that throw, where a refusal must be an error.

    /// The unchecked half of [`Api::set_or_throw`](crate::Api::set_or_throw).
    pub(crate) fn set_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<()> {
        if self.set_own_writable(object, key, value) {
            return Ok(());
        }
        if self.set(object, key, value)? {
            return Ok(());
        }
        self.refuse_assign(object, Value::object(object.raw()), key)
    }

    /// The unchecked half of `Api::create_data_property_or_throw`.
    ///
    /// [`Api::create_data_property_or_throw`](crate::Api::create_data_property_or_throw).
    pub(crate) fn create_data_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<()> {
        if self.create_data_property(object, key, value)? {
            return Ok(());
        }
        self.refuse_define(object, key)
    }

    /// The unchecked half of `Api::define_property_or_throw`.
    ///
    /// [`Api::define_property_or_throw`](crate::Api::define_property_or_throw).
    pub(crate) fn define_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<()> {
        if self.define_property_from_descriptor(object, key, descriptor)? {
            return Ok(());
        }
        self.refuse_define(object, key)
    }

    /// The unchecked half of `Api::delete_property_or_throw`.
    ///
    /// [`Api::delete_property_or_throw`](crate::Api::delete_property_or_throw).
    pub(crate) fn delete_property_or_throw(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<()> {
        if self.delete_property(object, key)? {
            return Ok(());
        }
        self.refuse_delete(object, key)
    }

    /// The unchecked half of [`Api::get_property`](crate::Api::get_property).
    pub(crate) fn get_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult {
        if self.hidden_symbol(key) {
            return self.private_symbol_get(object, key, receiver);
        }
        // The shared table first.
        let named = matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_));
        let shape = self.objects.get(object).shape;
        // Any receiver whose named properties are its layout's, a generator's `next` and a
        // function's `prototype` are found as an ordinary object's are.
        let ordinary = named && self.ordinary_named(object, key);
        if ordinary {
            // A table answer from beyond the layout does not hold where a lazy name waits.
            match self.remembered_or_absent(shape, key) {
                Some(Some((holder, slot))) if holder.is_none() || !self.lazy_name(object, key) => {
                    let from = if holder.is_none() { object } else { holder };
                    return Ok(self.objects.get(from).slot(slot));
                }
                Some(None) if !self.lazy_name(object, key) => return Ok(Value::UNDEFINED),
                _ => {}
            }
        }
        // What the walk finds is written into the table where every link answered by layout.
        let mut plain = ordinary;
        let mut current = object;
        let mut hops = 0u32;
        loop {
            // Each link asks whether it is a proxy, whose trap ends the walk.
            if let Some(proxy) = self.proxy_of(current) {
                return self.proxy_get(proxy, key, receiver);
            }
            // A host exotic object answers for itself, and nothing through it is remembered.
            if self.is_host_exotic(current) {
                plain = false;
                // The receiver may be an object further down the chain that only the caller's
                // local holds, and every trap this link asks may collect before a getter is called
                // on it, so it is held for the whole link.
                let held = self.root_object(current);
                self.roots.push(receiver);
                let step = self.host_link_read(current, key, receiver);
                self.unroot(held);
                let proto = match step? {
                    Ok(value) => return Ok(value),
                    Err(proto) => proto,
                };
                // Only a host exotic object can make a cycle, so it is bounded.
                if self.is_host_exotic(current) {
                    hops += 1;
                    if hops > 100_000 {
                        return Err(self.type_error("the prototype chain is cyclic"));
                    }
                }
                if proto.is_none() {
                    return Ok(Value::UNDEFINED);
                }
                current = proto;
                continue;
            }
            // A typed array's element access never reaches the chain.
            if let Some(view) = self.typed_array_of(current)
                && let Some(index) = self.canonical_index(key)
            {
                let Some(index) = index else {
                    return Ok(Value::UNDEFINED);
                };
                if index >= self.view_length(view) {
                    return Ok(Value::UNDEFINED);
                }
                return Ok(self.read_element(view, index).unwrap_or(Value::UNDEFINED));
            }
            // A namespace has no getters and no prototype, either it offers the name, in which case
            // the answer is another module's binding, read now, or the walk is over.
            if self.is_namespace(current) && !self.namespace_answers_itself(current, key) {
                if !self.namespace_offers(current, key)? {
                    return Ok(Value::UNDEFINED);
                }
                let name = self.key_name(key);
                return self.namespace_get(current, &name);
            }
            // A contextified global reads its sandbox and the sandbox's chain first, then its own
            // properties and chain, as node's interceptor reads them.
            if let Some(sandbox) = self.sandbox_of(current) {
                plain = false;
                if let Some(value) = self.sandbox_get(current, sandbox, key)? {
                    return Ok(value);
                }
                if let Some(property) = self.ordinary_own_property(current, key) {
                    let value = if !property.is_accessor() {
                        property.value
                    } else if property.value.is_empty() || property.value.is_undefined() {
                        Value::UNDEFINED
                    } else {
                        self.call_getter(property.value, receiver)?
                    };
                    return Ok(crate::host::context::in_place_of_sandbox(
                        current, sandbox, value,
                    ));
                }
                let proto = self.ordinary_prototype_of(current);
                if proto.is_none() {
                    return Ok(Value::UNDEFINED);
                }
                current = proto;
                hops += 1;
                continue;
            }
            if !matches!(key, PropertyKey::Index(_)) && self.ordinary_named(current, key) {
                match self.shapes.lookup(self.objects.get(current).shape, key) {
                    Some(location) if location.attributes.is_direct_data() => {
                        if plain {
                            let holder = if current == object {
                                ObjectId::NONE
                            } else {
                                current
                            };
                            self.remember(shape, key, holder, location.slot);
                        }
                        return Ok(self.objects.get(current).slot(location.slot));
                    }
                    Some(location) => {
                        let getter = self.objects.get(current).slot(location.slot);
                        if getter.is_empty() || getter.is_undefined() {
                            return Ok(Value::UNDEFINED);
                        }
                        // The walk found it, so the table keeps where for the next such object.
                        if current != object
                            && matches!(
                                *self.objects.get(object).data(),
                                ObjectData::Ordinary { .. }
                            )
                        {
                            let shape = self.objects.get(object).shape;
                            self.remember_getter(shape, key, current, location.slot);
                        }
                        return self.call_getter(getter, receiver);
                    }
                    None => {}
                }
                // A name waiting on this link is made where its layout misses it. The maker may
                // collect, and the receiver may be an object further down that only the caller's
                // local holds.
                if self.has_lazy(current) {
                    let held = self.root(receiver);
                    let made = self.make_lazy(current, key);
                    self.unroot(held);
                    if made {
                        plain = false;
                        continue;
                    }
                }
            } else {
                plain = false;
                if let Some(property) = self.ordinary_own_property(current, key) {
                    if !property.is_accessor() {
                        return Ok(property.value);
                    }
                    if property.value.is_empty() || property.value.is_undefined() {
                        return Ok(Value::UNDEFINED);
                    }
                    return self.call_getter(property.value, receiver);
                }
            }
            let proto = self.ordinary_prototype_of(current);
            if proto.is_none() {
                if plain {
                    self.remember_absent(shape, key);
                }
                return Ok(Value::UNDEFINED);
            }
            current = proto;
            hops += 1;
            // A remembered answer holds while the prototype generation does, which only a
            // prototype's reshaping moves, every link past the receiver has to be one.
            plain &= self.objects.get(current).prototype()
                && hops <= crate::runtime::PROTOTYPE_WALK as u32;
        }
    }

    /// One host exotic link of a read, its answer, or the prototype the read goes on to.
    ///
    /// `[[Get]]` itself first, for a host that answers a read without a descriptor, then the
    /// link's own property and its prototype. The caller holds the link and the receiver.
    fn host_link_read(
        &mut self,
        current: ObjectId,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult<Result<Value, ObjectId>> {
        if let Some(exotic) = self.host_exotic(current) {
            let answer = self.in_host(|engine| exotic.get(engine, current, key, receiver));
            self.door_exotic(&answer, |engine, value| engine.admits(*value));
            if let Exotic::Answer(value) = answer? {
                return Ok(Ok(value));
            }
        }
        if let Some(property) = self.link_own_property(current, key)? {
            if !property.is_accessor() {
                return Ok(Ok(property.value));
            }
            if property.value.is_empty() || property.value.is_undefined() {
                return Ok(Ok(Value::UNDEFINED));
            }
            return self.call_getter(property.value, receiver).map(Ok);
        }
        self.link_prototype(current).map(Err)
    }

    /// The unchecked half of [`Api::get`](crate::Api::get), for the engine's own callers.
    pub(crate) fn get(&mut self, object: ObjectId, key: PropertyKey) -> JsResult {
        self.get_property(object, key, Value::object(object.raw()))
    }

    /// The unchecked half of [`Api::has_property`](crate::Api::has_property).
    pub(crate) fn has_property(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool> {
        if self.hidden_symbol(key) {
            return Ok(self.proxy_of(object).is_none()
                && self.ordinary_own_property(object, key).is_some());
        }
        // The shared table first, as `[[Get]]` asks it.
        if matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && self.ordinary_named(object, key)
            && let Some(found) = self.remembered_or_absent(self.objects.get(object).shape, key)
            && (found.is_some_and(|(holder, _)| holder.is_none()) || !self.lazy_name(object, key))
        {
            return Ok(found.is_some());
        }
        let answer = self.has_property_along(object, key)?;
        // What the walk found is written into the table (`Engine::remember_read`).
        if matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && self.ordinary_named(object, key)
        {
            self.remember_read(Value::object(object.raw()), key);
        }
        Ok(answer)
    }

    /// [`Engine::has_property`]'s walk up the chain, one object at a time.
    fn has_property_along(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<bool> {
        let mut current = object;
        loop {
            if let Some(proxy) = self.proxy_of(current) {
                return self.proxy_has(proxy, key);
            }
            // As for `[[Get]]`, an index a typed array does not have is not inherited either.
            if let Some(view) = self.typed_array_of(current)
                && let Some(index) = self.canonical_index(key)
            {
                return Ok(index.is_some_and(|index| index < self.view_length(view)));
            }
            if self.is_namespace(current) && !self.namespace_answers_itself(current, key) {
                return self.namespace_offers(current, key);
            }
            if self.link_own_property(current, key)?.is_some() {
                return Ok(true);
            }
            let proto = self.link_prototype(current)?;
            if proto.is_none() {
                return Ok(false);
            }
            current = proto;
        }
    }

    /// The unchecked half of [`Api::set_property`](crate::Api::set_property).
    pub(crate) fn set_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        if self.hidden_symbol(key) {
            return self.private_symbol_set(key, value, receiver);
        }
        // A module namespace refuses every assignment.
        if self.is_namespace(object) {
            return Ok(false);
        }
        // A typed array's element is written straight into the bytes.
        if self.typed_array_of(object).is_some()
            && let Some(index) = self.canonical_index(key)
        {
            return self.typed_array_set(object, key, index, value, receiver);
        }

        // An own writable slot of an ordinary receiver is written directly.
        if receiver.bits() == Value::object(object.raw()).bits()
            && self.write_own_writable(receiver, key, value)
        {
            return Ok(true);
        }
        // The walk roots the receiver where it meets a host's traps or makers, which may collect,
        // and the receiver, an object further down that only the caller's local may hold, is
        // called with and written to last. Let go here, past every way out of the walk.
        let depth = self.roots.len();
        let done = self.set_along(object, key, value, receiver);
        self.roots.truncate(depth);
        done
    }

    /// `[[Get]]` of a private symbol, the object's own property or nothing, and nothing of a
    /// proxy, as V8 reads one.
    fn private_symbol_get(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult {
        if self.proxy_of(object).is_some() {
            return Ok(Value::UNDEFINED);
        }
        match self.ordinary_own_property(object, key) {
            Some(own) if own.is_accessor() => {
                if own.value.is_empty() || own.value.is_undefined() {
                    Ok(Value::UNDEFINED)
                } else {
                    self.call_getter(own.value, receiver)
                }
            }
            Some(own) => Ok(own.value),
            None => Ok(Value::UNDEFINED),
        }
    }

    /// `[[Set]]` of a private symbol, the receiver's own property, written or made whatever its
    /// prototypes hold and whether or not the receiver is extensible, as V8 adds a private symbol
    /// to a frozen object. A proxy refuses it, as V8's does.
    fn private_symbol_set(
        &mut self,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        if !receiver.is_object() {
            return Ok(false);
        }
        let target = ObjectId::from_raw(receiver.as_handle());
        if self.proxy_of(target).is_some() {
            return Ok(false);
        }
        match self.ordinary_own_property(target, key) {
            Some(own) if own.is_accessor() => {
                if own.setter.is_empty() || own.setter.is_undefined() {
                    return Ok(false);
                }
                self.call(own.setter, receiver, &[value])?;
                Ok(true)
            }
            Some(own) if !own.attributes.is_writable() => Ok(false),
            Some(own) => Ok(self.define_named(target, key, Property::data(value, own.attributes))),
            // Not enumerable, as V8 makes it, though no enumeration lists it anyway.
            None => {
                let attributes = Attributes::WRITABLE.with(Attributes::CONFIGURABLE);
                Ok(self.define_named(target, key, Property::data(value, attributes)))
            }
        }
    }

    /// [`Engine::set_property`] past its own fast write, the chain searched for a setter or a
    /// read-only property and the receiver then written. The caller lets go of what it roots.
    fn set_along(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        // The whole chain is searched for a setter or read-only property first.
        let mut current = object;
        loop {
            if let Some(proxy) = self.proxy_of(current) {
                // Only the first link can be the proxy the program wrote to. Further down, the
                // proxy's own `set` trap receives the original receiver and takes over from here.
                return self.proxy_set(proxy, key, value, receiver);
            }
            // A typed array up the chain takes over the write.
            if current != object
                && self.typed_array_of(current).is_some()
                && let Some(index) = self.canonical_index(key)
            {
                return self.typed_array_set(current, key, index, value, receiver);
            }
            // So does a module namespace, which refuses every write wherever it is on the chain,
            // and asks nothing of its names, so a deferred one is not evaluated for it.
            if current != object && self.is_namespace(current) {
                return Ok(false);
            }
            // A host exotic object's `[[Set]]` may be its own, an indexed or a named setter, and
            // takes over from wherever on the chain it is, with the receiver the program wrote.
            if let Some(exotic) = self.host_exotic(current) {
                // Held to the end of the walk, below the link's own root.
                self.roots.push(receiver);
                let held = self.root_object(current);
                let answer =
                    self.in_host(|engine| exotic.set(engine, current, key, value, receiver));
                self.unroot(held);
                self.door_exotic(&answer, |_, _| true);
                if let Exotic::Answer(done) = answer? {
                    return Ok(done);
                }
            }
            // A name waiting on this link is made by the lookup, and the maker may collect.
            if self.has_lazy(current) {
                self.roots.push(receiver);
            }
            if let Some(property) = self.link_own_property(current, key)? {
                if property.is_accessor() {
                    if property.setter.is_empty() || property.setter.is_undefined() {
                        return Ok(false);
                    }
                    self.call(property.setter, receiver, &[value])?;
                    return Ok(true);
                }
                if !property.attributes.is_writable() {
                    return Ok(false);
                }
                // A data property found on a *prototype* does not block the write. It is shadowed
                // by an own property on the receiver.
                break;
            }
            let proto = self.link_prototype(current)?;
            if proto.is_none() {
                break;
            }
            current = proto;
        }

        if !receiver.is_object() {
            // Assigning through a primitive receiver succeeds silently in sloppy mode and does
            // nothing, which is what returning `false` here becomes.
            return Ok(false);
        }
        let target = ObjectId::from_raw(receiver.as_handle());
        // A receiver with its own `[[GetOwnProperty]]` is asked with it.
        if self.proxy_of(target).is_some()
            || self.is_namespace(target)
            || self.sandbox_of(target).is_some()
            || self.is_host_exotic(target)
        {
            let existing = self.get_own_property(target, key)?;
            let descriptor = match existing {
                Some(existing) if existing.is_accessor() => return Ok(false),
                Some(existing) if !existing.attributes.is_writable() => return Ok(false),
                // Only the value is restated, what the property already is stays.
                Some(_) => Descriptor {
                    value: Some(value),
                    ..Descriptor::default()
                },
                None => Descriptor {
                    value: Some(value),
                    writable: Some(true),
                    enumerable: Some(true),
                    configurable: Some(true),
                    ..Descriptor::default()
                },
            };
            return self.define_property_from_descriptor(target, key, &descriptor);
        }
        match self.ordinary_own_property(target, key) {
            Some(existing) if existing.is_accessor() => Ok(false),
            Some(existing) if !existing.attributes.is_writable() => Ok(false),
            Some(existing) => {
                let property = Property {
                    value,
                    setter: Value::EMPTY,
                    attributes: existing.attributes,
                };
                self.ordinary_define_own_property(target, key, property)
            }
            None => {
                if !self.objects.get(target).extensible() {
                    return Ok(false);
                }
                self.ordinary_define_own_property(
                    target,
                    key,
                    Property::data(value, Attributes::DEFAULT),
                )
            }
        }
    }

    /// The unchecked half of [`Api::create_data_property`](crate::Api::create_data_property).
    pub(crate) fn create_data_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool> {
        // A name new to an ordinary object, or held with these attributes, cannot be refused, so
        // it is added or written by its layout with no descriptor built and checked.
        if matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && self.defines_plainly(object)
        {
            let shape = self.objects.get(object).shape;
            let found = self.shapes.lookup(shape, key);
            if found.is_none_or(|location| location.attributes == Attributes::DEFAULT) {
                let property = Property::data(value, Attributes::DEFAULT);
                return Ok(self.define_named(object, key, property));
            }
        }
        let descriptor = Descriptor {
            value: Some(value),
            writable: Some(true),
            enumerable: Some(true),
            configurable: Some(true),
            ..Descriptor::default()
        };
        self.define_property_from_descriptor(object, key, &descriptor)
    }

    /// The elements of an array-like read where they are, for `CreateListFromArrayLike`.
    ///
    /// A list of at most [`APPLIED_INLINE`] is kept in the value itself, so a short `apply`
    /// makes no allocation.
    pub(crate) fn array_like_run(&self, object: ObjectId) -> Option<AppliedList> {
        let held = self.objects.get(object);
        let (length, mapped) = match *held.data() {
            ObjectData::Array { length } if held.shape == self.realm.array_shape => (length, false),
            ObjectData::Arguments { .. }
                if held.shape.is_some()
                    && (held.shape == self.realm.arguments_shape
                        || held.shape == self.realm.arguments_shape_strict) =>
            {
                (u32::try_from(held.slot(0).as_int()?).ok()?, true)
            }
            _ => return None,
        };
        let run = held.elements.dense_values()?;
        // Past a list's longest, the long way says so ([`Engine::create_argument_list`]).
        if length > crate::heap::object::MAX_DENSE
            || (!self.jit.no_elements()
                && (run.len() < length as usize || run.iter().any(|value| value.is_empty())))
        {
            return None;
        }
        let value_at = |index: u32| {
            run.get(index as usize)
                .copied()
                .filter(|value| !value.is_empty())
                .unwrap_or(Value::UNDEFINED)
        };
        // Only an `arguments` object has elements that stand for a parameter's binding.
        if !mapped {
            return Some((0..length).map(value_at).collect());
        }
        Some(
            (0..length)
                .map(
                    |index| match self.argument_slot(object, PropertyKey::Index(index)) {
                        Some((scope, slot)) => self.scopes.get(scope).values[slot as usize],
                        None => value_at(index),
                    },
                )
                .collect(),
        )
    }

    /// The scope slot an `arguments` element still shares, if any.
    fn argument_slot(&self, object: ObjectId, key: PropertyKey) -> Option<(ScopeId, u32)> {
        let ObjectData::Arguments { map } = *self.objects.get(object).data() else {
            return None;
        };
        if map == u32::MAX {
            return None;
        }
        let PropertyKey::Index(index) = key else {
            return None;
        };
        let Some(crate::heap::table::Internal::Arguments(held)) = self.internals.get(map as usize)
        else {
            return None;
        };
        let slot = *held.slots.get(index as usize)?;
        if slot == u32::MAX {
            None
        } else {
            Some((held.scope, slot))
        }
    }

    /// Stops an element and its parameter being the same binding, for ever.
    fn unmap_argument(&mut self, object: ObjectId, key: PropertyKey) {
        let ObjectData::Arguments { map } = *self.objects.get(object).data() else {
            return;
        };
        if map == u32::MAX {
            return;
        }
        let PropertyKey::Index(index) = key else {
            return;
        };
        if let Some(crate::heap::table::Internal::Arguments(held)) =
            self.internals.get_mut(map as usize)
            && let Some(slot) = held.slots.get_mut(index as usize)
        {
            *slot = u32::MAX;
        }
    }

    /// `[[Set]]` on an integer-indexed exotic object, directly or through it.
    ///
    /// A missing index reports success and goes nowhere.
    ///
    /// # Errors
    /// Whatever converting the value or defining on the receiver throws.
    fn typed_array_set(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        index: Option<usize>,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        let Some(view) = self.typed_array_of(object) else {
            return Ok(true);
        };
        // Over an immutable buffer every canonical numeric key refuses the write, an index or not,
        // on the array or through it, a `TypeError` in strict code, before the value is converted.
        if self.view_immutable(view) {
            return Ok(false);
        }
        if receiver.is_object() && ObjectId::from_raw(receiver.as_handle()) == object {
            match index {
                Some(index) => self.write_element(view, index, value)?,
                // A canonical numeric string that is not an index still converts its value, by the
                // array's own content type, and then goes nowhere.
                None => {
                    if view.kind.is_big() {
                        self.to_bigint(value)?;
                    } else {
                        self.to_number(value)?;
                    }
                }
            }
            return Ok(true);
        }
        if !matches!(index, Some(index) if index < self.view_length(view)) {
            return Ok(true);
        }
        // The index is one this array has, so the write falls through to the receiver as an
        // ordinary one would, defining the property there rather than assigning to it.
        if !receiver.is_object() {
            return Ok(false);
        }
        let target = ObjectId::from_raw(receiver.as_handle());
        match self.get_own_property(target, key)? {
            Some(existing) if existing.is_accessor() || !existing.attributes.is_writable() => {
                Ok(false)
            }
            Some(existing) => {
                let property = Property {
                    value,
                    setter: Value::EMPTY,
                    attributes: existing.attributes,
                };
                self.define_own_property(target, key, property)
            }
            None => self.create_data_property(target, key, value),
        }
    }

    /// The unchecked half of [`Api::set`](crate::Api::set), for the engine's own callers.
    pub(crate) fn set(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool> {
        self.set_property(object, key, value, Value::object(object.raw()))
    }

    /// Whether the object's own indexed properties are its elements alone.
    ///
    /// [`Engine::ordinary_named`]'s sibling, asked of prototypes above a fast element store.
    pub(crate) fn ordinary_indexed(&self, object: ObjectId) -> bool {
        matches!(
            *self.objects.get(object).data(),
            ObjectData::Ordinary { .. }
                | ObjectData::Array { .. }
                | ObjectData::Function { .. }
                | ObjectData::Date(_)
                | ObjectData::Error
        ) || matches!(
            *self.objects.get(object).data(),
            ObjectData::Primitive(value) if !value.is_string()
        )
    }

    /// Whether an object's names are its layout's, for caches learning by layout.
    #[inline]
    pub(crate) fn names_by_layout(&self, data: &ObjectData) -> bool {
        match *data {
            ObjectData::Ordinary { .. } => true,
            ObjectData::HostExotic { class, .. } => self.host_classes.get(class).names_by_layout,
            _ => false,
        }
    }

    /// Whether the shared table answers a read of `key` off this object.
    #[inline]
    pub(crate) fn table_answers(
        &self,
        object: &crate::heap::object::Object,
        key: PropertyKey,
    ) -> bool {
        let data = object.data();
        if self.names_by_layout(data) {
            return true;
        }
        if matches!(key, PropertyKey::Index(_)) || object.lazy() {
            return false;
        }
        match *data {
            ObjectData::Table { .. }
            | ObjectData::TableIterator { .. }
            | ObjectData::Date(_)
            | ObjectData::Error
            | ObjectData::Generator { .. }
            | ObjectData::Promise { .. }
            | ObjectData::RegExp(_) => true,
            ObjectData::Array { .. } => key != self.realm.keys.length,
            ObjectData::Function { .. } => {
                key != self.realm.keys.caller && key != self.realm.keys.arguments
            }
            _ => false,
        }
    }

    /// Whether the object's own named properties are only the ones its layout names.
    pub(crate) fn ordinary_named(&self, object: ObjectId, key: PropertyKey) -> bool {
        match *self.objects.get(object).data() {
            // Ordinary objects with internal slots, what they hold is no name of theirs.
            ObjectData::Ordinary { .. }
            | ObjectData::Date(_)
            | ObjectData::Error
            | ObjectData::Generator { .. }
            | ObjectData::Promise { .. }
            | ObjectData::Table { .. }
            | ObjectData::TableIterator { .. }
            | ObjectData::RegExp(_) => true,
            // An array's `length` is a field, and a string wrapper's is the string's. Every other
            // name of either is its layout's.
            ObjectData::Array { .. } => key != self.realm.keys.length,
            ObjectData::Primitive(value) => !value.is_string() || key != self.realm.keys.length,
            // A sloppy ordinary function's `caller` and `arguments` are no names of its layout.
            ObjectData::Function { .. } => {
                key != self.realm.keys.caller
                    && key != self.realm.keys.arguments
                    && (key != self.realm.keys.prototype
                        || self
                            .shapes
                            .lookup(self.objects.get(object).shape, key)
                            .is_none_or(|location| {
                                !location.attributes.contains(Attributes::LAZY_PROTOTYPE)
                            }))
            }
            // A host's list answers for its indices alone, and its names are its layout's.
            ObjectData::HostExotic { class, .. } => {
                !matches!(key, PropertyKey::Index(_))
                    && self.host_classes.get(class).names_by_layout
            }
            ObjectData::Internal(index) => match self.internals.get(index as usize) {
                // A typed array's elements are bytes, and its canonical numeric names are theirs.
                Some(crate::heap::table::Internal::View(view)) => {
                    view.kind != crate::heap::table::ElementKind::Raw && self.view_names(key)
                }
                // Never a data view, whose bytes are always a buffer's.
                Some(crate::heap::table::Internal::OwnView(_)) => self.view_names(key),
                // A contextified global answers out of its sandbox, and reading its slot would
                // answer with the intrinsic the sandbox is shadowing.
                Some(crate::heap::table::Internal::Sandbox(_)) => false,
                _ => true,
            },
            _ => false,
        }
    }

    /// A write that can only be a store into a slot, done as one.
    ///
    /// An own writable data property shadows the chain, so the layout's slot is the whole write.
    /// `false` means nothing happened and the caller takes the ordinary path.
    pub(crate) fn set_own_writable(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> bool {
        if !self.ordinary_named(object, key) {
            return false;
        }
        let shape = self.objects.get(object).shape;
        let Some(location) = self.shapes.lookup(shape, key) else {
            return false;
        };
        if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
            return false;
        }
        self.write_field(object, key, location.slot, value);
        true
    }

    /// `[[DefineOwnProperty]]`, for a property that is known to be new or replaceable.
    ///
    /// Does not run setters and does not walk the prototype chain, this is what
    /// `Object.defineProperty` does, and what an object literal does.
    ///
    /// # Errors
    /// Only from an exotic object whose definition can throw.
    pub(crate) fn ordinary_define_own_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> JsResult<bool> {
        // An element is a change a program can tell (`crate::host::pristine`). A name goes through
        // `define_named`, which says so itself.
        if matches!(key, PropertyKey::Index(_)) {
            self.unpristine(object);
        }
        // A typed array's element cannot be given attributes, cannot be made an accessor, and
        // cannot be created past the end. It can only be written.
        if let Some(view) = self.typed_array_of(object)
            && let Some(index) = self.canonical_index(key)
        {
            let Some(index) = index else { return Ok(false) };
            if index >= self.view_length(view) {
                return Ok(false);
            }
            if property.is_accessor() {
                return Ok(false);
            }
            // The attributes an element has are fixed. Asking for different ones is a refusal
            // rather than a change.
            let attributes = property.attributes;
            // Over an immutable buffer they are read-only and fixed, restating one is allowed,
            // changing one is not.
            if self.view_immutable(view) {
                let current = self.read_element(view, index).unwrap_or(Value::UNDEFINED);
                let restated =
                    property.value.is_empty() || self.same_value(property.value, current);
                return Ok(restated
                    && !attributes.is_writable()
                    && attributes.is_enumerable()
                    && !attributes.is_configurable());
            }
            if !attributes.is_writable()
                || !attributes.is_enumerable()
                || !attributes.is_configurable()
            {
                return Ok(false);
            }
            if !property.value.is_empty() {
                self.write_element(view, index, property.value)?;
            }
            return Ok(true);
        }

        // An array's `length` is not storage. Assigning to it truncates.
        let is_array = self.objects.get(object).data().is_array();
        if is_array {
            let length_key = self.length_key();
            if key == length_key {
                return self.set_array_length(object, property);
            }
        }
        // `ValidateAndApplyPropertyDescriptor`'s two refusing cases.
        if !matches!(key, PropertyKey::Private(_)) && !self.can_define(object, key, property) {
            return Ok(false);
        }
        // A string object's `length` and characters are the string's, fixed, so what `can_define`
        // let through restates them and nothing is made. A made `length` was listed twice among
        // its keys once `Object.freeze` restated it.
        if let ObjectData::Primitive(value) = *self.objects.get(object).data()
            && value.is_string()
        {
            let len = self
                .strings
                .len_of(crate::heap::string::StringId::from_raw(value.as_handle()));
            if key == self.length_key() || matches!(key, PropertyKey::Index(index) if index < len) {
                return Ok(true);
            }
        }
        // A mapped `arguments` element and its parameter are one binding.
        if let Some((scope, slot)) = self.argument_slot(object, key) {
            if property.is_accessor() {
                self.unmap_argument(object, key);
            } else {
                if !property.value.is_empty() {
                    self.scopes.get_mut(scope).values[slot as usize] = property.value;
                }
                if !property.attributes.is_writable() {
                    self.unmap_argument(object, key);
                }
            }
        }
        if is_array && let PropertyKey::Index(index) = key {
            // Past the end, defining an element changes `length`, which must be writable.
            let length = match *self.objects.get(object).data() {
                ObjectData::Array { length } => length,
                _ => 0,
            };
            if u64::from(index) >= u64::from(length)
                && !self.array_length_attributes(object).is_writable()
            {
                return Ok(false);
            }
            let ok = self.define_element(object, index, property)?;
            if ok {
                self.grow_array_length(object, index);
            }
            return Ok(ok);
        }
        match key {
            PropertyKey::Index(index) => self.define_element(object, index, property),
            PropertyKey::Name(_) | PropertyKey::Symbol(_) | PropertyKey::Private(_) => {
                Ok(self.define_named(object, key, property))
            }
        }
    }

    /// The layout an edit of `object` changes, made a dictionary's where the object is used as one.
    ///
    /// A plain object past the shared bound, or one that lost [`DICTIONARY_DELETES`] properties,
    /// which nothing inherits from, has its table edited in place from then on rather than a layout
    /// made each time, a namespace among them given up by the code that watched it. Its layout
    /// moves on only once a cache learned it ([`Engine::learnable`]).
    ///
    /// [`DICTIONARY_DELETES`]: crate::heap::shape::DICTIONARY_DELETES
    #[inline]
    pub(crate) fn dictionary_for(&mut self, object: ObjectId) -> crate::heap::shape::ShapeId {
        let shape = self.objects.get(object).shape;
        let held = self.shapes.get(shape);
        if held.dictionary()
            || held.count <= crate::heap::shape::DICTIONARY_THRESHOLD
                && self.shapes.deletes_of(shape) < crate::heap::shape::DICTIONARY_DELETES
        {
            return shape;
        }
        self.enter_dictionary(object, shape)
    }

    /// [`Engine::dictionary_for`] for an object past the shared bound or edited often.
    #[inline(never)]
    fn enter_dictionary(
        &mut self,
        object: ObjectId,
        shape: crate::heap::shape::ShapeId,
    ) -> crate::heap::shape::ShapeId {
        let held = self.objects.get(object);
        let watched = held.watched();
        if held.prototype()
            || !matches!(held.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
            || !self.shapes.owns_table(shape)
            || !crate::switches::dictionaries()
            || watched && self.is_a_global(object)
        {
            return shape;
        }
        // A namespace used as a dictionary stops being watched, and the code that took its slots
        // or its layout for constants goes.
        if watched {
            self.watches.with(|watches| {
                watches.forget(object.raw());
                watches.layout_changed(object.raw());
            });
            self.objects.get_mut(object).set_watched(false);
        }
        let dictionary = self.shapes.make_dictionary(shape);
        self.objects.get_mut(object).shape = dictionary;
        dictionary
    }

    /// Whether `object` is the global object of a live realm.
    fn is_a_global(&self, object: ObjectId) -> bool {
        self.realm.global == object
            || self.live_realms.iter().any(|&at| {
                self.realms[at as usize]
                    .as_ref()
                    .is_some_and(|realm| realm.global == object)
            })
    }

    /// An own data property of an object used as a dictionary no cache may learn, read out of its
    /// table.
    ///
    /// Such a dictionary's every read comes here rather than to a line. Another dictionary is read
    /// the general way, which its sites learn. `None` where the general read must decide, an
    /// absent key, an index or an accessor.
    #[inline]
    pub(crate) fn dictionary_get(&self, object: ObjectId, key: PropertyKey) -> Option<Value> {
        if !self.shapes.any_dictionary() {
            return None;
        }
        self.get_in_dictionary(object, key)
    }

    /// [`Engine::dictionary_get`] while any dictionary lives.
    #[inline(never)]
    fn get_in_dictionary(&self, object: ObjectId, key: PropertyKey) -> Option<Value> {
        let held = self.objects.get(object);
        if !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            || !self.shapes.get(held.shape).unlearnable()
            || held.lazy()
        {
            return None;
        }
        // Its table, as the recent answers keep nothing of a dictionary its edits do not forget.
        let location = self.shapes.dictionary_lookup(held.shape, key)?;
        location
            .attributes
            .is_direct_data()
            .then(|| held.slot(location.slot))
    }

    /// A write to an object used as a dictionary that the object and its plain chain decide alone.
    ///
    /// No cache knows a dictionary's layout, so every write comes here rather than to a line.
    /// `None` where the general write must decide, an index, an accessor or a read-only property
    /// on the object or its chain, a chain that is not plain, or an object that takes no more.
    #[inline]
    pub(crate) fn dictionary_set(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> Option<()> {
        if !self.shapes.any_dictionary() {
            return None;
        }
        self.set_in_dictionary(object, key, value)
    }

    /// [`Engine::dictionary_set`] while any dictionary lives.
    #[inline(never)]
    fn set_in_dictionary(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> Option<()> {
        let held = self.objects.get(object);
        let shape = held.shape;
        if !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            || !self.shapes.get(shape).dictionary()
            || held.lazy()
        {
            return None;
        }
        if let Some(location) = self.shapes.dictionary_lookup(shape, key) {
            if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
                return None;
            }
            self.objects.get_mut(object).set_slot(location.slot, value);
            return Some(());
        }
        if !held.extensible() {
            return None;
        }
        // An inherited property decides an addition only where it is an accessor or read-only,
        // which a plain chain's cached keys say at once.
        let proto = self.shapes.get(shape).proto;
        match self.chain_lets_add(proto, key) {
            Some(true) => {
                self.add_to_dictionary_slot(object, shape, key, value);
                return Some(());
            }
            Some(false) => return None,
            None => {}
        }
        let mut link = proto;
        while link.is_some() {
            let proto = self.objects.get(link);
            if !matches!(proto.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
                || proto.lazy()
            {
                return None;
            }
            if let Some(location) = self.shapes.lookup_unremembered(proto.shape, key) {
                if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
                    return None;
                }
                break;
            }
            link = self.shapes.get(proto.shape).proto;
        }
        self.add_to_dictionary_slot(object, shape, key, value);
        Some(())
    }

    /// Adds `key` holding `value` to a dictionary whose chain lets it take the key.
    fn add_to_dictionary_slot(
        &mut self,
        object: ObjectId,
        shape: crate::heap::shape::ShapeId,
        key: PropertyKey,
        value: Value,
    ) {
        let (moved, location) = self
            .shapes
            .add_to_dictionary(shape, key, Attributes::DEFAULT);
        if moved != shape {
            self.objects.get_mut(object).shape = moved;
            self.note_layout();
        }
        self.note_own_tables();
        let (shape, slot) = (moved, location.slot);
        let count = self.shapes.get(shape).slot_count as usize;
        let target = self.objects.get_mut(object);
        if target.slots().len() < count {
            target
                .slots_mut()
                .resize(self.shapes.room_after(shape, count), Value::UNDEFINED);
        }
        target.set_slot(slot, value);
    }

    /// Whether an addition of `key` below `proto` meets neither an accessor nor a read-only
    /// property, from the cached keys of a plain chain. `None` where the chain is not plain.
    fn chain_lets_add(&mut self, proto: ObjectId, key: PropertyKey) -> Option<bool> {
        if proto.is_none() {
            return Some(true);
        }
        let head = self.objects.get(proto).shape;
        let held = &self.chain_specials;
        if held.proto != proto || held.shape != head || held.protos != self.protos {
            self.chain_specials = self.chain_specials_of(proto, head);
        }
        let held = &self.chain_specials;
        held.plain.then(|| !held.keys.contains(&key))
    }

    /// The keys of `proto`'s chain an addition must ask about, where every link is plain.
    fn chain_specials_of(
        &self,
        proto: ObjectId,
        head: crate::heap::shape::ShapeId,
    ) -> ChainSpecials {
        let mut answer = ChainSpecials {
            proto,
            shape: head,
            protos: self.protos,
            plain: false,
            keys: smallvec::SmallVec::new(),
        };
        let mut link = proto;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if link.is_none() {
                answer.plain = true;
                return answer;
            }
            let held = self.objects.get(link);
            if !matches!(held.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
                || held.lazy()
            {
                return answer;
            }
            for (key, location) in self.shapes.properties_of(held.shape) {
                if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
                    if answer.keys.len() == CHAIN_SPECIALS {
                        return answer;
                    }
                    answer.keys.push(key);
                }
            }
            link = self.shapes.get(held.shape).proto;
        }
        answer
    }

    /// A delete from an object used as a dictionary, its table edited in place.
    ///
    /// `None` where the general delete must decide.
    #[inline]
    pub(crate) fn dictionary_delete(&mut self, object: ObjectId, key: PropertyKey) -> Option<bool> {
        if !self.shapes.any_dictionary() {
            return None;
        }
        self.delete_from_dictionary(object, key)
    }

    /// [`Engine::dictionary_delete`] while any dictionary lives.
    #[inline(never)]
    fn delete_from_dictionary(&mut self, object: ObjectId, key: PropertyKey) -> Option<bool> {
        let held = self.objects.get(object);
        let shape = held.shape;
        if !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            || !self.shapes.get(shape).dictionary()
            || held.lazy()
        {
            return None;
        }
        let (moved, gone) = match self.shapes.dictionary_delete(shape, key) {
            None => return Some(true),
            Some(Err(_)) => return Some(false),
            Some(Ok(answer)) => answer,
        };
        if moved != shape {
            self.note_layout();
        }
        let target = self.objects.get_mut(object);
        target.shape = moved;
        target.set_slot(gone.slot, Value::UNDEFINED);
        if gone.attributes.is_accessor() {
            target.set_slot(gone.slot + 1, Value::UNDEFINED);
        }
        Some(true)
    }

    /// Notes that an object's layout is about to change, so learned sites look again.
    ///
    /// Only objects something inherits from matter.
    pub(crate) fn watch(&mut self, object: ObjectId) {
        if self.objects.get(object).watched()
            || object == self.realm.global && self.realm.exotic_global
        {
            return;
        }
        self.unpristine(object);
        let old = self.objects.get(object).shape;
        let own = self.shapes.fresh_unique(old);
        let target = self.objects.get_mut(object);
        target.shape = own;
        target.set_watched(true);
        self.objects.own(object);
        self.watches.with(|watches| watches.watch(object.raw()));
        // The realm's record of `RegExp.prototype`'s layout moves with it.
        if self.realm.regexp_prototype == object && self.realm.regexp_prototype_shape == old {
            self.realm.regexp_prototype_shape = own;
        }
        // Another realm's inherits from that realm's `Object.prototype`, which inherits from
        // nothing. Only such an object is looked for in every realm, which a realm's bootstrap,
        // watching hundreds, paid for once per realm alive.
        let proto = self.ordinary_prototype_of(object);
        if proto.is_none()
            || proto == self.realm.object_prototype
            || self.ordinary_prototype_of(proto).is_some()
        {
            return;
        }
        for &at in self.live_realms.iter() {
            if let Some(realm) = self.realms[at as usize].as_mut()
                && realm.regexp_prototype == object
                && realm.regexp_prototype_shape == old
            {
                realm.regexp_prototype_shape = own;
            }
        }
    }

    /// Watches namespaces given their first value since the last compile.
    pub(crate) fn watch_initialized(&mut self) {
        let mut pending: Vec<(ObjectId, u32)> = self
            .watches
            .with(crate::heap::watch::Watches::take_initialized)
            .into_iter()
            .map(|(object, slot)| (ObjectId::from_raw(object), slot))
            .collect();
        // A script's `const`s and `let`s given their first value are watched too.
        let mut waiting = Vec::new();
        for (scope, slot) in self
            .watches
            .with(crate::heap::watch::Watches::take_lexicals)
        {
            let Some(held) = self.scopes.try_get(ScopeId::from_raw(scope)) else {
                continue;
            };
            let Some(&value) = held.values.get(slot as usize) else {
                continue;
            };
            if value.is_empty() {
                waiting.push((scope, slot));
                continue;
            }
            // A plain object only. A script's class is no namespace here, since watching its
            // constructor's own layout costs too much.
            if let Some(namespace) = self.namespace_like(value)
                && matches!(
                    *self.objects.get(namespace).data(),
                    ObjectData::Ordinary { .. }
                )
            {
                self.watch(namespace);
                let count = self.objects.get(namespace).slots().len() as u32;
                pending.extend((0..count).map(|slot| (namespace, slot)));
            }
        }
        if !waiting.is_empty() {
            self.watches.with(|watches| watches.keep_lexicals(waiting));
        }
        let mut depth = 0;
        // Each holder's values counted by lineage, once a call, for `in_a_table`.
        let mut tables = rustc_hash::FxHashMap::default();
        while !pending.is_empty() && depth < 4 {
            let mut next = Vec::new();
            for (holder, slot) in pending {
                let Some(held) = self.objects.try_get(holder) else {
                    continue;
                };
                if !held.watched()
                    || !self
                        .watches
                        .with(|watches| watches.constant(holder.raw(), slot))
                {
                    continue;
                }
                let value = held.slot(slot);
                let Some(namespace) = self.namespace_like(value) else {
                    continue;
                };
                if self.in_a_table(holder, namespace, &mut tables) {
                    continue;
                }
                self.watch(namespace);
                // Its own namespaces, made with it by a literal.
                let count = self.objects.get(namespace).slots().len() as u32;
                next.extend((0..count).map(|slot| (namespace, slot)));
            }
            pending = next;
            depth += 1;
        }
    }

    /// Whether a namespace's plain object is one record of a table, not a namespace.
    ///
    /// Such records share a layout, so they are not watched.
    fn in_a_table(
        &self,
        holder: ObjectId,
        value: ObjectId,
        tables: &mut rustc_hash::FxHashMap<
            ObjectId,
            rustc_hash::FxHashMap<crate::heap::shape::Lineage, u32>,
        >,
    ) -> bool {
        if holder == self.realm.global
            || !matches!(*self.objects.get(value).data(), ObjectData::Ordinary { .. })
        {
            return false;
        }
        let held = self.objects.get(holder);
        if held.slots().len() > crate::heap::shape::DICTIONARY_THRESHOLD as usize {
            return true;
        }
        let counts = tables.entry(holder).or_insert_with(|| {
            let mut counts = rustc_hash::FxHashMap::default();
            for at in 0..held.slots().len() as u32 {
                let slot = held.slot(at);
                if !slot.is_object() {
                    continue;
                }
                let object = self.objects.get(ObjectId::from_raw(slot.as_handle()));
                if matches!(*object.data(), ObjectData::Ordinary { .. }) {
                    *counts.entry(self.shapes.lineage(object.shape)).or_insert(0) += 1;
                }
            }
            counts
        });
        let lineage = self.shapes.lineage(self.objects.get(value).shape);
        counts.get(&lineage).is_some_and(|&count| count > 1)
    }

    /// The object a value is, where it is a namespace a program hangs constants on.
    ///
    /// A function with only the usual properties is a method, not a namespace.
    fn namespace_like(&self, value: Value) -> Option<ObjectId> {
        if !value.is_object() {
            return None;
        }
        let id = ObjectId::from_raw(value.as_handle());
        let held = self.objects.try_get(id)?;
        // A dictionary is a map, which nothing may take for constants.
        if held.watched() || self.shapes.is_dictionary(held.shape) {
            return None;
        }
        let layout = self.shapes.get(held.shape);
        match *held.data() {
            ObjectData::Function { .. } => {
                let keys = &self.realm.keys;
                let own = self.shapes.properties_of(held.shape);
                own.iter()
                    .any(|&(key, _)| {
                        key != keys.length && key != keys.name && key != keys.prototype
                    })
                    .then_some(id)
            }
            ObjectData::Ordinary { .. } if layout.proto == self.realm.object_prototype => Some(id),
            _ => None,
        }
    }

    /// Whether a store cache may write this object's slot in place.
    ///
    /// Not a watched slot compiled code may hold as a constant, nor an addition to a watched
    /// object.
    pub(crate) fn store_cacheable(&self, object: ObjectId, slot: Option<u32>) -> bool {
        if !self.objects.get(object).watched() {
            return true;
        }
        slot.is_some_and(|slot| {
            !self
                .watches
                .with(|watches| watches.constant(object.raw(), slot))
        })
    }

    /// A watched object's slots were renumbered, so none is a constant any more.
    fn watched_reshape(&self, object: ObjectId) {
        let held = self.objects.get(object);
        if held.watched() {
            let slots = held.slots().len() as u32;
            self.watches
                .with(|watches| watches.reshaped(object.raw(), 0..slots));
        }
    }

    #[inline(always)]
    pub(crate) fn note_reshape(&mut self, object: ObjectId) {
        if self.objects.get(object).prototype() {
            self.reshaped_prototype(object);
        }
    }

    /// The rest of [`Engine::note_reshape`] for a prototype, out of line.
    #[inline(never)]
    pub(crate) fn reshaped_prototype(&mut self, object: ObjectId) {
        // The count the shared table's answers and the interpreter's lines are checked against.
        self.protos = self.protos.wrapping_add(1);
        self.jit.note_protos(self.protos);
        // And what compiled code assumed of this prototype alone.
        self.watches
            .with(|watches| watches.layout_changed(object.raw()));
    }

    /// Adds a data property by shape transition to an object known to lack it.
    ///
    /// Only for an ordinary object with no such key.
    pub(crate) fn define_on_new(&mut self, object: ObjectId, key: PropertyKey, property: Property) {
        self.note_reshape(object);
        let shape = self.dictionary_for(object);
        let next = self.add_field(shape, key, property.attributes, property.value);
        let (slot, count) = {
            let named = self.shapes.get(next);
            (named.location.slot as usize, named.slot_count as usize)
        };
        let target = self.objects.get_mut(object);
        target.shape = next;
        if target.slots().len() < count {
            target
                .slots_mut()
                .resize(self.shapes.room_after(next, count), Value::UNDEFINED);
        }
        target.slots_mut()[slot] = property.value;
    }

    pub(crate) fn define_named(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> bool {
        self.unpristine(object);
        let shape = self.objects.get(object).shape;
        if let Some(location) = self.shapes.lookup(shape, key) {
            // The property is already there. Replacing a data property with an accessor, or the
            // other way round, changes how many slots it needs, so the shape changes too.
            if location.attributes == property.attributes {
                // The layout stays, but a replaced prototype getter still moves the generation.
                if property.is_accessor() {
                    self.note_reshape(object);
                }
                self.write_field(object, key, location.slot, property.value);
                if property.is_accessor() {
                    self.objects
                        .get_mut(object)
                        .set_slot(location.slot + 1, property.setter);
                }
                return true;
            }
            self.note_reshape(object);
            let (changed, kept) = self
                .shapes
                .change_attributes(shape, key, property.attributes);
            // Only becoming or ceasing to be an accessor moves the slots after it.
            if kept && location.attributes.is_accessor() == property.attributes.is_accessor() {
                self.objects.get_mut(object).shape = changed;
                self.write_field(object, key, location.slot, property.value);
                if property.is_accessor() {
                    self.objects
                        .get_mut(object)
                        .set_slot(location.slot + 1, property.setter);
                }
                return true;
            }
            self.watched_reshape(object);
            let values = self.reorder_slots(object, shape, changed, key, property);
            let target = self.objects.get_mut(object);
            target.shape = changed;
            target.slots_mut().assign(&values);
            return true;
        }

        self.note_reshape(object);
        self.add_named(object, key, property);
        true
    }

    /// Adds `key` to `object`, which lacks it, its caller noting any prototype change.
    pub(crate) fn add_named(&mut self, object: ObjectId, key: PropertyKey, property: Property) {
        let shape = self.dictionary_for(object);
        let wanted = self.slot_of_default(object, shape, key, property);
        let next = self.add_field_at(shape, key, property.attributes, property.value, wanted);
        let location = self.shapes.get(next).location;
        let slot_count = self.shapes.get(next).slot_count;
        let target = self.objects.get_mut(object);
        target.shape = next;
        if target.slots().len() < slot_count as usize {
            target
                .slots_mut()
                .resize(slot_count as usize, Value::UNDEFINED);
        }
        target.slots_mut()[location.slot as usize] = property.value;
        if property.is_accessor() {
            target.slots_mut()[location.slot as usize + 1] = property.setter;
        }
        if target.watched() {
            self.watches
                .with(|watches| watches.added(object.raw(), location.slot));
        }
    }

    /// The slot a field shadowing a prototype default is asked to take.
    fn slot_of_default(
        &self,
        object: ObjectId,
        shape: crate::heap::shape::ShapeId,
        key: PropertyKey,
        property: Property,
    ) -> Option<u32> {
        /// As many of a prototype's defaults as a slot is kept for.
        const DEFAULTS: usize = 3;
        if property.attributes != Attributes::DEFAULT || !matches!(key, PropertyKey::Name(_)) {
            return None;
        }
        let held = self.shapes.get(shape);
        if held.unique() || held.proto.is_none() || held.proto == self.realm.object_prototype {
            return None;
        }
        if self
            .shapes
            .transition(shape, key, property.attributes)
            .is_some()
        {
            return None;
        }
        if !matches!(*self.objects.get(object).data(), ObjectData::Ordinary { class, .. } if class == crate::host::class::HostClass::NONE)
        {
            return None;
        }
        let prototype = self.objects.try_get(held.proto)?;
        // The prototype asked for the one name first, a class's prototype is its methods, and
        // walking them all for every new edge of every instance was 6% of a startup's instructions.
        self.shapes.lookup(prototype.shape, key)?;
        let is_default = |name: PropertyKey, location: crate::heap::shape::Location| {
            matches!(name, PropertyKey::Name(_))
                && location.attributes.is_direct_data()
                && location.attributes.is_writable()
                && !self.is_callable(prototype.slot(location.slot))
        };
        let defaults: smallvec::SmallVec<[PropertyKey; DEFAULTS]> = self
            .shapes
            .properties_of(prototype.shape)
            .into_iter()
            .filter(|&(name, location)| is_default(name, location))
            .map(|(name, _)| name)
            .take(DEFAULTS)
            .collect();
        let at = defaults.iter().position(|&name| name == key)? as u32;
        let from_one_it_has = defaults.iter().enumerate().find_map(|(index, &name)| {
            (self.shapes.lookup(shape, name)?.slot + at).checked_sub(index as u32)
        });
        let slot = from_one_it_has.unwrap_or(held.slot_count + at);
        (slot < u32::from(held.capacity.slots())).then_some(slot)
    }

    /// Rebuilds an object's slot run for a new shape, keeping every other property's value.
    fn reorder_slots(
        &self,
        object: ObjectId,
        old_shape: crate::heap::shape::ShapeId,
        new_shape: crate::heap::shape::ShapeId,
        changed_key: PropertyKey,
        changed: Property,
    ) -> Vec<Value> {
        let properties = self.shapes.properties_of(new_shape);
        let slot_count = self.shapes.get(new_shape).slot_count as usize;
        let mut values = vec![Value::UNDEFINED; slot_count];
        for (key, location) in properties {
            let (value, setter) = if key == changed_key {
                (changed.value, changed.setter)
            } else {
                let old = self
                    .shapes
                    .lookup(old_shape, key)
                    .expect("the property was there before");
                let target = self.objects.get(object);
                (target.slot(old.slot), target.slot(old.slot + 1))
            };
            values[location.slot as usize] = value;
            if location.attributes.is_accessor() {
                values[location.slot as usize + 1] = setter;
            }
        }
        values
    }

    /// Whether a definition is allowed to go ahead.
    ///
    /// A missing property needs an extensible object, a present one a configurable property.
    fn can_define(&mut self, object: ObjectId, key: PropertyKey, property: Property) -> bool {
        let Some(current) = self.ordinary_own_property(object, key) else {
            return self.objects.get(object).extensible();
        };
        if current.attributes.is_configurable() {
            return true;
        }
        if property.attributes.is_configurable()
            || property.attributes.is_enumerable() != current.attributes.is_enumerable()
            || property.is_accessor() != current.is_accessor()
        {
            return false;
        }
        if current.is_accessor() {
            return self.same_value(property.value, current.value)
                && self.same_value(property.setter, current.setter);
        }
        if current.attributes.is_writable() {
            return true;
        }
        !property.attributes.is_writable() && self.same_value(property.value, current.value)
    }

    /// An indexed `CreateDataProperty` on an intrinsic array still private to its loop.
    ///
    /// The caller owns the proof of extensibility, writable length and default attributes.
    pub(crate) fn define_private_array_element(
        &mut self,
        object: ObjectId,
        index: u32,
        value: Value,
    ) -> JsResult<()> {
        debug_assert!(
            self.objects.get(object).data().is_array(),
            "only arrays reach the array path"
        );
        debug_assert!(index <= PropertyKey::MAX_INDEX, "the key is an array index");
        let defined =
            self.define_element(object, index, Property::data(value, Attributes::DEFAULT))?;
        debug_assert!(
            defined,
            "default data storage cannot refuse a private array element"
        );
        self.grow_array_length(object, index);
        Ok(())
    }

    /// Defines an indexed property, keeping the dense representation when it can.
    fn define_element(
        &mut self,
        object: ObjectId,
        index: u32,
        property: Property,
    ) -> JsResult<bool> {
        // The one place an indexed property comes into being.
        self.note_indexed_on(object);
        let dense_ok = !property.is_accessor() && property.attributes == Attributes::DEFAULT;
        let target = self.objects.get_mut(object);
        if dense_ok && target.dense_define(index, property.value) {
            return Ok(true);
        }
        // A run goes into the map whole, room the budget must have before it is spent.
        let moving = target.dense_len();
        if moving != usize::MAX {
            self.make_room_for(moving.saturating_mul(SPARSE_ELEMENT_BYTES))?;
        }
        let target = self.objects.get_mut(object);
        target.make_elements_sparse();
        let Some(map) = target.writable().sparse_mut() else {
            unreachable!("just made sparse");
        };
        let element = SparseElement {
            value: property.value,
            setter: property.setter,
            attributes: property.attributes,
        };
        let fresh = map.insert(index, element).is_none();
        // A sparse element counts against the heap budget the collector cannot see.
        if fresh {
            self.note_bytes(SPARSE_ELEMENT_BYTES)?;
            // A map filled until a run is as cheap becomes a run again.
            let target = self.objects.get_mut(object);
            let length = match *target.data() {
                ObjectData::Array { length } => Some(length.max(index + 1)),
                ObjectData::Ordinary { .. } => None,
                _ => return Ok(true),
            };
            target.densify(length);
        }
        Ok(true)
    }

    /// Widens an array's `length` to cover an index that was just written.
    fn grow_array_length(&mut self, object: ObjectId, index: u32) {
        if let ObjectData::Array { length } = self.objects.get_mut(object).data_mut()
            && index >= *length
        {
            *length = index + 1;
        }
    }

    /// Assigning to an array's `length`, deleting every element past it.
    ///
    /// Also how `length` becomes non-writable, a hidden own property only then.
    fn set_array_length(&mut self, object: ObjectId, property: Property) -> JsResult<bool> {
        if property.is_accessor() {
            return Ok(false);
        }
        // `ArraySetLength` coerces before it asks anything else, so a length that is not a whole
        // number below `2 ** 32` is a `RangeError` however the rest of the descriptor reads.
        let requested = self.to_uint32(property.value)?;
        let as_number = self.to_number(property.value)?;
        // `arr.length = "3"` is 3. `arr.length = 3.5` and `arr.length = -1` are `RangeError`s,
        // because the value has to survive the round trip through `ToUint32`.
        if f64::from(requested) != as_number {
            return self.throw_range_error(Message::InvalidArrayLength, &[]);
        }
        // `length` is never configurable and never enumerable, so a descriptor asking for either is
        // refused, which `Object.defineProperty` turns into a `TypeError`.
        if property.attributes.is_configurable() || property.attributes.is_enumerable() {
            return Ok(false);
        }
        let was_writable = self.array_length_attributes(object).is_writable();
        if !was_writable {
            // Frozen, the value may be restated but not changed, and it cannot be unfrozen.
            let current = match *self.objects.get(object).data() {
                ObjectData::Array { length } => length,
                _ => 0,
            };
            return Ok(!property.attributes.is_writable() && requested == current);
        }
        if !property.attributes.is_writable() {
            let marker = self.non_writable_length_key();
            let hidden = Property::data(Value::TRUE, Attributes::NONE);
            self.define_named(object, marker, hidden);
        }
        // Shortening deletes from the top, stopping at a non-configurable element.
        let current = match *self.objects.get(object).data() {
            ObjectData::Array { length } => length,
            _ => 0,
        };
        let mut reached = requested;
        // A run's elements are cut, since each is plain and configurable.
        if requested < current
            && let ElementsRef::Sparse(map) = self.objects.get(object).elements.view()
        {
            // Only elements actually there are deleted.
            let mut above: Vec<u32> = map
                .keys()
                .copied()
                .filter(|&index| index >= requested)
                .collect();
            above.sort_unstable();
            for index in above.into_iter().rev() {
                if !self.ordinary_delete_property(object, PropertyKey::Index(index)) {
                    reached = index + 1;
                    break;
                }
            }
        }
        // A run the budget holds, the length alone is no storage ([`Engine::new_array_of_length`]).
        let fits = (reached as usize).saturating_mul(size_of::<Value>()) <= self.memory_budget();
        let target = self.objects.get_mut(object);
        // A longer `length` adds no elements, but it says how big the array is going to be, and the
        // run is made that big, holes, which no program can tell from nothing there.
        if reached > current && fits {
            target.presize(reached);
        }
        target.dense_truncate(reached as usize);
        if let Some(map) = target.writable().sparse_mut() {
            map.retain(|&index, _| index < reached);
        }
        if let ObjectData::Array { length } = target.data_mut() {
            *length = reached;
        }
        Ok(reached == requested)
    }

    /// `[[Delete]]`. Returns whether the property is gone, which it is if it was never there.
    pub(crate) fn ordinary_delete_property(&mut self, object: ObjectId, key: PropertyKey) -> bool {
        // An element that is there cannot be deleted. One that is not was never there, and deleting
        // nothing succeeds.
        if let Some(view) = self.typed_array_of(object)
            && let Some(index) = self.canonical_index(key)
        {
            return index.is_none_or(|index| index >= self.view_length(view));
        }
        // A waiting name goes unmade, as V8 drops a lazy data property, so deleting a global
        // nobody read loads nothing. A watched evaluation makes it first, for its watch to see.
        if matches!(key, PropertyKey::Name(_))
            && self.effects.is_none()
            && self.lazy_name(object, key)
            && let Some(deleted) = self.lazies.drop_waiting(object, key)
        {
            return deleted;
        }
        let Some(property) = self.ordinary_own_property(object, key) else {
            return true;
        };
        if !property.attributes.is_configurable() {
            return false;
        }
        // Deleting an element of a mapped `arguments` parts it from its parameter, what the
        // parameter holds afterwards is its own business.
        self.unmap_argument(object, key);
        match key {
            PropertyKey::Index(index) => {
                let target = self.objects.get_mut(object);
                // A hole, not a shorter array, `delete a[0]` leaves `a.length` alone.
                target.dense_delete(index as usize);
                if let Some(map) = target.writable().sparse_mut() {
                    map.remove(&index);
                }
            }
            PropertyKey::Name(_) | PropertyKey::Symbol(_) | PropertyKey::Private(_) => {
                if matches!(key, PropertyKey::Name(_)) && self.has_lazy(object) {
                    self.lazy_owner_deletes(object, key);
                }
                self.note_reshape(object);
                let shape = self.dictionary_for(object);
                // Every way but the last property's and an unlearned dictionary's makes a layout,
                // which only a major frees.
                let dictionary = self.shapes.is_dictionary(shape);
                if !dictionary {
                    self.note_layout();
                }
                // The last property added, the layout before it, or the key out of the object's
                // table, built at once where it had none, and nothing else moved.
                if let Some((reduced, gone)) = self
                    .shapes
                    .remove_last(shape, key)
                    .or_else(|| self.shapes.remove_in_place(shape, key))
                    .or_else(|| self.shapes.remove_to_own(shape, key))
                {
                    if self.objects.get(object).watched() {
                        let width = if gone.attributes.is_accessor() { 2 } else { 1 };
                        self.watches.with(|watches| {
                            watches.reshaped(object.raw(), gone.slot..gone.slot + width);
                        });
                    }
                    if dictionary && reduced != shape {
                        self.note_layout();
                    }
                    let target = self.objects.get_mut(object);
                    target.shape = reduced;
                    target.set_slot(gone.slot, Value::UNDEFINED);
                    if gone.attributes.is_accessor() {
                        target.set_slot(gone.slot + 1, Value::UNDEFINED);
                    }
                    return true;
                }
                // The layout the last object of this one took when it lost the key, made again
                // only where none was. A watched object's slots are renumbered for its watchers.
                if !self.objects.get(object).watched()
                    && let Some(removal) = self.shapes.removal(shape, key)
                {
                    self.take_removal(object, &removal);
                    return true;
                }
                let reduced = self.shapes.remove(shape, key);
                self.move_slots(object, shape, reduced);
            }
        }
        true
    }

    /// Gives `object` the layout a delete of the same key made before ([`Shapes::removal`]), each
    /// value kept moved to its slot there.
    ///
    /// [`Shapes::removal`]: crate::heap::shape::Shapes::removal
    fn take_removal(&mut self, object: ObjectId, removal: &crate::heap::shape::Removal) {
        let target = self.objects.get_mut(object);
        let mut values: smallvec::SmallVec<[Value; 16]> =
            smallvec::smallvec![Value::UNDEFINED; removal.slots as usize];
        for kept in &removal.kept {
            values[kept.to as usize] = target.slot(kept.from);
        }
        target.shape = removal.reduced;
        target.slots_mut().assign(&values);
    }

    /// Gives `object` the rebuilt layout, moving each value to its new slot.
    fn move_slots(
        &mut self,
        object: ObjectId,
        shape: crate::heap::shape::ShapeId,
        rebuilt: crate::heap::shape::ShapeId,
    ) {
        let properties = self.shapes.properties_of(rebuilt);
        let slot_count = self.shapes.get(rebuilt).slot_count as usize;
        let mut values = vec![Value::UNDEFINED; slot_count];
        let mut moves = Vec::new();
        for (existing, location) in properties {
            let old = self.shapes.lookup(shape, existing).expect("still there");
            let target = self.objects.get(object);
            values[location.slot as usize] = target.slot(old.slot);
            moves.push((old.slot, location.slot));
            if location.attributes.is_accessor() {
                values[location.slot as usize + 1] = target.slot(old.slot + 1);
                moves.push((old.slot + 1, location.slot + 1));
            }
        }
        if self.objects.get(object).watched() {
            self.watches
                .with(|watches| watches.renumbered(object.raw(), &moves));
        }
        let target = self.objects.get_mut(object);
        target.shape = rebuilt;
        target.slots_mut().assign(&values);
    }

    /// The unchecked half of [`Api::ordinary_prototype_of`](crate::Api::ordinary_prototype_of).
    #[inline]
    #[must_use]
    pub(crate) fn ordinary_prototype_of(&self, object: ObjectId) -> ObjectId {
        let shape = self.objects.get(object).shape;
        self.shapes.get(shape).proto
    }

    /// `[[SetPrototypeOf]]`. Refuses to make a cycle, and refuses on a non-extensible object.
    pub(crate) fn ordinary_set_prototype_of(&mut self, object: ObjectId, proto: ObjectId) -> bool {
        let current = self.ordinary_prototype_of(object);
        if current == proto {
            return true;
        }
        // `%Object.prototype%` is an immutable prototype exotic object, it has none, and it cannot
        // be given one. There is one per realm, and every one of them refuses, looked for only for
        // an object that inherits from nothing.
        if current.is_none()
            && (object == self.realm.object_prototype
                || self
                    .other_realms()
                    .any(|realm| realm.object_prototype == object))
        {
            return false;
        }
        if !self.objects.get(object).extensible() {
            return false;
        }
        // Walking the new chain is what stops `a.__proto__ = b; b.__proto__ = a` from making an
        // infinite prototype chain that every later lookup would hang on.
        let mut at = proto;
        while at.is_some() {
            if at == object {
                return false;
            }
            at = self.ordinary_prototype_of(at);
        }
        self.reparent(object, proto);
        true
    }

    /// `[[SetPrototypeOf]]` on an ordinary object no program has reached yet, a class's
    /// constructor or an object literal still being built.
    ///
    /// No chain can hold such an object, so the walk for a cycle is left out.
    pub(crate) fn set_unreached_prototype(&mut self, object: ObjectId, proto: ObjectId) {
        if self.ordinary_prototype_of(object) != proto {
            debug_assert!(
                self.objects.get(object).extensible(),
                "an object no program has reached is extensible"
            );
            self.reparent(object, proto);
        }
    }

    /// Gives an object a prototype the caller has checked it may have.
    fn reparent(&mut self, object: ObjectId, proto: ObjectId) {
        // A standard prototype given a new prototype loses the holes-mean-undefined protector.
        self.note_indexed_on(object);
        let shape = self.objects.get(object).shape;
        let (moved, kept) = self.shapes.with_proto(shape, proto);
        // The rebuilt layout packs the slots deletions left, the values moving with them.
        if kept {
            self.objects.get_mut(object).shape = moved;
        } else {
            self.move_slots(object, shape, moved);
        }
        // The counter moves only where something inherits from this object.
        self.note_reshape(object);
        // Noted and watched as a prototype ([`Engine::note_prototype`]).
        self.note_prototype(proto);
    }

    /// The unchecked half of [`Api::ordinary_own_keys`](crate::Api::ordinary_own_keys).
    pub(crate) fn ordinary_own_keys(&self, object: ObjectId) -> Vec<PropertyKey> {
        // A typed array's indices come from its length rather than from any storage, and they come
        // first, before whatever ordinary properties it has been given.
        if let Some(view) = self.typed_array_of(object) {
            let length = self.view_length(view);
            let mut keys: Vec<PropertyKey> = (0..length as u32).map(PropertyKey::Index).collect();
            let shape = self.objects.get(object).shape;
            let properties = self.shapes.properties_of(shape);
            for (key, _) in &properties {
                if matches!(key, PropertyKey::Name(_)) {
                    keys.push(*key);
                }
            }
            for (key, _) in &properties {
                if key.is_symbol() && !self.hidden_symbol(*key) {
                    keys.push(*key);
                }
            }
            return keys;
        }
        let mut indices: Vec<u32> = self.objects.get(object).elements.indices();
        // A string object's characters are own properties too, and they come first.
        if let ObjectData::Primitive(value) = *self.objects.get(object).data()
            && value.is_string()
        {
            let len = self
                .strings
                .len_of(crate::heap::string::StringId::from_raw(value.as_handle()));
            let mut all: Vec<u32> = (0..len).collect();
            all.extend(indices.iter().copied().filter(|&index| index >= len));
            indices = all;
        }
        indices.sort_unstable();
        indices.dedup();

        let mut keys: Vec<PropertyKey> = indices.into_iter().map(PropertyKey::Index).collect();
        self.own_names_into(object, &mut keys);
        keys
    }

    /// The names and symbols of [`Self::ordinary_own_keys`], without its indices, `length` first
    /// where it is an own property.
    ///
    /// For a host writing an array's elements from their storage, its named keys alone.
    pub(crate) fn ordinary_own_names(&self, object: ObjectId) -> Vec<PropertyKey> {
        let mut keys = Vec::new();
        if self.typed_array_of(object).is_some() {
            let shape = self.objects.get(object).shape;
            let properties = self.shapes.properties_of(shape);
            for (key, _) in &properties {
                if matches!(key, PropertyKey::Name(_)) {
                    keys.push(*key);
                }
            }
            for (key, _) in &properties {
                if key.is_symbol() && !self.hidden_symbol(*key) {
                    keys.push(*key);
                }
            }
            return keys;
        }
        self.own_names_into(object, &mut keys);
        keys
    }

    /// [`Self::ordinary_own_keys`]'s keys after the indices, onto `keys`.
    #[inline(always)]
    fn own_names_into(&self, object: ObjectId, keys: &mut Vec<PropertyKey>) {
        let shape = self.objects.get(object).shape;
        let properties = self.shapes.properties_of(shape);
        // `length` comes first among an array's or string wrapper's keys.
        let exotic_length = match *self.objects.get(object).data() {
            ObjectData::Array { .. } => true,
            ObjectData::Primitive(value) => value.is_string(),
            _ => false,
        };
        if exotic_length {
            let key = self.length_key();
            keys.push(key);
        }
        let marker = self.non_writable_length_key();
        let names = properties
            .iter()
            .map(|&(key, _)| key)
            .filter(|&key| matches!(key, PropertyKey::Name(_)) && key != marker);
        // Names waiting to be made are listed without being made.
        if self.has_lazy(object) {
            self.lazies.list(object, names, keys);
        } else {
            keys.extend(names);
        }
        // A sloppy function's legacy `caller` and `arguments` are own properties without being
        // stored, so they have to be put back here rather than found.
        for key in [self.realm.keys.caller, self.realm.keys.arguments] {
            if self.legacy_accessor(object, key).is_some() {
                keys.push(key);
            }
        }
        for (key, _) in &properties {
            if matches!(key, PropertyKey::Symbol(_)) && !self.hidden_symbol(*key) {
                keys.push(*key);
            }
        }
    }

    /// Whether a key is one a host asked to keep out of every enumeration, a private symbol.
    ///
    /// V8 looks one up on the object alone and asks no proxy of it, so a mark on a prototype is
    /// not inherited and a program's trap never learns the symbol. [`Engine::get_property`],
    /// [`Engine::has_property`], [`Engine::set_property`] and the proxy's internal methods answer
    /// for it themselves, and the shared table never learns it.
    pub(crate) fn hidden_symbol(&self, key: PropertyKey) -> bool {
        match key {
            PropertyKey::Symbol(id) => self.symbols.get(id).private,
            _ => false,
        }
    }

    /// The unchecked half of [`Api::define_builtin`](crate::Api::define_builtin).
    pub(crate) fn define_builtin(&mut self, object: ObjectId, key: PropertyKey, value: Value) {
        let property = Property::data(value, Attributes::BUILTIN);
        let defined = self.ordinary_define_own_property(object, key, property);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
    }

    /// Defines a property on an object the engine made, which nothing can make refuse it.
    pub(crate) fn define_known(&mut self, object: ObjectId, key: PropertyKey, property: Property) {
        let defined = self.define_own_property(object, key, property);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
    }

    /// Defines writable, configurable and enumerable data, as an assignment would.
    ///
    /// Unlike [`Api::define_builtin`], whose methods are hidden from enumeration.
    ///
    /// [`Api::define_builtin`]: crate::Api::define_builtin
    pub fn define_data(&mut self, object: ObjectId, key: PropertyKey, value: Value) {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        // A name on an ordinary object is defined in place, as `CreateDataProperty` on one is,
        // which a host making records with fields of their own does for every field.
        if matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && self.defines_plainly(object)
        {
            self.define_plain_data(object, key, value);
            return;
        }
        let property = Property::data(value, Attributes::DEFAULT);
        let defined = self.ordinary_define_own_property(object, key, property);
        debug_assert!(
            matches!(defined, Ok(true)),
            "the engine's own object takes every property"
        );
    }

    /// Adds a data property the object does not have, `false` where it has one by that key.
    ///
    /// `CreateDataProperty` refusing a key it met before, as V8's deserializer reads each key.
    ///
    /// # Errors
    /// Whatever a proxy's trap or a host exotic object throws.
    pub fn add_data_property(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> JsResult<bool> {
        self.door_object(object);
        self.door_key(key);
        self.door(value);
        if matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            && self.defines_plainly(object)
        {
            let shape = self.objects.get(object).shape;
            if self.shapes.lookup(shape, key).is_some() {
                return Ok(false);
            }
            let property = Property::data(value, Attributes::DEFAULT);
            return Ok(self.define_named(object, key, property));
        }
        if let PropertyKey::Index(index) = key
            && let Some(free) = self.free_element(object, index)
        {
            if !free {
                return Ok(false);
            }
            self.unpristine(object);
            let property = Property::data(value, Attributes::DEFAULT);
            return self.define_element(object, index, property);
        }
        if self.get_own_property(object, key)?.is_some() {
            return Ok(false);
        }
        self.create_data_property(object, key, value)
    }

    /// Whether an extensible array's run has a hole at `index`, below its length.
    ///
    /// `None` where it is no such array or its elements are a map, for the general path to answer.
    fn free_element(&self, object: ObjectId, index: u32) -> Option<bool> {
        let held = self.objects.get(object);
        let ObjectData::Array { length } = *held.data() else {
            return None;
        };
        if index >= length || !held.extensible() || held.lazy() {
            return None;
        }
        let at = index as usize;
        match held.elements.view() {
            ElementsRef::None => Some(true),
            ElementsRef::Dense(values) => Some(values.get(at).is_none_or(|value| value.is_empty())),
            ElementsRef::Doubles(words) => Some(
                words
                    .get(at)
                    .is_none_or(|&word| word == crate::heap::object::HOLE_NAN),
            ),
            ElementsRef::Sparse(_) => None,
        }
    }

    /// Reads a property descriptor object, keeping absent fields absent.
    #[expect(
        clippy::wrong_self_convention,
        reason = "the specification's conversions by their names, `ToNumber` is `to_number`, on the engine, which a conversion that calls into the program needs whole"
    )]
    pub(crate) fn to_descriptor(&mut self, descriptor: Value) -> JsResult<Descriptor> {
        if !descriptor.is_object() {
            let shown = self.describe(descriptor);
            return self.throw_type_error(Message::PropertyDescObject, &[&shown]);
        }
        // Field getters can call JavaScript. Keep the source and the values gathered from it
        // alive until the native operation has finished using the resulting descriptor.
        self.root(descriptor);
        let object = ObjectId::from_raw(descriptor.as_handle());

        // Each field is asked for once, in the specification's order.
        let read = |engine: &mut Engine, key: PropertyKey| -> JsResult<Option<Value>> {
            if !engine.has_property(object, key)? {
                return Ok(None);
            }
            Ok(Some(engine.get(object, key)?))
        };
        let flag = |engine: &mut Engine, key: PropertyKey| -> JsResult<Option<bool>> {
            Ok(read(engine, key)?.map(|value| engine.to_boolean(value)))
        };
        let accessor =
            |engine: &mut Engine, key: PropertyKey, getter: bool| -> JsResult<Option<Value>> {
                let half = read(engine, key)?;
                if let Some(function) = half {
                    if !function.is_undefined() && !engine.is_callable(function) {
                        let message = if getter {
                            Message::ObjectGetterCallable
                        } else {
                            Message::ObjectSetterCallable
                        };
                        let shown = engine.describe(function);
                        return engine.throw_type_error(message, &[&shown]);
                    }
                    engine.root(function);
                }
                Ok(half)
            };

        // The names are the ones the realm interned once, five hashes of text a call were more than
        // a quarter of `Object.defineProperty` of a data property.
        let keys = self.realm.keys;
        let enumerable = flag(self, keys.enumerable)?;
        let configurable = flag(self, keys.configurable)?;
        let value = read(self, keys.value)?;
        if let Some(value) = value {
            self.root(value);
        }
        let writable = flag(self, keys.writable)?;
        // An invalid getter ends conversion before even asking whether a setter exists.
        let get = accessor(self, keys.get, true)?;
        let set = accessor(self, keys.set, false)?;

        if (get.is_some() || set.is_some()) && (value.is_some() || writable.is_some()) {
            let shown = self.describe(descriptor);
            return self.throw_type_error(Message::ValueAndAccessor, &[&shown]);
        }
        Ok(Descriptor {
            value,
            get,
            set,
            writable,
            enumerable,
            configurable,
        })
    }

    /// `FromPropertyDescriptor` for a partial descriptor, absent fields left absent.
    pub(crate) fn partial_descriptor_object(&mut self, descriptor: &Descriptor) -> Value {
        let object = self.new_ordinary_object();
        let put = |engine: &mut Engine, name: &str, value: Value| {
            let key = engine.key(name);
            let defined = engine.ordinary_define_own_property(
                object,
                key,
                Property::data(value, Attributes::DEFAULT),
            );
            debug_assert!(
                matches!(defined, Ok(true)),
                "the engine's own object takes every property"
            );
        };
        if let Some(value) = descriptor.value {
            put(self, "value", value);
        }
        if let Some(writable) = descriptor.writable {
            put(self, "writable", Value::bool(writable));
        }
        if let Some(get) = descriptor.get {
            put(self, "get", get);
        }
        if let Some(set) = descriptor.set {
            put(self, "set", set);
        }
        if let Some(enumerable) = descriptor.enumerable {
            put(self, "enumerable", Value::bool(enumerable));
        }
        if let Some(configurable) = descriptor.configurable {
            put(self, "configurable", Value::bool(configurable));
        }
        Value::object(object.raw())
    }

    /// Builds a property descriptor object, for a data property or an accessor.
    pub(crate) fn descriptor_object(&mut self, property: Property) -> Value {
        let accessor = property.is_accessor();
        let shape = self.descriptor_shape(accessor);
        let made = self.alloc_object(shape, ObjectData::ORDINARY);
        let (first, second) = if accessor {
            let get = if property.value.is_empty() {
                Value::UNDEFINED
            } else {
                property.value
            };
            let set = if property.setter.is_empty() {
                Value::UNDEFINED
            } else {
                property.setter
            };
            (get, set)
        } else {
            (
                property.value,
                Value::bool(property.attributes.is_writable()),
            )
        };
        let object = self.objects.get_mut(made);
        object.slots_mut()[0] = first;
        object.slots_mut()[1] = second;
        object.slots_mut()[2] = Value::bool(property.attributes.is_enumerable());
        object.slots_mut()[3] = Value::bool(property.attributes.is_configurable());
        Value::object(made.raw())
    }

    /// The layout of a property descriptor, built once and kept while used.
    fn descriptor_shape(&mut self, accessor: bool) -> crate::heap::shape::ShapeId {
        let known = if accessor {
            self.realm.accessor_descriptor_shape
        } else {
            self.realm.data_descriptor_shape
        };
        if known.is_some() {
            return known;
        }
        let root = self.root_shape(
            self.realm.object_prototype,
            crate::heap::object::capacity::exactly(4),
        );
        let keys = self.realm.keys;
        let names = if accessor {
            [keys.get, keys.set, keys.enumerable, keys.configurable]
        } else {
            [
                keys.value,
                keys.writable,
                keys.enumerable,
                keys.configurable,
            ]
        };
        let mut shape = root;
        for key in names {
            shape = self.add_any_field(shape, key, Attributes::DEFAULT);
        }
        if accessor {
            self.realm.accessor_descriptor_shape = shape;
        } else {
            self.realm.data_descriptor_shape = shape;
        }
        shape
    }
}

/// A property descriptor as a program writes one, every field optional.
#[derive(Clone, Copy, Debug, Default)]
pub struct Descriptor {
    /// `value`, if it was given.
    pub value: Option<Value>,
    /// `get`, if it was given.
    pub get: Option<Value>,
    /// `set`, if it was given.
    pub set: Option<Value>,
    /// `writable`, if it was given.
    pub writable: Option<bool>,
    /// `enumerable`, if it was given.
    pub enumerable: Option<bool>,
    /// `configurable`, if it was given.
    pub configurable: Option<bool>,
}

impl Descriptor {
    /// The descriptor that states exactly what a property is, with nothing left absent.
    #[must_use]
    pub(crate) fn from_property(property: &Property) -> Self {
        let attributes = property.attributes;
        if property.is_accessor() {
            let present = |value: Value| {
                Some(if value.is_empty() {
                    Value::UNDEFINED
                } else {
                    value
                })
            };
            return Self {
                get: present(property.value),
                set: present(property.setter),
                enumerable: Some(attributes.is_enumerable()),
                configurable: Some(attributes.is_configurable()),
                ..Self::default()
            };
        }
        Self {
            value: Some(property.value),
            writable: Some(attributes.is_writable()),
            enumerable: Some(attributes.is_enumerable()),
            configurable: Some(attributes.is_configurable()),
            ..Self::default()
        }
    }

    /// Whether it describes a getter/setter pair.
    #[must_use]
    pub const fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    /// Whether it describes a value.
    #[must_use]
    pub const fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }

    /// Whether it says nothing at all, `{}`.
    #[must_use]
    pub(crate) const fn is_generic(&self) -> bool {
        !self.is_accessor() && !self.is_data()
    }

    /// The property it becomes when nothing is there to merge with.
    #[must_use]
    pub(crate) fn to_property(self) -> Property {
        let attributes = Attributes::NONE
            .set(Attributes::WRITABLE, self.writable.unwrap_or(false))
            .set(Attributes::ENUMERABLE, self.enumerable.unwrap_or(false))
            .set(Attributes::CONFIGURABLE, self.configurable.unwrap_or(false));
        if self.is_accessor() {
            return Property::accessor(
                self.get.unwrap_or(Value::UNDEFINED),
                self.set.unwrap_or(Value::UNDEFINED),
                attributes,
            );
        }
        Property::data(self.value.unwrap_or(Value::UNDEFINED), attributes)
    }
}

impl Engine {
    /// `ValidateAndApplyPropertyDescriptor`, when a redefinition is allowed.
    ///
    /// Answers whether it was, the caller deciding between a `TypeError` and silence.
    ///
    /// # Errors
    /// Only from an exotic object whose definition can throw.
    pub(crate) fn define_property_from_descriptor(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<bool> {
        if let Some(proxy) = self.proxy_of(object) {
            return self.proxy_define_own_property(proxy, key, descriptor);
        }
        // Every definition on a contextified global lands on its sandbox.
        if let Some(sandbox) = self.sandbox_of(object) {
            return self.define_property_from_descriptor(sandbox, key, descriptor);
        }
        if let Some(exotic) = self.host_exotic(object) {
            let held = self.root_object(object);
            // A caller may have the descriptor's values off its stack already, an interpreter
            // defining a class field, and the ordinary definition still needs them where the host
            // leaves it.
            for value in [descriptor.value, descriptor.get, descriptor.set]
                .into_iter()
                .flatten()
            {
                self.roots.push(value);
            }
            let answer =
                self.in_host(|engine| exotic.define_own_property(engine, object, key, descriptor));
            self.unroot(held);
            self.door_exotic(&answer, |_, _| true);
            if let Exotic::Answer(done) = answer? {
                return Ok(done);
            }
        }
        // A namespace's own names refuse every change. Its symbols are ordinary properties and fall
        // through to the rule below.
        if self.is_namespace(object) && !self.namespace_answers_itself(object, key) {
            return self.namespace_define(object, key, descriptor);
        }
        // An array's `length` is `ArraySetLength`, coercing before anything else.
        if self.objects.get(object).data().is_array() {
            let length_key = self.length_key();
            if key == length_key {
                let current = self
                    .ordinary_own_property(object, key)
                    .unwrap_or_else(|| Property::data(Value::UNDEFINED, Attributes::NONE));
                let mut attributes = current.attributes;
                for (flag, asked) in [
                    (Attributes::WRITABLE, descriptor.writable),
                    (Attributes::ENUMERABLE, descriptor.enumerable),
                    (Attributes::CONFIGURABLE, descriptor.configurable),
                ] {
                    match asked {
                        Some(true) => attributes = attributes.with(flag),
                        Some(false) => attributes = attributes.without(flag),
                        None => {}
                    }
                }
                let value = descriptor.value.unwrap_or(current.value);
                let property = if descriptor.is_accessor() {
                    Property::accessor(
                        descriptor.get.unwrap_or(Value::UNDEFINED),
                        descriptor.set.unwrap_or(Value::UNDEFINED),
                        attributes,
                    )
                } else {
                    Property::data(value, attributes)
                };
                return self.set_array_length(object, property);
            }
        }
        let Some(current) = self.ordinary_own_property(object, key) else {
            // Nothing there yet, the only question is whether the object accepts new properties.
            if !self.objects.get(object).extensible() {
                return Ok(false);
            }
            return self.ordinary_define_own_property(object, key, descriptor.to_property());
        };

        if descriptor.is_generic()
            && descriptor.enumerable.is_none()
            && descriptor.configurable.is_none()
        {
            return Ok(true);
        }

        if !current.attributes.is_configurable() {
            if descriptor.configurable == Some(true) {
                return Ok(false);
            }
            if let Some(enumerable) = descriptor.enumerable
                && enumerable != current.attributes.is_enumerable()
            {
                return Ok(false);
            }
            if !descriptor.is_generic() && descriptor.is_accessor() != current.is_accessor() {
                return Ok(false);
            }
            if current.is_accessor() {
                // The two halves may be *restated*, but not changed.
                for (given, existing) in [
                    (descriptor.get, current.value),
                    (descriptor.set, current.setter),
                ] {
                    if let Some(given) = given {
                        let existing = if existing.is_empty() {
                            Value::UNDEFINED
                        } else {
                            existing
                        };
                        if !self.same_value(given, existing) {
                            return Ok(false);
                        }
                    }
                }
            } else if !current.attributes.is_writable() {
                if descriptor.writable == Some(true) {
                    return Ok(false);
                }
                if let Some(value) = descriptor.value
                    && !self.same_value(value, current.value)
                {
                    return Ok(false);
                }
            }
        }

        // Allowed. What is not restated keeps whatever it had, which is what makes
        // `defineProperty(o, "x", {value: 1})` leave the attributes alone.
        let accessor = if descriptor.is_generic() {
            current.is_accessor()
        } else {
            descriptor.is_accessor()
        };
        let attributes = Attributes::NONE
            .set(Attributes::ACCESSOR, accessor)
            .set(
                Attributes::WRITABLE,
                if accessor {
                    false
                } else {
                    descriptor.writable.unwrap_or_else(|| {
                        !current.is_accessor() && current.attributes.is_writable()
                    })
                },
            )
            .set(
                Attributes::ENUMERABLE,
                descriptor
                    .enumerable
                    .unwrap_or_else(|| current.attributes.is_enumerable()),
            )
            .set(
                Attributes::CONFIGURABLE,
                descriptor
                    .configurable
                    .unwrap_or_else(|| current.attributes.is_configurable()),
            );

        let property = if accessor {
            let get = descriptor.get.unwrap_or_else(|| {
                if current.is_accessor() {
                    current.value
                } else {
                    Value::UNDEFINED
                }
            });
            let set = descriptor.set.unwrap_or_else(|| {
                if current.is_accessor() {
                    current.setter
                } else {
                    Value::UNDEFINED
                }
            });
            Property {
                value: get,
                setter: set,
                attributes,
            }
        } else {
            let value = descriptor.value.unwrap_or_else(|| {
                if current.is_accessor() {
                    Value::UNDEFINED
                } else {
                    current.value
                }
            });
            Property {
                value,
                setter: Value::EMPTY,
                attributes,
            }
        };
        self.ordinary_define_own_property(object, key, property)
    }
}

/// Whether a code unit can start the canonical form of a number.
///
/// A digit, the sign, and the `I` and `N` of `Infinity` and `NaN`.
fn starts_a_number(unit: u16) -> bool {
    (0x30..=0x39).contains(&unit) || matches!(unit, 0x2d | 0x49 | 0x4e)
}

/// Whether a string is the canonical form of a number, as `ToString` would write it.
fn is_canonical_numeric(text: &str) -> bool {
    if text == "-0" {
        return true;
    }
    let Ok(number) = text.parse::<f64>() else {
        return false;
    };
    crate::numeric::DecimalBuffer::new().format(number) == text
}

/// How many accessor or read-only keys a chain may hold for [`ChainSpecials`] to answer for it.
const CHAIN_SPECIALS: usize = 8;

/// The accessor and read-only keys of one prototype chain, as [`Engine::protos`] last saw them.
///
/// An addition to a dictionary asks each link of its chain whether the key is an accessor or
/// read-only there. A chain as plain as `Object.prototype`'s, whose only such key is `__proto__`,
/// answers every other key by this list.
pub(crate) struct ChainSpecials {
    /// The chain's first link, [`ObjectId::NONE`] while nothing is cached.
    proto: ObjectId,
    /// Its layout when cached.
    shape: crate::heap::shape::ShapeId,
    /// [`Engine::protos`] when cached.
    protos: u32,
    /// Whether every link is a plain ordinary object, else no list answers.
    plain: bool,
    /// The keys some link holds as an accessor or read-only.
    keys: smallvec::SmallVec<[PropertyKey; CHAIN_SPECIALS]>,
}

impl ChainSpecials {
    /// Nothing cached.
    pub(crate) const NONE: Self = Self {
        proto: ObjectId::NONE,
        shape: crate::heap::shape::ShapeId::NONE,
        protos: 0,
        plain: false,
        keys: smallvec::SmallVec::new_const(),
    };
}

#[cfg(test)]
mod tests {
    use crate::Engine;

    #[test]
    fn a_delete_after_the_instances_settled_keeps_each_record_its_layouts_size() {
        // The layout a delete took was remembered with the size the records had while their
        // constructor's instances were still being counted. Once they settled smaller, a later
        // instance losing the same key took that larger layout, whose slots ran past its record.
        let mut engine = Engine::new();
        engine.set_compiling(false);
        let kept = engine
            .eval(
                "const shared = {}; const kept = [];\
                 function F() { this.f = 0; this.c = 1; }\
                 F.prototype = shared;\
                 for (let i = 0; i < 40; i++) { const made = new F(); delete made.f; kept.push(made); }\
                 kept",
            )
            .unwrap();
        let kept = crate::heap::object::ObjectId::from_raw(kept.as_handle());
        let mut layouts = std::collections::BTreeSet::new();
        for index in 0..40 {
            let made = engine
                .get(kept, crate::heap::object::PropertyKey::Index(index))
                .unwrap();
            let made = engine
                .objects
                .get(crate::heap::object::ObjectId::from_raw(made.as_handle()));
            assert_eq!(
                engine.shapes.get(made.shape).capacity,
                made.capacity(),
                "instance {index}"
            );
            layouts.insert(made.shape.raw());
        }
        // And one layout for all of them, those that lost the key while their size was counted
        // shrunk with the rest, so a site reading them sees one.
        assert_eq!(layouts.len(), 1, "{layouts:?}");
    }

    #[test]
    fn object_keys_of_a_watched_object_follows_its_own_layout() {
        let mut engine = Engine::new();
        engine.eval("var ns = {a: 1, b: 2, c: 3};").unwrap();
        let ns = crate::heap::object::ObjectId::from_raw(engine.eval("ns").unwrap().as_handle());
        engine.watch(ns);
        let shape = engine.objects.get(ns).shape;
        assert!(
            engine.shapes.get(shape).unique(),
            "a watched object has a layout of its own"
        );
        assert_eq!(
            engine
                .eval_to_string("Object.keys(ns).join()")
                .unwrap()
                .trim_matches(['"', '\'']),
            "a,b,c"
        );
        assert_eq!(
            engine.eval_to_string("ns.d = 4; Object.defineProperty(ns, 'a', {enumerable: false}); delete ns.b; Object.keys(ns).join()").unwrap().trim_matches(['"', '\'']),
            "c,d"
        );
    }

    #[test]
    fn a_field_shadowing_a_prototype_default_has_one_slot_in_either_order() {
        let mut engine = Engine::new();
        engine
            .eval("function Node(key) { this.key = key; }
                   Node.prototype.left = null; Node.prototype.right = null; Node.prototype.walk = function () {};
                   function Made(key) { this.key = key; this.right = key; }
                   Made.prototype.left = null; Made.prototype.right = null;
                   var a = new Node(1); a.left = 'L'; a.right = 'R';
                   var b = new Node(2); b.right = 'R'; b.left = 'L';
                   var c = new Node(3); c.right = 'R';
                   var m = new Made(4);")
            .unwrap();
        let mut slots = |name: &str| {
            let object =
                crate::heap::object::ObjectId::from_raw(engine.eval(name).unwrap().as_handle());
            let shape = engine.objects.get(object).shape;
            let mut held: Vec<(u32, crate::heap::object::PropertyKey)> = engine
                .shapes
                .properties_of(shape)
                .into_iter()
                .map(|(key, location)| (location.slot, key))
                .collect();
            held.sort_by_key(|&(slot, _)| slot);
            (held, engine.shapes.get(shape).slot_count)
        };
        let (a, b, c, m) = (slots("a"), slots("b"), slots("c"), slots("m"));
        assert_eq!(a, b, "one slot for each name in either order");
        assert_eq!(
            a.0.iter().map(|&(slot, _)| slot).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        assert_eq!(
            (c.0.iter().map(|&(slot, _)| slot).collect::<Vec<_>>(), c.1),
            (vec![0, 2], 3),
            "`right` alone, behind the slot kept for `left`"
        );
        assert_eq!(c.0[1].1, a.0[2].1);
        assert_eq!(
            (m.0.iter().map(|&(slot, _)| slot).collect::<Vec<_>>(), m.1),
            (vec![0, 2], 3),
            "and where a constructor sets it"
        );

        let seen = "const out = [];
            const show = n => out.push(Object.keys(n).join() + ':' + JSON.stringify(n) + ':' + n.left + ':' + n.right);
            const d = new Node(4); d.right = 'R'; d.left = 'L'; Object.freeze(d); show(d);
            const e = new Node(5); e.right = 'R'; e.left = 'L'; delete e.right; show(e); e.right = 'R2'; show(e);
            const f = new Node(6); f.right = 'R'; f.left = 'L'; Object.setPrototypeOf(f, { z: 1 }); show(f);
            const g = new Node(7); g.right = 'R'; Object.defineProperty(g, 'left', { get() { return 'G'; }, enumerable: true, configurable: true }); show(g);
            const h = new Node(8); h.right = 'R'; h.left = 'L'; Object.defineProperty(h, 'right', { value: 'R3', enumerable: false }); show(h);
            const i = new Node(9); i.right = 'R'; const names = []; for (const x in i) names.push(x); out.push(names.join() + ':' + i.left + ':' + ('left' in i) + ':' + i.hasOwnProperty('left'));
            const j = Object.assign(new Node(10), { right: 'R', left: 'L' }); show(j); show({ ...j });
            out.join('|')";
        let expected = r#"key,right,left:{"key":4,"right":"R","left":"L"}:L:R|key,left:{"key":5,"left":"L"}:L:null|key,left,right:{"key":5,"left":"L","right":"R2"}:L:R2|key,right,left:{"key":6,"right":"R","left":"L"}:L:R|key,right,left:{"key":7,"right":"R","left":"G"}:G:R|key,left:{"key":8,"left":"L"}:L:R3|key,right,left,walk:null:true:false|key,right,left:{"key":10,"right":"R","left":"L"}:L:R|key,right,left:{"key":10,"right":"R","left":"L"}:L:R"#;
        let answer = engine.eval(seen).unwrap();
        assert_eq!(engine.to_rust_string(answer).as_deref(), Ok(expected));
    }

    #[test]
    fn descriptor_fields_are_read_and_validated_in_specification_order() {
        let source = r"
            const fields = ['enumerable', 'configurable', 'value', 'writable', 'get', 'set'];
            const operations = [
                d => Object.defineProperty({}, 'x', d),
                d => Reflect.defineProperty({}, 'x', d),
                d => Object.create(null, { x: d }),
                d => Object.getOwnPropertyDescriptor(new Proxy({}, {
                    getOwnPropertyDescriptor() { return d; }
                }), 'x')
            ];
            for (const operation of operations) {
                for (const invalid of ['none', 'get', 'set', 'mixed', 'abrupt']) {
                    const trace = [];
                    const descriptor = new Proxy({}, {
                        has(target, key) {
                            trace.push('has:' + key);
                            return key !== 'value' && key !== 'writable' || invalid === 'mixed';
                        },
                        get(target, key) {
                            trace.push('get:' + key);
                            if (key === 'configurable' && invalid === 'abrupt') throw 73;
                            if (key === invalid) return 1;
                            if (key === 'get' || key === 'set') return undefined;
                            return true;
                        }
                    });
                    let error;
                    try { operation(descriptor); } catch (caught) { error = caught; }
                    if (invalid === 'none' ? error !== undefined :
                        invalid === 'abrupt' ? error !== 73 : !(error instanceof TypeError))
                        throw new Error('descriptor outcome: ' + invalid);
                    const expected = [];
                    for (const field of fields) {
                        expected.push('has:' + field);
                        if (field !== 'value' && field !== 'writable' || invalid === 'mixed')
                            expected.push('get:' + field);
                        if (field === 'get' && invalid === 'get' ||
                            field === 'configurable' && invalid === 'abrupt') break;
                    }
                    if (trace.join() !== expected.join()) throw new Error(trace.join());
                }
            }
            'ok';
        ";
        for stress in [0, 1] {
            let mut engine = Engine::new();
            engine.stress_gc(stress);
            assert_eq!(
                engine.eval_to_string(source).unwrap().trim_matches('"'),
                "'ok'"
            );
        }
    }

    #[test]
    fn descriptor_values_are_held_until_the_native_operation_returns() {
        let source = r"
            for (let i = 0; i < 64; i++) {
                const data = {};
                Object.defineProperty(data, 'x', {
                    get value() { return { answer: i }; },
                    get writable() { return [1, 2, 3].map(x => x + i).length > 0; }
                });
                if (data.x.answer !== i) throw new Error('data value');
                const accessor = {};
                Object.defineProperty(accessor, 'x', {
                    get get() { return () => i; },
                    get set() { return value => { accessor.answer = value; }; }
                });
                accessor.x = i + 1;
                if (accessor.x !== i || accessor.answer !== i + 1) throw new Error('accessor value');
            }
            'ok';
        ";
        let mut engine = Engine::new();
        engine.stress_gc(1);
        let roots = engine.roots.len();
        assert_eq!(
            engine.eval_to_string(source).unwrap().trim_matches('"'),
            "'ok'"
        );
        assert_eq!(
            engine.roots.len(),
            roots,
            "native calls release their temporary descriptor roots"
        );
    }

    #[test]
    fn define_properties_converts_every_descriptor_before_defining() {
        let source = r"
            let target = {};
            Object.defineProperties(target, {
                first: { value: 1 },
                get second() {
                    if (Object.hasOwn(target, 'first')) throw new Error('definition before conversion');
                    return { value: 2 };
                }
            });
            if (target.first !== 1 || target.second !== 2) throw new Error('missing definition');
            target = {};
            try {
                Object.defineProperties(target, { first: { value: 1 }, second: { get: 1 } });
                throw new Error('missing conversion error');
            } catch (error) { if (!(error instanceof TypeError)) throw error; }
            if (Object.hasOwn(target, 'first')) throw new Error('partial conversion');
            Object.defineProperty(target, 'second', { value: 2 });
            try {
                Object.defineProperties(target, { first: { value: 1 }, second: { value: 3 } });
                throw new Error('missing definition error');
            } catch (error) { if (!(error instanceof TypeError)) throw error; }
            if (target.first !== 1 || target.second !== 2) throw new Error('definition order');
            'ok';
        ";
        let mut engine = Engine::new();
        engine.stress_gc(1);
        assert_eq!(
            engine.eval_to_string(source).unwrap().trim_matches('"'),
            "'ok'"
        );
    }
}
