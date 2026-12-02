// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The operations the interpreter reaches for, one level below an instruction.

use std::rc::Rc;

use crate::bytecode::{Cache, Code, CodeFlags, Constant, Learned};
use crate::engine::{Engine, INSTANCES_SIZE, Instance, JsResult, KNOWN_SIZE, Known};
use crate::function::{CodeId, ConstructorKind, FunctionKind, FunctionState, NativeFn, ThisMode};
use crate::heap::object::{ElementsMut, ElementsRef, ObjectData, ObjectId, PropertyKey};

/// A property key packed into one double, so a class field carries its resolved key.
///
/// `NaN` means no key, what an entry holds before its key is resolved.
pub(super) fn packed_key(key: PropertyKey) -> f64 {
    let (tag, id) = match key {
        PropertyKey::Index(index) => (0u64, index),
        PropertyKey::Name(name) => (1, name.raw()),
        PropertyKey::Symbol(symbol) => (2, symbol.raw()),
        PropertyKey::Private(symbol) => (3, symbol.raw()),
    };
    ((tag << 32) | u64::from(id)) as f64
}

/// The key [`packed_key`] wrote, or `None` where it wrote none.
pub(crate) fn unpacked_key(held: Value) -> Option<PropertyKey> {
    let number = held.as_number();
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let packed = number as u64;
    let id = packed as u32;
    match packed >> 32 {
        0 => Some(PropertyKey::Index(id)),
        1 => Some(PropertyKey::Name(StringId::from_raw(id))),
        2 => Some(PropertyKey::Symbol(
            crate::heap::object::SymbolId::from_raw(id),
        )),
        3 => Some(PropertyKey::Private(
            crate::heap::object::SymbolId::from_raw(id),
        )),
        _ => None,
    }
}

/// A class member that is a method installed on every instance.
pub(crate) const METHOD_MEMBER: u32 = 1;
pub(crate) const GETTER_MEMBER: u32 = 2;
pub(crate) const SETTER_MEMBER: u32 = 3;
/// The key of a computed field, evaluated once when the class was defined.
pub(crate) const KEY_MEMBER: u32 = 5;
use crate::heap::scope::ScopeId;
use crate::heap::shape::{Attributes, PlainProperty, ShapeId};
use crate::heap::string::StringId;
use crate::heap::table::Internal;
use crate::message::Message;
use crate::ops::Hint;
use crate::ops::property::Property;
use crate::realm::{ClosureLayout, NativeError, Protected, WellKnown};
use crate::value::Value;
use rockjumper_syntax::Ctx;

/// What a member access on `null` or `undefined` was doing, which words its refusal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Access {
    /// A read, and anything that reads first, a compound assignment, a key converted for one.
    Read,
    /// A write.
    Write,
    /// A `delete`.
    Delete,
}

/// Where a name lookup found its binding.
///
/// Two kinds, because a `with` puts an object in the scope chain, everything else is a slot, and
/// that is the case the fast paths care about.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Binding {
    /// A slot in a declarative scope.
    Slot(ScopeId, u32),
    /// A property of the object a `with` opened.
    With(ObjectId),
}

/// A species result and its allocation provenance in this one operation.
///
/// A private result is not exposed to JavaScript before its last write. Custom species results
/// carry no such proof.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ArraySpeciesResult {
    pub(super) object: ObjectId,
    pub(super) private: bool,
}

#[cfg(test)]
std::thread_local! {
    // Attempts through the private indexed writer and the generic writer, respectively.
    static ARRAY_OUTPUT_WRITES: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

impl ArraySpeciesResult {
    /// Rebuilds the writer from a trusted operation frame, its private bit never inferred.
    pub(crate) fn from_operation(object: ObjectId, private: bool) -> Self {
        Self { object, private }
    }

    pub(crate) fn is_private(self) -> bool {
        self.private
    }
    pub(crate) fn object(self) -> ObjectId {
        self.object
    }

    /// `filter`'s result, an empty array in its source's kind.
    pub(crate) fn in_kind_of(self, engine: &mut Engine, source: ObjectId) -> Self {
        if self.private {
            // Smis, and no elements, are what an empty array is already.
            let of = engine.objects.get(source).elements_kind();
            if of > crate::heap::object::kind::PACKED_SMI {
                engine.objects.get_mut(self.object).adopt_kind(of);
            }
        }
        self
    }

    /// Create one default data property, preserving the general path for observable targets.
    pub(crate) fn create_data_property(
        self,
        engine: &mut Engine,
        index: u64,
        value: Value,
    ) -> JsResult<()> {
        let key = engine.index_key(index);
        if self.private
            && let PropertyKey::Index(index) = key
        {
            #[cfg(test)]
            ARRAY_OUTPUT_WRITES.with(|counts| {
                let (private, generic) = counts.get();
                counts.set((private + 1, generic));
            });
            return engine.define_private_array_element(self.object, index, value);
        }
        #[cfg(test)]
        ARRAY_OUTPUT_WRITES.with(|counts| {
            let (private, generic) = counts.get();
            counts.set((private, generic + 1));
        });
        engine.create_data_property_or_throw(self.object, key, value)
    }
}

/// What a name finds up a chain ([`Engine::inherited`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inherited {
    /// A data property, the prototype holding it, and its slot.
    Data(ObjectId, u32),
    /// An accessor pair, the prototype holding it, and its getter's slot, the setter's after it.
    Accessor(ObjectId, u32),
    /// Nothing, to the chain's end.
    Nothing,
    /// Behind something that answers for itself, or deeper than the walk goes.
    Unknown,
}

/// How many prototypes a lookup that teaches a site walks before giving up.
pub(crate) const PROTOTYPE_WALK: usize = 32;

/// The largest map of elements a walk searches for its next element at a hole.
///
/// Each search reads the whole map, and a walk that calls back for every element searches once
/// per element, so a larger map is walked index by index.
const HOLE_SEARCH_MOST: usize = 4096;

/// The bit marking an array literal's place in `Engine::array_sites`.
pub(crate) const LITERAL_SITE: u32 = 1 << 31;

/// How many self-answering links a prototype walk follows.
///
/// A chain through a proxy can loop, `p.__proto__ = p`.
pub(crate) const PROXY_WALK: u32 = 100 * 1024;

/// What installing a class's private members did to an instance of one layout.
#[derive(Debug)]
pub(crate) struct PrivateInstall {
    /// The layout before, a shared one.
    from: ShapeId,
    /// The layout after.
    to: ShapeId,
    /// Each slot the members took and what went in it, the class's own methods and accessors.
    writes: Box<[(u32, Value)]>,
}

/// The installs remembered, by the class's member list, so the next instance of the same layout
/// takes the layout and slots the last one ended with.
///
/// A swept layout's id is the next layout's after a major, so the entries are made under the
/// count of majors and emptied once it moved. What they hold in slots is the list's own, alive
/// while the list is.
#[derive(Debug, Default)]
pub(crate) struct PrivateInstalls {
    /// [`Engine::majors`] when the entries were made.
    pub(crate) major: u64,
    /// The install by the member list it installed.
    pub(crate) by_list: rustc_hash::FxHashMap<ObjectId, PrivateInstall>,
}

/// The names a copy leaves out, `{a, ...rest}`'s, asked of a set past a few.
///
/// A search of the list for every key copied would be the product of the two counts.
pub(crate) struct Skipped<'a> {
    list: &'a [PropertyKey],
    set: Option<rustc_hash::FxHashSet<PropertyKey>>,
}

impl<'a> Skipped<'a> {
    fn new(list: &'a [PropertyKey]) -> Self {
        let set = (list.len() > 16).then(|| list.iter().copied().collect());
        Self { list, set }
    }

    fn has(&self, key: PropertyKey) -> bool {
        match &self.set {
            Some(set) => set.contains(&key),
            None => self.list.contains(&key),
        }
    }
}

/// Keys, symbols, jobs and timer failures.
impl Engine {
    /// One step up a prototype chain, refusing past [`PROXY_WALK`] self-answering links.
    ///
    /// # Errors
    /// The stack-overflow `RangeError`, and whatever a `getPrototypeOf` trap throws.
    pub(crate) fn prototype_step(&mut self, at: ObjectId, hops: &mut u32) -> JsResult<ObjectId> {
        if self.answers_itself(at) {
            *hops += 1;
            if *hops > PROXY_WALK {
                return Err(self.stack_overflow());
            }
        }
        self.get_prototype_of(at)
    }
    /// The refusal of a strict `delete`, or a proxy trap's.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_delete<T>(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<T> {
        let name = self.describe_key(key);
        if self.proxy_of(object).is_some() {
            return self.throw_type_error(
                Message::ProxyTrapReturnedFalsishFor,
                &["deleteProperty", &name],
            );
        }
        let receiver = self.describe(Value::object(object.raw()));
        self.throw_type_error(Message::StrictCannotDeleteProperty, &[&name, &receiver])
    }

    /// The refusal of a disallowed definition.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_define<T>(&mut self, object: ObjectId, key: PropertyKey) -> JsResult<T> {
        let name = self.describe_key(key);
        if self.proxy_of(object).is_some() {
            return self.throw_type_error(
                Message::ProxyTrapReturnedFalsishFor,
                &["defineProperty", &name],
            );
        }
        if key == self.length_key()
            && matches!(*self.objects.get(object).data(), ObjectData::Array { .. })
            && self.array_length_attributes(object).is_writable()
            && let Some(blocking) = self.blocked_shortening(object)
        {
            let shown = self.describe(Value::object(object.raw()));
            return self
                .throw_type_error(Message::StrictCannotDeleteProperty, &[&blocking, &shown]);
        }
        let absent = self.ordinary_own_property(object, key).is_none();
        if absent && !self.objects.get(object).extensible() {
            return self.throw_type_error(Message::DefineDisallowed, &[&name]);
        }
        self.throw_type_error(Message::RedefineDisallowed, &[&name])
    }

    /// The element that stopped an array's `length` coming down, which the refusal names.
    pub(super) fn blocked_shortening(&mut self, array: ObjectId) -> Option<String> {
        let length_key = self.length_key();
        let length = self
            .ordinary_own_property(array, length_key)?
            .value
            .as_number() as u64;
        let last = length.checked_sub(1)?;
        let key = self.index_key(last);
        let element = self.ordinary_own_property(array, key)?;
        (!element.attributes.is_configurable()).then(|| last.to_string())
    }

    /// The refusal of a `[[SetPrototypeOf]]` that answered `false`.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_set_prototype<T>(&mut self, object: ObjectId) -> JsResult<T> {
        if self.proxy_of(object).is_some() {
            return self
                .throw_type_error(Message::ProxyTrapReturnedFalsishFor, &["setPrototypeOf"]);
        }
        if object == self.realm.object_prototype
            || self
                .realms
                .iter()
                .flatten()
                .any(|realm| realm.object_prototype == object)
        {
            return self.throw_type_error(Message::ImmutablePrototypeSet, &["Object.prototype"]);
        }
        let shown = self.describe(Value::object(object.raw()));
        let immutable = self.is_namespace(object)
            || self
                .host_class_of(object)
                .is_some_and(|class| self.host_classes.get(class).immutable_prototype);
        if immutable {
            return self.throw_type_error(Message::ImmutablePrototypeSet, &[&shown]);
        }
        if !self.objects.get(object).extensible() {
            return self.throw_type_error(Message::NonExtensibleProto, &[&shown]);
        }
        self.throw_type_error(Message::CyclicProto, &[])
    }

    /// The refusal of a `[[PreventExtensions]]` that answered `false`.
    ///
    /// A proxy's names its trap, and anything else is `refusal`, which V8 words by what was asked,
    /// freezing, sealing or preventing extensions.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_prevent_extensions<T>(
        &mut self,
        object: ObjectId,
        refusal: Message,
    ) -> JsResult<T> {
        if self.proxy_of(object).is_some() {
            return self
                .throw_type_error(Message::ProxyTrapReturnedFalsish, &["preventExtensions"]);
        }
        self.throw_type_error(refusal, &[])
    }

    /// What `refuse_assign` reads of an object, its own property without a trap, a contextified
    /// global's out of its sandbox first, as an assignment there found it.
    fn own_property_for_refusal(&mut self, at: ObjectId, key: PropertyKey) -> Option<Property> {
        if let Some(sandbox) = self.sandbox_of(at)
            && self.proxy_of(sandbox).is_none()
            && let Some(property) = self.ordinary_own_property(sandbox, key)
        {
            return Some(property);
        }
        self.ordinary_own_property(at, key)
    }

    /// The refusal a strict-mode assignment to a member gets, for its four causes.
    ///
    /// It asks `ordinary_own_property`, so no proxy trap runs while the error is worded.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_assign<T>(
        &mut self,
        object: ObjectId,
        receiver: Value,
        key: PropertyKey,
    ) -> JsResult<T> {
        self.refuse_assign_as(object, receiver, key, false)
    }

    /// The refusal a strict-mode assignment to a name gets, the binding's object `object`.
    ///
    /// # Errors
    /// Always, this is the error.
    pub(crate) fn refuse_name_assign<T>(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<T> {
        self.refuse_assign_as(object, Value::object(object.raw()), key, true)
    }

    /// [`Self::refuse_assign`], or [`Self::refuse_name_assign`] where `by_name`.
    fn refuse_assign_as<T>(
        &mut self,
        object: ObjectId,
        receiver: Value,
        key: PropertyKey,
        by_name: bool,
    ) -> JsResult<T> {
        let name = self.describe_key(key);
        if self.proxy_of(object).is_some() {
            // A private symbol never reaches the trap, and V8 says so.
            if self.hidden_symbol(key) {
                return self.throw_type_error(Message::ProxyPrivate, &[]);
            }
            return self.throw_type_error(Message::ProxyTrapReturnedFalsishFor, &["set", &name]);
        }
        // An array refuses for its `length`, and a cut `length` for the element that stopped it.
        if receiver == Value::object(object.raw())
            && matches!(*self.objects.get(object).data(), ObjectData::Array { .. })
        {
            let length_key = self.length_key();
            let writable = self.array_length_attributes(object).is_writable();
            if !writable
                && self.objects.get(object).extensible()
                && matches!(key, PropertyKey::Index(_))
                && self.ordinary_own_property(object, key).is_none()
            {
                let shown = self.describe(receiver);
                return self.throw_type_error(
                    Message::StrictReadOnlyProperty,
                    &["length", "object", &shown],
                );
            }
            if writable
                && key == length_key
                && let Some(blocking) = self.blocked_shortening(object)
            {
                let shown = self.describe(receiver);
                return self
                    .throw_type_error(Message::StrictCannotDeleteProperty, &[&blocking, &shown]);
            }
        }
        let mut at = object;
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                break;
            }
            if let Some(property) = self.own_property_for_refusal(at, key) {
                if property.is_accessor() {
                    let holder = self.describe(Value::object(at.raw()));
                    return self.throw_type_error(Message::NoSetterInCallback, &[&name, &holder]);
                }
                // A contextified global refuses a member write as V8 refuses node's, its
                // interceptor declining and the property then defined over the read-only one.
                if !by_name
                    && at == object
                    && receiver == Value::object(object.raw())
                    && self.sandbox_of(object).is_some()
                {
                    return self.throw_type_error(Message::RedefineDisallowed, &[&name]);
                }
                // This names the original receiver, `'x'.length = 2` refused "of string 'x'".
                let (kind, shown) = (self.type_of(receiver), self.describe(receiver));
                return self
                    .throw_type_error(Message::StrictReadOnlyProperty, &[&name, kind, &shown]);
            }
            at = self.ordinary_prototype_of(at);
        }
        if !receiver.is_object() {
            let (kind, shown) = (self.type_of(receiver), self.describe(receiver));
            return self
                .throw_type_error(Message::StrictCannotCreateProperty, &[&name, kind, &shown]);
        }
        self.throw_type_error(Message::ObjectNotExtensible, &[&name])
    }

    /// The value of a pool entry.
    pub(crate) fn materialize(code: &Rc<Code>, index: u32) -> Value {
        match &code.constants[index as usize] {
            Constant::Number(value) => Value::number(*value),
            Constant::String(id) => Value::string(id.raw()),
            Constant::BigInt(id) => Value::bigint(id.raw()),
            Constant::RegExp { pattern, .. } => Value::string(pattern.raw()),
            Constant::Function(_)
            | Constant::Array(_)
            | Constant::Object { .. }
            | Constant::TemplateStrings(_)
            | Constant::Symbol(_) => Value::UNDEFINED,
        }
    }

    /// The string a pool entry holds.
    pub(crate) fn constant_string(&self, code: &Code, index: u32) -> StringId {
        match &code.constants[index as usize] {
            Constant::String(id) => *id,
            _ => self.strings.empty(),
        }
    }

    /// The property key a pool entry names, a name, or a well-known symbol.
    pub(crate) fn constant_key(&mut self, code: &Code, index: u32) -> PropertyKey {
        if let Some(&Constant::Symbol(number)) = code.constants.get(index as usize)
            && let Some(symbol) = self.realm.symbol_numbered(number)
        {
            return PropertyKey::Symbol(symbol);
        }
        let id = self.constant_string(code, index);
        self.key_from_string(id)
    }

    /// The key one property site names, interned once and then remembered.
    #[inline]
    pub(crate) fn site_key(&mut self, code: &Rc<Code>, index: u32) -> PropertyKey {
        let entry = code.caches.line(index as usize);
        if entry.has_key() {
            return entry.key;
        }
        let key = self.constant_key(code, index);
        code.caches.set(index as usize, Cache { key, ..entry });
        key
    }

    /// The key a site's line already holds, read without taking the body.
    #[inline]
    pub(crate) fn known_site_key(&self, code: CodeId, index: u32) -> Option<PropertyKey> {
        let entry = self.codes.get(code).caches.line(index as usize);
        entry.has_key().then_some(entry.key)
    }

    /// What the shared table remembers about this layout and this name.
    ///
    /// Returns where the value is, [`ObjectId::NONE`] and a slot for the object's own property, or
    /// the prototype it was found on and a slot in *that*.
    #[inline]
    pub(crate) fn remembered(&self, shape: ShapeId, key: PropertyKey) -> Option<(ObjectId, u32)> {
        let table = self.known.as_ref()?;
        let entry = table[Self::probe(shape, key)];
        if entry.shape != shape || entry.key != key.word() || entry.next.is_some() {
            return None;
        }
        // An own property needs no more, an inherited one an unmoved chain.
        if entry.holder.is_none() || entry.generation == self.protos {
            return Some((entry.holder, entry.slot));
        }
        None
    }

    /// Where an inherited accessor keeps its getter, under [`Engine::inherited_slot`]'s conditions.
    ///
    /// A setter-only accessor has `Value::EMPTY` there, left to the general path.
    pub(crate) fn inherited_getter(
        &mut self,
        receiver: ObjectId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        let (holder, slot) = self.inherited_accessor(receiver, key)?;
        self.objects
            .get(holder)
            .slot(slot)
            .is_object()
            .then_some((holder, slot))
    }

    /// The accessor pair a name finds up the chain, its holder and getter slot.
    pub(crate) fn inherited_accessor(
        &mut self,
        receiver: ObjectId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        match self.inherited(receiver, key) {
            Inherited::Accessor(holder, slot) => Some((holder, slot)),
            _ => None,
        }
    }

    /// What a name finds up the chain above `receiver`, in one walk.
    ///
    /// A data slot, an accessor pair, nothing, or `Unknown` behind a self-answering object or past
    /// [`PROTOTYPE_WALK`]. Nothing for a private symbol, which names an own property alone
    /// (`hidden_symbol`).
    pub(crate) fn inherited(&mut self, receiver: ObjectId, key: PropertyKey) -> Inherited {
        if matches!(key, PropertyKey::Index(_)) {
            return Inherited::Unknown;
        }
        if self.hidden_symbol(key) {
            return Inherited::Nothing;
        }
        let mut current = self.ordinary_prototype_of(receiver);
        // Deep enough for any written inheritance, bounded for a pathological chain.
        for _ in 0..PROTOTYPE_WALK {
            if current.is_none() {
                return Inherited::Nothing;
            }
            debug_assert!(
                self.objects.get(current).prototype(),
                "an object on a prototype chain was never marked as one, so reshaping it would not invalidate the sites that learned through it"
            );
            if self.answers_itself(current)
                || self.is_namespace(current)
                || self.typed_array_of(current).is_some()
                || self.exotic_own_property(current, key).is_some()
                || self.lazy_name(current, key)
            {
                return Inherited::Unknown;
            }
            let shape = self.objects.get(current).shape;
            if let Some(location) = self.shapes.lookup(shape, key) {
                return if location.attributes.is_direct_data() {
                    Inherited::Data(current, location.slot)
                } else if location.attributes.is_accessor() {
                    Inherited::Accessor(current, location.slot)
                } else {
                    Inherited::Unknown
                };
            }
            current = self.ordinary_prototype_of(current);
        }
        Inherited::Unknown
    }

    /// The setter a write of `key` to `object` calls, along a chain of ordinary layouts.
    ///
    /// `None` for anything else, which the engine's own `[[Set]]` answers.
    pub(crate) fn setter_of(&mut self, object: ObjectId, key: PropertyKey) -> Option<Value> {
        // A private symbol's write calls no prototype's setter, which `[[Set]]` sees to.
        if matches!(key, PropertyKey::Index(_)) || self.hidden_symbol(key) {
            return None;
        }
        let mut current = object;
        for _ in 0..PROTOTYPE_WALK {
            if !self.objects.get(current).data().names_in_layout()
                || self.answers_itself(current)
                || self.is_namespace(current)
                || self.typed_array_of(current).is_some()
                || self.exotic_own_property(current, key).is_some()
                || self.lazy_name(current, key)
            {
                return None;
            }
            let held = self.objects.get(current);
            if let Some(location) = self.shapes.lookup(held.shape, key) {
                if !location.attributes.is_accessor() {
                    return None;
                }
                // The pair is two slots, the getter first.
                let setter = held.slot(location.slot + 1);
                return self.is_callable(setter).then_some(setter);
            }
            current = self.ordinary_prototype_of(current);
            if current.is_none() {
                return None;
            }
        }
        None
    }

    /// Whether a site or the shared table may learn anything by this layout.
    ///
    /// A dictionary's is marked learned, so its next edit moves its object to a fresh layout and
    /// what the cache learned stays true. One that moved too often may not be learned at all.
    #[inline]
    pub(crate) fn learnable(&mut self, shape: ShapeId) -> bool {
        !self.shapes.any_dictionary() || self.shapes.observe(shape)
    }

    /// Writes what a walk found into the shared table.
    pub(crate) fn remember(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        holder: ObjectId,
        slot: u32,
    ) {
        // A private symbol's answer is the object's own alone, which the table cannot tell.
        if !self.learnable(shape) || self.hidden_symbol(key) {
            return;
        }
        let generation = self.protos;
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        let at = Self::probe(shape, key);
        // Only an own slot's place is asked of the layout, a primitive stands under no layout, and
        // its answers are all its prototypes'.
        let capacity = if holder.is_none() {
            self.shapes.get(shape).capacity
        } else {
            rockjumper_jit::layout::Capacity::full(0)
        };
        let flags = Known::inline_word(holder, slot, capacity);
        table[at] = Known {
            shape,
            key: key.word(),
            holder,
            slot,
            generation,
            next: ShapeId::NONE,
            flags,
        };
        Self::note_known_name(&mut self.known_young, &self.strings, at, key);
    }

    /// Notes an entry filed under a young string for the next minor collection.
    #[inline]
    pub(super) fn note_known_name(
        young: &mut Vec<u32>,
        strings: &crate::heap::string::Strings,
        at: usize,
        key: PropertyKey,
    ) {
        if let PropertyKey::Name(name) = key
            && young.len() <= crate::engine::KNOWN_YOUNG_MOST
            && !strings.is_marked(name)
        {
            young.push(at as u32);
        }
    }

    /// `[[Set]]` on an own writable data property, remembering the layout for compiled stores.
    ///
    /// So the next store on it is compiled code's (`Op::StoreMegamorphic`).
    pub(crate) fn write_own_writable(
        &mut self,
        object: Value,
        key: PropertyKey,
        value: Value,
    ) -> bool {
        if !object.is_object() || !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_)) {
            return false;
        }
        let id = ObjectId::from_raw(object.as_handle());
        // A prototype's slot too, though constants compiled code holds are never remembered here.
        if !self.layout_holds(id, key) {
            return false;
        }
        let shape = self.objects.get(id).shape;
        // The table first, a layout it has seen written in place is written in place again.
        if let Some(entry) = self.remembered_own_writable(shape, key) {
            // A value the entry takes fits the field, otherwise the engine widens and reteaches it.
            if entry.takes(value, |value| {
                self.objects
                    .get(ObjectId::from_raw(value.as_handle()))
                    .shape
            }) {
                self.objects.get_mut(id).set_slot(entry.slot, value);
            } else {
                self.write_field(id, key, entry.slot, value);
                self.remember_own_writable(shape, key, entry.slot);
            }
            return true;
        }
        let Some(location) = self.shapes.lookup(shape, key) else {
            return false;
        };
        if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
            return false;
        }
        self.write_field(id, key, location.slot, value);
        if self.store_cacheable(id, Some(location.slot)) {
            self.remember_own_writable(shape, key, location.slot);
        }
        true
    }

    /// The table's entry for an own slot a store may write in place ([`Known::OWN_WRITABLE`]).
    #[inline]
    pub(crate) fn remembered_own_writable(
        &self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<Known> {
        let table = self.known.as_ref()?;
        let entry = table[Self::store_probe(shape, key)];
        (entry.shape == shape
            && entry.key == key.word()
            && entry.holder.is_none()
            && entry.flags & Known::OWN_WRITABLE != 0)
            .then_some(entry)
    }

    /// Remembers that a layout keeps this name in an own slot stores may write.
    ///
    /// Facts about the layout alone ([`Known::OWN_WRITABLE`]).
    pub(crate) fn remember_own_writable(&mut self, shape: ShapeId, key: PropertyKey, slot: u32) {
        if !self.learnable(shape) {
            return;
        }
        let generation = self.protos;
        let capacity = self.shapes.get(shape).capacity;
        // What the field holds now, a write in place stores only what fits it, an object of the
        // field's type, which the entry keeps where an own slot has no generation to keep.
        let fit = self.shapes.fit_of(shape, key);
        let store = Known::store_bits(fit, true);
        let generation = if fit.field_type.is_some() {
            fit.field_type.raw()
        } else {
            generation
        };
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        let at = Self::store_probe(shape, key);
        table[at] = Known {
            shape,
            key: key.word(),
            holder: ObjectId::NONE,
            slot,
            generation,
            next: ShapeId::NONE,
            flags: Known::OWN_WRITABLE | store | Known::inline_word(ObjectId::NONE, slot, capacity),
        };
        Self::note_known_name(&mut self.known_young, &self.strings, at, key);
    }

    /// Remembers where the getter is for a layout and a name.
    ///
    /// For a getter each class defines itself, read at one site. Guarded by the prototype
    /// generation.
    pub(crate) fn remember_getter(
        &mut self,
        shape: ShapeId,
        key: PropertyKey,
        holder: ObjectId,
        slot: u32,
    ) {
        self.remember_accessor_at(Self::probe(shape, key), shape, key, holder, slot);
    }

    /// Where stores of `key` on `shape` find the setter, written by a write that called it.
    pub(crate) fn remember_setter(&mut self, object: Value, key: PropertyKey) {
        if !object.is_object() || !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_)) {
            return;
        }
        let id = ObjectId::from_raw(object.as_handle());
        if !self.remembers_reads(id, key) {
            return;
        }
        let shape = self.objects.get(id).shape;
        let (holder, slot) = match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes.is_accessor() => (ObjectId::NONE, location.slot),
            Some(_) => return,
            None => match self.inherited(id, key) {
                Inherited::Accessor(holder, slot) => (holder, slot),
                _ => return,
            },
        };
        self.remember_accessor_at(Self::store_probe(shape, key), shape, key, holder, slot);
    }

    /// An accessor's place, own or `holder`'s, written into entry `at`.
    fn remember_accessor_at(
        &mut self,
        at: usize,
        shape: ShapeId,
        key: PropertyKey,
        holder: ObjectId,
        slot: u32,
    ) {
        // A private symbol's answer is the object's own alone, which the table cannot tell.
        if !self.learnable(shape) || self.hidden_symbol(key) {
            return;
        }
        let generation = self.protos;
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        table[at] = Known {
            shape,
            key: key.word(),
            holder,
            slot,
            generation,
            next: Known::ACCESSOR,
            flags: 0,
        };
        Self::note_known_name(&mut self.known_young, &self.strings, at, key);
    }

    /// Where the getter for this layout and name is, while the chain has not moved.
    #[inline]
    pub(crate) fn remembered_getter(
        &self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        let table = self.known.as_ref()?;
        let entry = table[Self::probe(shape, key)];
        (entry.shape == shape
            && entry.key == key.word()
            && entry.next == Known::ACCESSOR
            && entry.holder.is_some()
            && entry.generation == self.protos)
            .then_some((entry.holder, entry.slot))
    }

    /// The setter's pair stores remember, inherited while the chain holds, or the receiver's own.
    #[inline]
    pub(crate) fn remembered_setter(
        &self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        let table = self.known.as_ref()?;
        let entry = table[Self::store_probe(shape, key)];
        (entry.shape == shape
            && entry.key == key.word()
            && entry.next == Known::ACCESSOR
            && (entry.holder.is_none() || entry.generation == self.protos))
            .then_some((entry.holder, entry.slot))
    }

    /// The getter the table remembers, inherited while the chain holds, or the receiver's own.
    #[inline]
    pub(crate) fn remembered_accessor(
        &self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        let table = self.known.as_ref()?;
        let entry = table[Self::probe(shape, key)];
        (entry.shape == shape
            && entry.key == key.word()
            && entry.next == Known::ACCESSOR
            && (entry.holder.is_none() || entry.generation == self.protos))
            .then_some((entry.holder, entry.slot))
    }

    /// Whether `key` on `object` is its layout's business alone, so the table may answer stores.
    ///
    /// Not a sloppy function's `caller` or `arguments` ([`ObjectData::names_in_layout`]).
    pub(crate) fn layout_holds(&self, object: ObjectId, key: PropertyKey) -> bool {
        match *self.objects.get(object).data() {
            ObjectData::Ordinary { .. } | ObjectData::Array { .. } | ObjectData::Table { .. } => {
                true
            }
            ObjectData::Function { .. } => {
                key != self.realm.keys.caller && key != self.realm.keys.arguments
            }
            _ => false,
        }
    }

    /// Whether writing `key` to a layout `before` object adds an own data property now.
    pub(crate) fn addition_holds(&self, before: ShapeId, key: PropertyKey) -> bool {
        let Some(shape) = self.shapes.try_get(before) else {
            return false;
        };
        if self.shapes.lookup(before, key).is_some() {
            return false;
        }
        let mut at = shape.proto;
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                return true;
            }
            if self.answers_itself(at) {
                return false;
            }
            let held = self.objects.get(at);
            if let Some(location) = self.shapes.lookup(held.shape, key) {
                return location.attributes.is_direct_data() && location.attributes.is_writable();
            }
            let plain = match *held.data() {
                ObjectData::Ordinary { .. }
                | ObjectData::Function { .. }
                | ObjectData::Error
                | ObjectData::Date(_) => true,
                ObjectData::Array { .. } => key != self.realm.keys.length,
                _ => false,
            };
            if !plain {
                return false;
            }
            at = self.shapes.get(held.shape).proto;
        }
        false
    }

    /// Remembers that writing `key` to a layout `before` object makes layout `after`.
    pub(crate) fn remember_addition(
        &mut self,
        before: ShapeId,
        key: PropertyKey,
        after: ShapeId,
        slot: u32,
    ) {
        if !self.learnable(before) || !self.learnable(after) {
            return;
        }
        let generation = self.protos;
        // The layout the addition leads to owns the field, so its type is what may be stored.
        let fit = self.shapes.get(after).fit();
        let holder = if fit.field_type.is_some() {
            ObjectId::from_raw(fit.field_type.raw())
        } else {
            ObjectId::NONE
        };
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        let at = Self::store_probe(before, key);
        let flags = Known::store_bits(fit, false);
        table[at] = Known {
            shape: before,
            key: key.word(),
            holder,
            slot,
            generation,
            next: after,
            flags,
        };
        Self::note_known_name(&mut self.known_young, &self.strings, at, key);
    }

    /// The remembered addition for `key` on layout `shape`, while the chain has not moved.
    ///
    /// `next == shape` marks [`Engine::remember_absent`]'s records apart.
    pub(crate) fn remembered_addition(&self, shape: ShapeId, key: PropertyKey) -> Option<Known> {
        let table = self.known.as_ref()?;
        let entry = table[Self::store_probe(shape, key)];
        (entry.shape == shape
            && entry.key == key.word()
            && entry.next.is_some()
            && entry.next != entry.shape
            // An accessor's entry has a `next` too, and it is not a layout to move an object to.
            && entry.next != Known::ACCESSOR
            && entry.generation == self.protos)
            .then_some(entry)
    }

    /// Writes down that an object of this layout has no such property, anywhere above either.
    ///
    /// An absence's own entry has `next == shape`. An addition's entry keeps the absence too, so a
    /// read then a write of a missing name share one entry ([`Known::ABSENT`]).
    pub(crate) fn remember_absent(&mut self, shape: ShapeId, key: PropertyKey) {
        // A private symbol's answer is the object's own alone, which the table cannot tell.
        if !self.learnable(shape) || self.hidden_symbol(key) {
            return;
        }
        let generation = self.protos;
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        let at = Self::probe(shape, key);
        let held = &mut table[at];
        if held.shape == shape
            && held.key == key.word()
            && held.generation == generation
            && held.next.is_some()
            && held.next != shape
            && held.next != Known::ACCESSOR
        {
            held.flags |= Known::ABSENT;
            return;
        }
        *held = Known {
            shape,
            key: key.word(),
            holder: ObjectId::NONE,
            slot: 0,
            generation,
            next: shape,
            flags: Known::ABSENT,
        };
        Self::note_known_name(&mut self.known_young, &self.strings, at, key);
    }

    /// For the instruction profile, what the shared table held where a read missed it.
    #[inline]
    #[cfg(feature = "instr-profile")]
    pub(crate) fn table_state(&self, shape: ShapeId, key: PropertyKey) -> u32 {
        match self
            .known
            .as_ref()
            .map(|table| table[Self::probe(shape, key)])
        {
            Some(entry) if entry.shape == shape && entry.key == key.word() => 4,
            Some(entry) if entry.shape.is_some() => 5,
            _ => 6,
        }
    }

    /// What the table says about this layout and name in one probe.
    ///
    /// `Some(None)` is the absence, kept true by the prototype generation
    /// ([`Engine::nothing_holds`]).
    pub(crate) fn remembered_or_absent(
        &self,
        shape: ShapeId,
        key: PropertyKey,
    ) -> Option<Option<(ObjectId, u32)>> {
        let table = self.known.as_ref()?;
        let entry = table[Self::probe(shape, key)];
        if entry.shape != shape || entry.key != key.word() {
            return None;
        }
        if entry.flags & Known::ABSENT != 0 {
            return (entry.generation == self.protos).then_some(None);
        }
        if entry.next.is_some() {
            return None;
        }
        if entry.holder.is_none() || entry.generation == self.protos {
            return Some(Some((entry.holder, entry.slot)));
        }
        None
    }

    /// Which of [`Known::PRIMITIVE`] a value stands under, and the prototype its chain starts at.
    ///
    /// `undefined` and `null` have no chain, reading a property of either is a `TypeError`, not an
    /// absence, and an object is not a primitive, so both answer nothing.
    pub(crate) fn primitive_kind(&self, value: Value) -> Option<(ShapeId, ObjectId)> {
        let which = if value.is_number() {
            (Known::NUMBER, self.realm.number_prototype)
        } else if value.is_string() {
            (Known::STRING, self.realm.string_prototype)
        } else if value.is_bool() {
            (Known::BOOLEAN, self.realm.boolean_prototype)
        } else if value.is_symbol() {
            (Known::SYMBOL, self.realm.symbol_prototype)
        } else if value.is_bigint() {
            (Known::BIGINT, self.realm.bigint_prototype)
        } else {
            return None;
        };
        (!which.1.is_none()).then(|| (Known::PRIMITIVE[which.0], which.1))
    }

    /// Whether nothing on a primitive's prototype chain holds `key`.
    ///
    /// A string refuses, its `length` and indices are its own.
    pub(crate) fn nothing_holds_for_primitive(
        &mut self,
        start: ObjectId,
        key: PropertyKey,
    ) -> bool {
        if matches!(key, PropertyKey::Index(_)) || start.is_none() {
            return false;
        }
        let mut current = start;
        for _ in 0..PROTOTYPE_WALK {
            if current.is_none() {
                return true;
            }
            if self.answers_itself(current)
                || self.is_namespace(current)
                || self.typed_array_of(current).is_some()
                || self.exotic_own_property(current, key).is_some()
                || self.lazy_name(current, key)
                || self
                    .shapes
                    .lookup(self.objects.get(current).shape, key)
                    .is_some()
            {
                return false;
            }
            current = self.ordinary_prototype_of(current);
        }
        false
    }

    /// Whether nothing on `receiver`'s chain holds `key`, for any object of its layout.
    ///
    /// The mirror of [`Engine::inherited_slot`], refusing for the same reasons.
    pub(crate) fn nothing_holds(&mut self, receiver: ObjectId, key: PropertyKey) -> bool {
        matches!(self.inherited(receiver, key), Inherited::Nothing)
    }

    /// Adds `key` along an addition the table remembers, answering whether it did.
    ///
    /// For a site adding a field to objects of several starting layouts.
    pub(crate) fn add_remembered(&mut self, object: Value, key: PropertyKey, value: Value) -> bool {
        if !object.is_object() {
            return false;
        }
        let id = ObjectId::from_raw(object.as_handle());
        if !self.objects.get(id).extensible() || !self.layout_holds(id, key) {
            return false;
        }
        let before = self.objects.get(id).shape;
        let Some(entry) = self.remembered_addition(before, key) else {
            return false;
        };
        let (next, slot) = (entry.next, entry.slot);
        self.note_reshape(id);
        // A value the entry takes fits the field, otherwise the engine widens and reteaches it.
        if !entry.takes(value, |value| {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        }) {
            self.fit_field(next, value);
            self.remember_addition(before, key, next, slot);
        }
        let target = self.objects.get_mut(id);
        target.shape = next;
        target.set_slot(slot, value);
        true
    }

    /// [`Engine::add_remembered`] at a named site, whose line is taught the addition.
    ///
    /// Where the table answered before the body had lines (`bytecode::LazyTable`).
    pub(crate) fn add_remembered_at(
        &mut self,
        code: &Code,
        index: u32,
        object: Value,
        key: PropertyKey,
        value: Value,
    ) -> bool {
        if !object.is_object() {
            return false;
        }
        let id = ObjectId::from_raw(object.as_handle());
        let before = self.objects.get(id).shape;
        if !self.add_remembered(object, key, value) {
            return false;
        }
        if self.shapes.any_dictionary()
            && (!self.learnable(before) || !self.learnable(self.objects.get(id).shape))
        {
            return true;
        }
        let line = code.caches.line(index as usize);
        // A line of another addition is taught too, for a constructor shared by subclasses.
        let untaught = line.learned == Learned::Nothing
            || (line.learned == Learned::AddProp && line.shape != before);
        // A line holding an overwrite keeps it, the addition going to the site's other layouts.
        let overwrites = line.learned == Learned::Slot && self.jit.enabled;
        if code.caches.is_made() && (untaught || overwrites) {
            let after = self.objects.get(id).shape;
            let slot = self.shapes.get(after).location.slot;
            if untaught {
                self.relearn_addition(code, index, key, before, after, slot);
            } else {
                let addition = Cache {
                    key,
                    shape: before,
                    slot,
                    next: after,
                    holder: ObjectId::NONE,
                    generation: self.protos,
                    store: 0,
                    learned: Learned::AddProp,
                    ..line
                };
                code.note_addition(index, addition);
            }
        }
        true
    }

    /// Whether the shared table may remember what a read of `key` finds off this object.
    ///
    /// Where its names are its layout's, but not a sloppy function's `caller` and `arguments` or
    /// the names a typed array answers itself ([`Shape::VIEW`]).
    ///
    /// [`Shape::VIEW`]: crate::heap::shape::Shape::VIEW
    pub(crate) fn remembers_reads(&self, object: ObjectId, key: PropertyKey) -> bool {
        match *self.objects.get(object).data() {
            ObjectData::Function { .. } => {
                key != self.realm.keys.caller && key != self.realm.keys.arguments
            }
            ObjectData::Internal(_) => {
                self.typed_array_of(object).is_some() && self.ordinary_named(object, key)
            }
            // A map's or a set's entries are its table's, every name it has is its layout's.
            ObjectData::Table { .. } => !self.objects.get(object).lazy(),
            ref data => self.names_by_layout(data),
        }
    }

    /// Writes what a keyed read by name found into the shared table.
    ///
    /// So generated code answers the next `o[k]` (`Op::LoadKeyed`), a primitive under its kind's
    /// pseudo-layout ([`Known::PRIMITIVE`]).
    ///
    /// [`Known::PRIMITIVE`]: crate::engine::Known::PRIMITIVE
    pub(crate) fn remember_read(&mut self, object: Value, key: PropertyKey) {
        if !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_)) {
            return;
        }
        if !object.is_object() {
            let Some((shape, start)) = self.primitive_kind(object) else {
                return;
            };
            if key == self.length_key() {
                return;
            }
            if let Some((holder, slot)) = self.primitive_slot(start, key) {
                self.remember(shape, key, holder, slot);
            } else if self.nothing_holds_for_primitive(start, key) {
                self.remember_absent(shape, key);
            }
            return;
        }
        let id = ObjectId::from_raw(object.as_handle());
        if !self.remembers_reads(id, key) {
            return;
        }
        let shape = self.objects.get(id).shape;
        match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes.is_direct_data() => {
                self.remember(shape, key, ObjectId::NONE, location.slot);
            }
            // An own accessor is placed by the layout, with no holder and no generation.
            Some(location) if location.attributes.is_accessor() => {
                self.remember_getter(shape, key, ObjectId::NONE, location.slot);
            }
            Some(_) => {}
            None => match self.inherited(id, key) {
                Inherited::Data(holder, slot) => self.remember(shape, key, holder, slot),
                Inherited::Accessor(holder, slot)
                    if self.objects.get(holder).slot(slot).is_object() =>
                {
                    self.remember_getter(shape, key, holder, slot);
                }
                Inherited::Nothing => self.remember_absent(shape, key),
                Inherited::Accessor(..) | Inherited::Unknown => {}
            },
        }
    }

    /// Where a layout and a name land in the shared table, direct-mapped.
    #[inline]
    pub(crate) fn probe(shape: ShapeId, key: PropertyKey) -> usize {
        Self::probe_word(shape, key.word())
    }

    /// The entry what stores learn of `key` on `shape` is kept in, apart from what reads learn
    /// ([`rockjumper_jit::layout::KNOWN_STORE_SALT`]).
    pub(crate) fn store_probe(shape: ShapeId, key: PropertyKey) -> usize {
        (Self::probe(shape, key) + rockjumper_jit::layout::KNOWN_STORE_SALT as usize)
            & (KNOWN_SIZE - 1)
    }

    /// The same from the name's word, a multiply of the name plus the shape.
    ///
    /// So generated code folds the name's side.
    #[inline]
    pub(crate) fn probe_word(shape: ShapeId, name: u64) -> usize {
        (Self::probe_of_name(name).wrapping_add(shape.raw() as usize)) & (KNOWN_SIZE - 1)
    }

    /// The name's whole contribution to the probe, for a constant name.
    #[inline]
    pub(crate) fn probe_of_name(name: u64) -> usize {
        ((name.wrapping_mul(rockjumper_jit::layout::KNOWN_NAME_MIX) >> 33) as usize)
            & (KNOWN_SIZE - 1)
    }

    /// The shared table's address, made on first use and kept for the engine's life.
    ///
    /// Generated code may hold the address but re-reads every entry.
    pub(crate) fn known_table(&mut self) -> u64 {
        let table = self.known.get_or_insert_with(|| {
            vec![Known::EMPTY; KNOWN_SIZE]
                .into_boxed_slice()
                .try_into()
                .expect("sized above")
        });
        std::ptr::from_ref(table.as_ref()).cast::<Known>() as usize as u64
    }

    /// Teaches a site the layout transition an assignment made by adding the property.
    ///
    /// Only for exactly this layout plus this name, a fact about the two layouts.
    pub(crate) fn learn_addition(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        object: Value,
        key: PropertyKey,
        before: ShapeId,
    ) {
        // A function's addition is the table's to answer, since `Op::CheckPlain` takes no function.
        if let Some((after, slot)) = self.remember_write(object, key, before)
            && self
                .objects
                .get(ObjectId::from_raw(object.as_handle()))
                .data()
                .names_in_layout()
        {
            self.relearn_addition(code, index, key, before, after, slot);
        }
    }

    /// An addition a write made, written into the shared table, for a keyed write.
    ///
    /// As [`Engine::learn_addition`] for a named site. Symbols too (`Lowering::keyed_entry`).
    pub(crate) fn remember_write(
        &mut self,
        object: Value,
        key: PropertyKey,
        before: ShapeId,
    ) -> Option<(ShapeId, u32)> {
        if !object.is_object()
            || !matches!(key, PropertyKey::Name(_) | PropertyKey::Symbol(_))
            || before.is_none()
        {
            return None;
        }
        let id = ObjectId::from_raw(object.as_handle());
        let held = self.objects.get(id);
        let after = held.shape;
        if after == before
            || !held.extensible()
            || !self.layout_holds(id, key)
            || !self.store_cacheable(id, None)
        {
            return None;
        }
        if !self.shapes.holds(after) || !self.shapes.holds(before) {
            return None;
        }
        let shape = self.shapes.get(after);
        // A layout an object has to itself is not handed to another, as `Shapes::add` caches no
        // edge to one, or every object reaching `before` would take the first one's layouts.
        if shape.parent != before || shape.key != key || shape.unique() {
            return None;
        }
        let location = shape.location;
        if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
            return None;
        }
        // Nothing above may answer for the name itself.
        let mut at = self.ordinary_prototype_of(id);
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                break;
            }
            if self.answers_itself(at) || self.is_namespace(at) || self.typed_array_of(at).is_some()
            {
                return None;
            }
            at = self.ordinary_prototype_of(at);
        }
        if at.is_some() {
            return None;
        }
        self.remember_addition(before, key, after, location.slot);
        Some((after, location.slot))
    }

    /// The site's own line taught the addition `learn_addition` found, as it decides.
    pub(super) fn relearn_addition(
        &mut self,
        code: &Code,
        index: u32,
        key: PropertyKey,
        before: ShapeId,
        after: ShapeId,
        slot: u32,
    ) {
        if !self.learnable(before) || !self.learnable(after) {
            return;
        }
        // A line that learned the slot after this transition keeps it, so both are compiled.
        let held = code.caches.line(index as usize);
        if held.learned == Learned::Slot
            && held.shape == after
            && code.profile().is_some_and(|profile| {
                profile
                    .seen
                    .borrow()
                    .at(index)
                    .iter()
                    .any(|old| old.learned == Learned::AddProp && old.next == after)
            })
        {
            return;
        }
        let fresh = Cache {
            key,
            shape: before,
            slot,
            next: after,
            holder: ObjectId::NONE,
            generation: self.protos,
            // Not a slot that may be written through, the write this line describes is the one that
            // *makes* the slot, and every path that asks `writable` means the other kind.
            store: 0,
            learned: Learned::AddProp,
            ..held
        };
        // The slot `learn_site` taught from this very write is no layout the site met. Another
        // addition is, and goes to the site's seen layouts.
        if held.learned == Learned::Slot {
            code.caches.set(index as usize, fresh);
        } else {
            code.relearn(index, fresh);
        }
    }

    /// What a read of a proxy teaches its site, the handler's `get` trap ([`Learned::ProxyTrap`]).
    ///
    /// Kept with the line's old layouts where it learned something else
    /// (`Builder::split_proxy_get`).
    pub(crate) fn learn_proxy_trap(
        &self,
        code: &Code,
        index: u32,
        proxy: crate::heap::table::Proxy,
        shape: ShapeId,
    ) {
        // A body without its lines yet learns nothing (`bytecode::LazyTable`).
        if !code.caches.is_made() {
            return;
        }
        let entry = code.caches.line(index as usize);
        let found = (!proxy.revoked())
            .then(|| {
                let handler = self.objects.get(proxy.handler);
                if !matches!(*handler.data(), ObjectData::Ordinary { .. }) {
                    return None;
                }
                let get = self.realm.keys.get;
                let location = self
                    .shapes
                    .lookup(handler.shape, get)
                    .filter(|location| location.attributes.is_direct_data())?;
                let trap = handler.slot(location.slot).as_object().filter(|&trap| {
                    matches!(*self.objects.get(trap).data(), ObjectData::Function { .. })
                })?;
                Some((handler.shape, location.slot, trap))
            })
            .flatten();
        match found {
            Some((layout, slot, trap))
                if matches!(entry.learned, Learned::Nothing | Learned::ProxyTrap) =>
            {
                code.caches.set(
                    index as usize,
                    Cache {
                        learned: Learned::ProxyTrap,
                        shape: ShapeId::NONE,
                        next: layout,
                        slot,
                        holder: trap,
                        ..entry
                    },
                );
            }
            Some((layout, slot, trap)) => code.note_proxy_trap(
                index,
                Cache {
                    learned: Learned::ProxyTrap,
                    shape: ShapeId::NONE,
                    next: layout,
                    slot,
                    holder: trap,
                    ..entry
                },
            ),
            None => code.note_elsewhere(index, shape),
        }
    }

    /// Teaches a `#x in` site its answer for the object's layout.
    ///
    /// A name found is learned as a read of it learns it, the line both share. A layout without
    /// it is kept beside the line for the compiler, as a read's missing name is, except for an
    /// object that answers for itself and may refuse the next check.
    pub(crate) fn learn_private_in(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        object: ObjectId,
        key: PropertyKey,
        found: bool,
    ) {
        if found {
            self.learn_site(code, index, Value::from_object(object), key);
            return;
        }
        if !code.caches.is_made() || self.answers_itself(object) {
            return;
        }
        let shape = self.objects.get(object).shape;
        if !self.learnable(shape) {
            return;
        }
        code.note_absent(index, shape, key, self.protos);
    }

    /// Teaches a site where a property lives, where a slot can describe it.
    ///
    /// Only an own data property without exotic behavior, since a computed count or an accessor
    /// has no slot to hand back.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn learn_site(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        object: Value,
        key: PropertyKey,
    ) {
        // A body without its lines yet learns nothing (`bytecode::LazyTable`).
        if !code.caches.is_made() {
            return;
        }
        if self.shapes.any_dictionary()
            && object.is_object()
            && !self.learnable(
                self.objects
                    .get(ObjectId::from_raw(object.as_handle()))
                    .shape,
            )
        {
            return;
        }
        let entry = code.caches.line(index as usize);
        // A site that learned a proxy's trap meets something else, it is a mixed one from now on,
        // which the compiler reads the generic way ([`Code::note_elsewhere`]).
        if entry.learned == Learned::ProxyTrap {
            if object.is_object() {
                code.note_elsewhere(
                    index,
                    self.objects
                        .get(ObjectId::from_raw(object.as_handle()))
                        .shape,
                );
            }
            return;
        }
        // A line that learned an addition is taught again by an object that has the property. A
        // count met by the other count's receiver becomes both ([`Learned::Length`]).
        if matches!(entry.learned, Learned::ArrayLength | Learned::StringLength)
            && key == self.length_key()
        {
            let count = if object.is_string() {
                Learned::StringLength
            } else if object.is_object() {
                self.computed_length(ObjectId::from_raw(object.as_handle()), key)
            } else {
                Learned::Elsewhere
            };
            if matches!(count, Learned::ArrayLength | Learned::StringLength)
                && count != entry.learned
            {
                code.caches.set(
                    index as usize,
                    Cache {
                        learned: Learned::Length,
                        ..entry
                    },
                );
            }
            return;
        }
        let teachable = entry.learned.teachable() || entry.learned == Learned::AddProp;
        // A getter line is not one of them, the table covers such sites. What a receiver without
        // the getter finds there is still learned, a field as the table's way relearns the line
        // and an absence beside it.
        let beside = !teachable
            && entry.learned == Learned::Getter
            && entry.key == key
            && self.jit.enabled
            && object.is_object();
        if !teachable && !beside {
            return;
        }
        if crate::switches::trace_ic() {
            // With offset and source position.
            let name = self.strings.to_rust_string(code.name);
            let state = if entry.learned == Learned::Nothing {
                '0'
            } else if entry.polymorphic {
                'P'
            } else {
                '1'
            };
            let shape = if object.is_object() {
                self.objects
                    .get(ObjectId::from_raw(object.as_handle()))
                    .shape
                    .raw()
            } else {
                0
            };
            let pc = code.pc_using_cache(index);
            let at = pc
                .and_then(|pc| self.position_in(code, pc))
                .map_or_else(String::new, |held| {
                    format!(" at {}:{}:{}", held.file, held.line, held.column)
                });
            eprintln!(
                "[LoadIC in ~{}#{}+{}{at} ({state}->1) map=0x{shape:x}] {:?}",
                if name.is_empty() {
                    "(anonymous)".to_string()
                } else {
                    name
                },
                code.name.raw(),
                pc.map_or_else(|| format!("cache{index}"), |pc| pc.to_string()),
                key
            );
        }
        if !object.is_object() {
            if entry.learned == Learned::AddProp {
                return;
            }
            // A string's `length` is learned as a count, anything else on a primitive is noted as
            // such.
            if object.is_string() && key == self.length_key() {
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        learned: Learned::StringLength,
                        ..entry
                    },
                );
            } else if object.is_string()
                && let Some((holder, slot)) = self.primitive_slot(self.realm.string_prototype, key)
            {
                // A string method on the wrapperless prototype, read by the site on the string's
                // tag.
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        holder,
                        slot,
                        generation: self.protos,
                        learned: Learned::Primitive,
                        shape: ShapeId::NONE,
                        ..entry
                    },
                );
            } else if entry.learned == Learned::Nothing {
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        learned: Learned::Primitive,
                        ..entry
                    },
                );
            }
            return;
        }
        let id = ObjectId::from_raw(object.as_handle());
        // A proxy answers every read with its trap, no line describes it, and the site says it met
        // one (`Code::note_elsewhere`).
        if self.answers_itself(id) {
            if self.jit.enabled && !beside {
                code.note_elsewhere(index, self.objects.get(id).shape);
            }
            return;
        }
        if beside {
            // The getter's own layout is the line's, and one the record has is known. Asked
            // first, since the walk below is made at every read the line does not answer.
            let shape = self.objects.get(id).shape;
            if entry.next == shape || code.knows_beside(index, shape, self.protos) {
                return;
            }
        }
        #[cfg(feature = "instr-profile")]
        crate::profile::note_site(
            Rc::as_ptr(code) as usize + index as usize * 4096,
            self.objects.get(id).shape.raw(),
        );
        let exotic = self.exotic_own_property(id, key).is_some();
        // Where the name is, and what its field holds now, which a write straight to the slot has
        // to fit.
        let (location, fit) = if exotic {
            (None, crate::heap::shape::Fit::TAGGED)
        } else {
            let shape = self.objects.get(id).shape;
            self.shapes.lookup_fit(shape, key)
        };
        if entry.learned == Learned::AddProp
            && !location.is_some_and(|location| location.attributes.is_direct_data())
        {
            return;
        }
        // Beside a getter only a field or an absence is learned, the rest stays the table's.
        if beside
            && (exotic || location.is_some_and(|location| !location.attributes.is_direct_data()))
        {
            return;
        }
        match location {
            Some(location) if location.attributes.is_direct_data() => {
                let writable = location.attributes.is_writable()
                    && self.store_cacheable(id, Some(location.slot));
                let shape = self.objects.get(id).shape;
                self.remember(shape, key, ObjectId::NONE, location.slot);
                code.relearn(
                    index,
                    Cache {
                        key,
                        slot: location.slot,
                        // The site may have found this name on a prototype before, so the holder is
                        // cleared.
                        holder: ObjectId::NONE,
                        learned: Learned::Slot,
                        ..entry.with_shape(shape).storing(writable, fit)
                    },
                );
            }
            // An own accessor with a getter to call, guarded by the layout alone.
            Some(location)
                if location.attributes.is_accessor()
                    && self.layout_holds(id, key)
                    && self.is_callable(self.objects.get(id).slot(location.slot)) =>
            {
                let held = self.objects.get(id);
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        next: held.shape,
                        holder: ObjectId::from_raw(held.slot(location.slot).as_handle()),
                        slot: location.slot,
                        store: 0,
                        learned: Learned::OwnAccessor,
                        shape: ShapeId::NONE,
                        ..entry
                    },
                );
            }
            // Anything else computed, the site will never be a slot, and saying so once is what
            // keeps it from being looked up twice on every access forever after.
            Some(_) => code.caches.set(
                index as usize,
                Cache {
                    learned: Learned::Elsewhere,
                    ..entry
                },
            ),
            None if exotic => {
                let learned = self.computed_length(id, key);
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        learned,
                        ..entry
                    },
                );
            }
            // Not the object's own. Almost always it is a method on the prototype, and remembering
            // where is the difference between a method call and a walk up the chain.
            None => {
                // A typed array's `length` is the built-in getter's answer, while the getter is
                // built in.
                if !beside
                    && key == self.length_key()
                    && let Some((holder, slot)) = self.reads_view_length(id)
                {
                    // The receiver's layout rides in `next`, a line whose `shape` matches the
                    // receiver is read as a slot, which this is not.
                    let next = self.objects.get(id).shape;
                    code.caches.set(
                        index as usize,
                        Cache {
                            key,
                            next,
                            holder,
                            slot,
                            learned: Learned::ViewLength,
                            generation: self.protos,
                            ..entry
                        },
                    );
                    return;
                }
                if let Some((holder, slot)) = self.inherited_slot(id, key) {
                    let shape = self.objects.get(id).shape;
                    self.remember(shape, key, holder, slot);
                    code.relearn(
                        index,
                        Cache {
                            key,
                            slot,
                            holder,
                            generation: self.protos,
                            store: 0,
                            learned: Learned::Slot,
                            ..entry.with_shape(shape)
                        },
                    );
                    return;
                }
                // An inherited accessor, whose place is learned though its getter is no slot.
                if let Some((holder, slot)) = self.inherited_getter(id, key) {
                    let next = self.objects.get(id).shape;
                    // The table keeps every layout asked about, for getters each class defines.
                    self.remember_getter(next, key, holder, slot);
                    let fresh = Cache {
                        key,
                        next,
                        holder,
                        slot,
                        generation: self.protos,
                        store: 0,
                        learned: Learned::Getter,
                        shape: ShapeId::NONE,
                        ..entry
                    };
                    // Another layout's getter keeps the one the line held, as the table's way does.
                    if beside {
                        code.relearn(index, fresh);
                    } else {
                        code.caches.set(index as usize, fresh);
                    }
                    return;
                }
                // The name is nowhere, so the table remembers the absence by layout and name.
                if (beside || matches!(entry.learned, Learned::Nothing | Learned::Slot))
                    && self.table_answers(self.objects.get(id), key)
                    && self.nothing_holds(id, key)
                {
                    let shape = self.objects.get(id).shape;
                    self.remember_absent(shape, key);
                    // And the site's own record.
                    if self.jit.enabled {
                        code.note_absent(index, shape, key, self.protos);
                    }
                }
            }
        }
    }

    /// A setter without a getter, at a site writing through it, learned for the line.
    ///
    /// A line already holding it follows the layout its setter moves ([`Code::relearn`]).
    pub(crate) fn learn_setter_alone(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        receiver: ObjectId,
        key: PropertyKey,
    ) {
        // A body without its lines yet learns nothing (`bytecode::LazyTable`).
        if !code.caches.is_made() {
            return;
        }
        let entry = code.caches.line(index as usize);
        let again = entry.learned == Learned::Getter && entry.key == key;
        let next = self.objects.get(receiver).shape;
        if !self.learnable(next) {
            return;
        }
        // The same layout under the same prototypes finds the same accessor, nothing to walk.
        if again && entry.next == next && entry.generation == self.protos {
            return;
        }
        if !(entry.learned.teachable() || again)
            || !self.names_by_layout(self.objects.get(receiver).data())
        {
            return;
        }
        let Some((holder, slot)) = self.inherited_accessor(receiver, key) else {
            return;
        };
        if !self.is_callable(self.objects.get(holder).slot(slot + 1)) {
            return;
        }
        let fresh = Cache {
            key,
            next,
            holder,
            slot,
            generation: self.protos,
            store: 0,
            learned: Learned::Getter,
            shape: ShapeId::NONE,
            ..entry
        };
        if again {
            code.relearn(index, fresh);
        } else {
            code.caches.set(index as usize, fresh);
        }
    }

    /// Where a typed array finds its realm's own `length` getter, holder and slot.
    pub(super) fn reads_view_length(&mut self, object: ObjectId) -> Option<(ObjectId, u32)> {
        self.typed_array_of(object)?;
        let key = self.length_key();
        let getter = self.realm.typed_array_length;
        let mut current = self.ordinary_prototype_of(object);
        for _ in 0..PROTOTYPE_WALK {
            if current.is_none()
                || self.answers_itself(current)
                || self.exotic_own_property(current, key).is_some()
                || self.lazy_name(current, key)
            {
                return None;
            }
            let shape = self.objects.get(current).shape;
            if let Some(location) = self.shapes.lookup(shape, key) {
                let held = self.objects.get(current).slot(location.slot);
                let ours = location.attributes.is_accessor()
                    && held.is_object()
                    && held.as_handle() == getter.raw();
                return ours.then_some((current, location.slot));
            }
            current = self.ordinary_prototype_of(current);
        }
        None
    }

    /// Where a primitive's property lives on or above `proto`, when a site may remember it.
    pub(super) fn primitive_slot(
        &mut self,
        proto: ObjectId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        if proto.is_none() || matches!(key, PropertyKey::Index(_)) {
            return None;
        }
        let shape = self.objects.get(proto).shape;
        match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes.is_direct_data() => Some((proto, location.slot)),
            Some(_) => None,
            None => self.inherited_slot(proto, key),
        }
    }

    /// Where an inherited property lives, when the chain is one a site may remember.
    ///
    /// Every step must be ordinary, no self-answering object, exotic property or accessor. The
    /// chain staying as it is is [`Engine::protos`]'s to watch.
    ///
    /// [`Engine::protos`]: crate::engine::Engine::protos
    pub(crate) fn inherited_slot(
        &mut self,
        receiver: ObjectId,
        key: PropertyKey,
    ) -> Option<(ObjectId, u32)> {
        match self.inherited(receiver, key) {
            Inherited::Data(holder, slot) => Some((holder, slot)),
            _ => None,
        }
    }

    /// Which count an exotic site names, when it names one.
    pub(super) fn computed_length(&self, object: ObjectId, key: PropertyKey) -> Learned {
        if key != self.length_key() {
            return Learned::Elsewhere;
        }
        match *self.objects.get(object).data() {
            ObjectData::Array { .. } => Learned::ArrayLength,
            ObjectData::Primitive(value) if value.is_string() => Learned::StringLength,
            _ => Learned::Elsewhere,
        }
    }

    /// A property key as a value, for `ToPropertyKey` to leave on the stack.
    pub(crate) fn key_to_value(key: PropertyKey) -> Value {
        match key {
            PropertyKey::Index(index) => Value::from(index),
            PropertyKey::Name(id) => Value::string(id.raw()),
            PropertyKey::Symbol(id) | PropertyKey::Private(id) => Value::symbol(id.raw()),
        }
    }

    /// The strings object a tagged template hands its tag.
    ///
    /// Built once per site and kept, the specification requires the *same* object every time, so
    /// that a tag can use it as a key into a cache of its own.
    ///
    /// # Errors
    /// Only from defining the properties, which cannot fail on a fresh array.
    pub(crate) fn template_object(&mut self, code: &Rc<Code>, id: CodeId, index: u32) -> JsResult {
        if let Some(&existing) = self.template_objects.get(&(id.raw(), index)) {
            return Ok(Value::object(existing.raw()));
        }
        let Constant::TemplateStrings(parts) = &code.constants[index as usize] else {
            return self.throw_type("this constant is not a template");
        };
        let (cooked, raw) = (parts.cooked.clone(), parts.raw.clone());

        let to_values = |ids: &[StringId]| -> Vec<Value> {
            ids.iter()
                .map(|&id| {
                    if id.is_some() {
                        Value::string(id.raw())
                    } else {
                        Value::UNDEFINED
                    }
                })
                .collect()
        };
        let raw_array = self.new_array(to_values(&raw));
        let strings = self.new_array(to_values(&cooked));

        // `raw` is not enumerable and both arrays are frozen, since every evaluation shares them.
        let raw_key = self.key("raw");
        let attributes = Attributes::NONE;
        let property = Property::data(Value::object(raw_array.raw()), attributes);
        self.define_own_property(strings, raw_key, property)?;
        self.freeze_array(raw_array)?;
        self.freeze_array(strings)?;

        self.template_objects.insert((id.raw(), index), strings);
        self.young_templates.push(strings);
        Ok(Value::object(strings.raw()))
    }

    /// Makes every element and the length of an array unchangeable.
    pub(super) fn freeze_array(&mut self, array: ObjectId) -> JsResult<()> {
        self.in_root_scope(|engine| engine.freeze_array_inner(array))
    }

    pub(super) fn freeze_array_inner(&mut self, array: ObjectId) -> JsResult<()> {
        self.objects.get_mut(array).set_extensible(false);
        let keys = self.own_keys(array)?;
        self.root_keys(&keys);
        for key in keys {
            let Some(mut property) = self.get_own_property(array, key)? else {
                continue;
            };
            property.attributes = property.attributes.without(Attributes::CONFIGURABLE);
            if !property.is_accessor() {
                property.attributes = property.attributes.without(Attributes::WRITABLE);
            }
            self.define_own_property(array, key, property)?;
        }
        Ok(())
    }

    /// The scope `depth` links out from the running frame.
    pub(crate) fn scope_at(&self, depth: u16) -> ScopeId {
        let mut scope = self.frames.last().expect("a frame is running").scope;
        for _ in 0..depth {
            scope = self.scopes.get(scope).parent;
        }
        scope
    }

    /// Follows a module's forwarding address, if this slot has one.
    ///
    /// Only a module environment has any, so an empty list costs one length check.
    #[inline]
    pub(crate) fn follow_link(&self, scope: ScopeId, index: u32) -> (ScopeId, u32) {
        let links = self.scopes.get(scope).links();
        if links.is_empty() {
            return (scope, index);
        }
        match links.get(index as usize) {
            Some(link) if link.scope.is_some() => (link.scope, link.index),
            _ => (scope, index),
        }
    }

    /// The frame a direct `eval` is written in.
    fn direct_eval_frame(&self) -> Option<&crate::engine::Frame> {
        let at = self
            .eval_frame
            .or_else(|| self.frames.len().checked_sub(1))?;
        self.frames.get(at)
    }

    /// The names bound lexically around a direct `eval`, up to its variable environment.
    ///
    /// A block function in its text may not be given a `var` over them (Annex B.3.2.3).
    pub(crate) fn lexical_names_around_eval(&mut self) -> Vec<String> {
        let mut names = Vec::new();
        let Some(frame) = self.direct_eval_frame() else {
            return Vec::new();
        };
        let mut scope = frame.scope;
        while scope.is_some() {
            let held = self.scopes.get(scope);
            names.extend(held.info().lexical.iter().copied());
            if held.variable_environment() {
                break;
            }
            scope = held.parent;
        }
        names
            .into_iter()
            .map(|name| self.strings.to_rust_string(name))
            .collect()
    }

    /// The private names the running frame can see, as `#x` without the hash.
    pub(crate) fn visible_private_names(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        let Some(frame) = self.direct_eval_frame() else {
            return out;
        };
        let mut scope = frame.scope;
        while scope.is_some() {
            let held = self.scopes.get(scope);
            let (names, extra, parent) = (
                held.info().names.clone(),
                held.extra().to_vec(),
                held.parent,
            );
            for id in names.iter().chain(extra.iter().map(|(id, _)| id)) {
                if id.is_none() {
                    continue;
                }
                let text = self.strings.to_rust_string(*id);
                if let Some(rest) = text.strip_prefix('#') {
                    out.push(rest.to_string());
                }
            }
            scope = parent;
        }
        out
    }

    /// Where a name lives, when a `with` could be holding it.
    ///
    /// The same walk as `Engine::find_in_scopes`, except that an object environment answers by
    /// property lookup, and can run a program while doing so, which is why this one can throw.
    ///
    /// # Errors
    /// Whatever the object's `has` trap or its `Symbol.unscopables` getter throws. Whether a `with`
    /// opens anywhere on the chain from `scope` out, an object whose names can change under any
    /// read by name that passes it.
    pub(crate) fn chain_has_with(&self, mut scope: ScopeId) -> bool {
        while scope.is_some() {
            let held = self.scopes.get(scope);
            if held.object.is_some() {
                return true;
            }
            scope = held.parent;
        }
        false
    }

    /// Whether a direct `eval` ever gave a scope this name ([`Engine::names_added`]).
    ///
    /// What a `GetName` site asks before learning its name is the global's.
    pub(crate) fn name_ever_added(&self, key: PropertyKey) -> bool {
        matches!(key, PropertyKey::Name(name) if self.names_added.contains(&name))
    }

    /// Teaches a `GetName` site the slot its name was found in ([`Learned::NameSlot`]).
    ///
    /// Not past a `with`'s object, a module link, or a name an `eval` has given any scope.
    pub(crate) fn learn_name_slot(
        &self,
        code: &Code,
        index: u32,
        from: ScopeId,
        found: ScopeId,
        slot: u32,
        key: PropertyKey,
    ) {
        if self.name_ever_added(key) || self.follow_link(found, slot) != (found, slot) {
            return;
        }
        debug_assert!(
            !self.scopes.get(found).is_extra(slot),
            "a binding an `eval` added, of a name none has"
        );
        let (mut scope, mut hops) = (from, 0u8);
        while scope != found {
            let held = self.scopes.get(scope);
            // A binding past the chain's end is the realm's (`global_lexicals`), and not a hop's.
            let (false, Some(more), true) = (
                held.object.is_some(),
                hops.checked_add(1),
                held.parent.is_some(),
            ) else {
                return;
            };
            (scope, hops) = (held.parent, more);
        }
        let entry = code.caches.line(index as usize);
        code.caches.set(
            index as usize,
            Cache {
                key,
                shape: ShapeId::NONE,
                slot,
                holder: ObjectId::NONE,
                generation: self.name_epoch,
                store: hops,
                learned: Learned::NameSlot,
                ..entry
            },
        );
    }

    /// The value a `GetName` site's slot line names, while no `eval` has added a name.
    #[inline]
    pub(crate) fn name_slot(&self, entry: &Cache, mut scope: ScopeId) -> Option<Value> {
        if entry.learned != Learned::NameSlot || entry.generation != self.name_epoch {
            return None;
        }
        for _ in 0..entry.name_hops() {
            scope = self.scopes.get(scope).parent;
        }
        let value = self.scopes.get(scope).value_at(entry.slot);
        (!value.is_empty()).then_some(value)
    }

    pub(crate) fn lookup_name(&mut self, key: PropertyKey) -> JsResult<Option<Binding>> {
        let Some(frame) = self.frames.last() else {
            return Ok(None);
        };
        let scope = frame.scope;
        self.lookup_name_in(scope, key)
    }

    /// [`Engine::lookup_name`] from a given scope, for a compiled body without a frame.
    pub(crate) fn lookup_name_in(
        &mut self,
        mut scope: ScopeId,
        key: PropertyKey,
    ) -> JsResult<Option<Binding>> {
        let PropertyKey::Name(name) = key else {
            return Ok(None);
        };
        while scope.is_some() {
            let object = self.scopes.get(scope).object;
            if object.is_some() {
                if self.with_has_binding(object, key)? {
                    return Ok(Some(Binding::With(object)));
                }
            } else if let Some(slot) = self.scopes.get(scope).index_of(name) {
                return Ok(Some(Binding::Slot(scope, slot)));
            }
            scope = self.scopes.get(scope).parent;
        }
        // Past the chain, a `let` some other script declared at *its* top level, which is a binding
        // of the realm rather than a property of the global object.
        if let Some(&(scope, slot)) = self.realm.global_lexicals.get(&name) {
            return Ok(Some(Binding::Slot(scope, slot)));
        }
        Ok(None)
    }

    /// The interpreter's `GetName` from a scope a compiled body names, value and receiver.
    ///
    /// `type_of` makes a name that is nowhere `undefined`.
    pub(crate) fn name_from(
        &mut self,
        code: &Rc<Code>,
        scope: ScopeId,
        index: u32,
        type_of: bool,
    ) -> JsResult<(Value, Value)> {
        // The site's global line, read as `Engine::h_get_name` reads it, before the walk.
        let entry = code.caches.line(index as usize);
        if let Some(value) = self.name_slot(&entry, scope) {
            return Ok((value, Value::UNDEFINED));
        }
        if entry.learned == Learned::NameGlobal
            && entry.generation == self.name_epoch
            && !self.realm.exotic_global
        {
            let global = self.objects.get(self.realm.global);
            if global.shape == entry.shape {
                return Ok((global.slot(entry.slot), Value::UNDEFINED));
            }
        }
        let key = self.site_key(code, index);
        match self.lookup_name_in(scope, key)? {
            Some(Binding::Slot(found, slot)) => {
                self.learn_name_slot(code, index, scope, found, slot, key);
                let (held, at) = self.follow_link(found, slot);
                let value = self.scopes.get(held).value_at(at);
                if value.is_empty() {
                    let text = self.key_text(key);
                    return Err(self.error_from(
                        NativeError::Reference,
                        Message::AccessedUninitializedVariable,
                        &[&text],
                    ));
                }
                return Ok((value, Value::UNDEFINED));
            }
            Some(Binding::With(object)) => {
                if !self.has_property(object, key)? {
                    if type_of || !code.flags.contains(CodeFlags::STRICT) {
                        return Ok((Value::UNDEFINED, Value::object(object.raw())));
                    }
                    let text = self.key_text(key);
                    return Err(self.error_from(
                        NativeError::Reference,
                        Message::NotDefined,
                        &[&text],
                    ));
                }
                let value = self.get(object, key)?;
                return Ok((value, Value::object(object.raw())));
            }
            None => {}
        }
        let global = self.realm.global;
        let Some(value) = self.global_name(key)? else {
            if type_of {
                return Ok((Value::UNDEFINED, Value::UNDEFINED));
            }
            let text = self.key_text(key);
            return Err(self.error_from(NativeError::Reference, Message::NotDefined, &[&text]));
        };
        // Learned as the interpreter learns it, a data property of the global's own, past a chain
        // with no `with` in it, under the name epoch, of a name no `eval` has given a scope.
        if !self.realm.exotic_global
            && !self.name_ever_added(key)
            && !self.chain_has_with(scope)
            && let shape = self.objects.get(global).shape
            && let Some(location) = self.shapes.lookup(shape, key)
            && location.attributes.is_direct_data()
        {
            let entry = code.caches.line(index as usize);
            code.caches.set(
                index as usize,
                Cache {
                    key,
                    shape,
                    slot: location.slot,
                    holder: ObjectId::NONE,
                    generation: self.name_epoch,
                    store: 0,
                    learned: Learned::NameGlobal,
                    ..entry
                },
            );
        }
        Ok((value, Value::UNDEFINED))
    }

    /// `typeof value`, as the interpreter's `TypeOf` answers it.
    pub(crate) fn type_of_value(&mut self, value: Value) -> Value {
        let names = self.type_of_strings();
        let at = match value.type_of_index() {
            Some(at) => at as usize,
            None if self.is_html_dda(value) => 0,
            None if self.is_callable(value) => 7,
            None => 1,
        };
        Value::string(names[at].raw())
    }

    /// A top-level `let`, `const` or `class` some script declared, if this name is one.
    ///
    /// The global declarative record is asked before the global object.
    pub(crate) fn global_lexical_slot(&self, key: PropertyKey) -> Option<(ScopeId, u32)> {
        if self.realm.global_lexicals.is_empty() {
            return None;
        }
        let PropertyKey::Name(name) = key else {
            return None;
        };
        self.realm.global_lexicals.get(&name).copied()
    }

    /// Its value, with the dead zone reported as the `ReferenceError` it is.
    ///
    /// # Errors
    /// A `ReferenceError` for a binding that has not been initialized yet.
    pub(crate) fn global_lexical(&mut self, key: PropertyKey) -> JsResult<Option<Value>> {
        let Some((scope, slot)) = self.global_lexical_slot(key) else {
            return Ok(None);
        };
        let value = self.scopes.get(scope).value_at(slot);
        if value.is_empty() {
            let text = self.key_text(key);
            let error = self.error_from(
                NativeError::Reference,
                Message::AccessedUninitializedVariable,
                &[&text],
            );
            return Err(error);
        }
        Ok(Some(value))
    }

    /// `HasBinding` for the object environment record a `with` opens.
    ///
    /// The property must be there and not blocked by `Symbol.unscopables`.
    ///
    /// # Errors
    /// Whatever the lookups throw.
    pub(crate) fn with_has_binding(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<bool> {
        if !self.has_property(object, key)? {
            return Ok(false);
        }
        let unscopables_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Unscopables));
        let unscopables = self.get(object, unscopables_key)?;
        if !unscopables.is_object() {
            return Ok(true);
        }
        let blocked = self.get(ObjectId::from_raw(unscopables.as_handle()), key)?;
        Ok(!self.to_boolean(blocked))
    }

    // Property access through a value

    /// `value.key`, where `value` may be a primitive.
    ///
    /// A string's `length` and characters answer without allocating the wrapper object, which is
    /// what makes `s[i]` in a loop cheap.
    ///
    /// # Errors
    /// A `TypeError` for `null` and `undefined`, plus whatever a getter throws.
    /// What the text of a direct `eval` is allowed to contain, taken from where the call is.
    ///
    /// `eval("super.x")` is legal inside a method and a syntax error anywhere else, and the same
    /// goes for `new.target` and `super()`. The grammar cannot tell, the text arrives with no
    /// context of its own, so the caller has to say.
    pub(crate) fn eval_permissions(code: &Code, pc: usize) -> Ctx {
        let mut allowed = Ctx::empty().set(Ctx::STRICT, code.flags.contains(CodeFlags::STRICT));
        // An `eval` in an `eval`'s body is written where the outer one was, so its permissions pass
        // on.
        if let Some(outer) = code.eval_ctx {
            return outer.set(Ctx::STRICT, code.flags.contains(CodeFlags::STRICT));
        }
        // Allowed is what the code was compiled knowing, not whether it is a function body.
        if code.flags.contains(CodeFlags::SCRIPT) || !code.flags.contains(CodeFlags::IN_FUNCTION) {
            return allowed;
        }
        // Inside a function body, `new.target` means something, and so does `arguments`.
        allowed = allowed.with(Ctx::FUNCTION).with(Ctx::NEW_TARGET);
        // Except in a class field initializer, where the name is a syntax error however it is
        // written, the field's function is not one a program can see the `arguments` of.
        if code.flags.contains(CodeFlags::CLASS_FIELD) {
            allowed = allowed.with(Ctx::CLASS_FIELD);
        }
        // An `eval` in a default value may not declare `arguments`, but in an arrow's it may.
        if pc <= code.params_end as usize && !code.flags.contains(CodeFlags::ARROW) {
            allowed = allowed.with(Ctx::IN_PARAMETERS);
        }
        // What `super` means here, which the compiler knew, a home object in a method and in an
        // arrow written in one, a constructor to bind in a derived one's.
        if code.flags.contains(CodeFlags::HOME) {
            allowed = allowed.with(Ctx::SUPER_PROPERTY);
        }
        if code.flags.contains(CodeFlags::SUPER_CALL)
            && !code.flags.contains(CodeFlags::CLASS_FIELD)
        {
            allowed = allowed.with(Ctx::SUPER_CALL);
        }
        allowed
    }

    /// `RequireObjectCoercible`, done before a member access converts its key.
    ///
    /// So `null[key()]` throws without calling `key()` ([`Engine::load_from_nullish`]).
    ///
    /// # Errors
    /// A `TypeError` when the base is `null` or `undefined`, worded for the access.
    pub(crate) fn require_coercible(
        &mut self,
        base: Value,
        key: Value,
        access: Access,
    ) -> JsResult<()> {
        if !base.is_nullish() {
            return Ok(());
        }
        let error = match access {
            Access::Read => self.load_from_nullish(base, key),
            Access::Write => self.store_to_nullish(base, key),
            // `delete null[k]` converts its base to an object, and that is what refuses.
            Access::Delete => self.new_type_error(Message::UndefinedOrNullToObject, &[]),
        };
        Err(error)
    }

    /// The unchecked half of [`Api::get_on_value`](crate::Api::get_on_value).
    pub(crate) fn get_on_value(&mut self, value: Value, key: PropertyKey) -> JsResult {
        if value.is_object() {
            let object = ObjectId::from_raw(value.as_handle());
            if let Some(found) = self.dictionary_get(object, key) {
                return Ok(found);
            }
            return self.get_property(object, key, value);
        }
        if value.is_nullish() {
            let error = self.load_from_nullish(value, Self::key_to_value(key));
            return Err(error);
        }
        if value.is_string() {
            let id = StringId::from_raw(value.as_handle());
            let len = self.strings.len_of(id);
            match key {
                PropertyKey::Index(index) if index < len => {
                    let unit = self.strings.unit_at(id, index).unwrap_or(0);
                    let piece = self.strings.from_unit(unit);
                    return Ok(Value::string(piece.raw()));
                }
                PropertyKey::Name(name) if self.strings.equals_str(name, "length") => {
                    return Ok(Value::from(len));
                }
                _ => {}
            }
        }
        // Everything else goes through the prototype of the wrapper, without making one.
        let proto = self.primitive_prototype(value);
        if proto.is_none() {
            return Ok(Value::UNDEFINED);
        }
        self.get_property(proto, key, value)
    }

    /// `value.key = new_value`, where `value` may be a primitive.
    ///
    /// # Errors
    /// A `TypeError` for `null` and `undefined`, or for a failed write in strict mode.
    pub(crate) fn set_on_value(
        &mut self,
        value: Value,
        key: PropertyKey,
        new_value: Value,
        strict: bool,
    ) -> JsResult<()> {
        if value.is_nullish() {
            let error = self.store_to_nullish(value, Self::key_to_value(key));
            return Err(error);
        }
        // A primitive base still walks its chain, only the final ordinary write fails.
        let object = if value.is_object() {
            let object = ObjectId::from_raw(value.as_handle());
            if self.dictionary_set(object, key, new_value).is_some() {
                return Ok(());
            }
            object
        } else {
            self.to_object(value)?
        };
        let ok = self.set_property(object, key, new_value, value)?;
        if !ok && strict {
            return self.refuse_assign(object, value, key);
        }
        Ok(())
    }

    /// The prototype a primitive's properties come from.
    pub(crate) fn primitive_prototype(&self, value: Value) -> ObjectId {
        if value.is_string() {
            self.realm.string_prototype
        } else if value.is_number() {
            self.realm.number_prototype
        } else if value.is_bool() {
            self.realm.boolean_prototype
        } else if value.is_symbol() {
            self.realm.symbol_prototype
        } else if value.is_bigint() {
            self.realm.bigint_prototype
        } else {
            ObjectId::NONE
        }
    }

    /// How to name a key in a message.
    ///
    /// For a host too, which shows an uncaught error's own properties after its stack.
    pub fn key_text(&mut self, key: PropertyKey) -> String {
        self.door_key(key);
        match key {
            PropertyKey::Index(index) => index.to_string(),
            PropertyKey::Name(id) => self.strings.to_rust_string(id),
            PropertyKey::Symbol(_) => "a symbol".into(),
            PropertyKey::Private(id) => match self.symbols.get(id).description {
                Some(text) => self.strings.to_rust_string(text),
                None => "a private name".into(),
            },
        }
    }

    /// A symbol's description, `None` for a symbol made with none.
    pub fn symbol_description(&mut self, symbol: crate::heap::object::SymbolId) -> Option<String> {
        self.door_symbol(symbol);
        self.symbols
            .get(symbol)
            .description
            .map(|text| self.strings.to_rust_string(text))
    }

    /// Allocate a complete named layout, reusing the existing weak shape-cache lifecycle.
    pub(crate) fn object_from_constant(&mut self, code: &Code, index: u32) -> ObjectId {
        let Constant::Object { keys } = &code.constants[index as usize] else {
            unreachable!("an object initializer names an object descriptor")
        };
        let proto = self.realm.object_prototype;
        let entry = code.caches.line(index as usize);
        let shape = if entry.learned == Learned::ObjectLiteral && entry.holder == proto {
            entry.next
        } else {
            let root = self.root_shape(proto, crate::heap::object::capacity::literal(keys.len()));
            let mut shape = root;
            // Made before its values, which its instructions write next, each field holds nothing
            // until its first ([`crate::heap::shape::Rep::None`]).
            for &key in keys {
                shape = self.shapes.add(
                    shape,
                    PropertyKey::Name(key),
                    Attributes::DEFAULT,
                    crate::heap::shape::Fit::NONE,
                );
            }
            debug_assert!(
                !self.shapes.get(shape).unique(),
                "literal layouts must remain shareable"
            );
            code.caches.set(
                index as usize,
                Cache {
                    shape: root,
                    next: shape,
                    holder: proto,
                    learned: Learned::ObjectLiteral,
                    ..Cache::EMPTY
                },
            );
            shape
        };
        // Every field named and none written yet.
        let capacity = self.shapes.get(shape).capacity;
        let slots = capacity.slots();
        let empty = u8::try_from(keys.len()).map_or(slots, |count| count.min(slots));
        let made = self.alloc_object_filled(shape, ObjectData::ORDINARY, empty);
        if keys.len() > usize::from(capacity.slots()) {
            let slots = self.objects.get_mut(made).slots_mut();
            slots.resize(keys.len(), Value::UNDEFINED);
            slots.fill_front(keys.len(), Value::EMPTY);
        }
        made
    }

    /// Copies the immutable prefix into an independently owned buffer with room for the tail.
    pub(crate) fn array_from_constant(
        &mut self,
        code: &Code,
        index: u32,
        next: Option<crate::bytecode::Instr>,
    ) -> ObjectId {
        let Constant::Array(array) = &code.constants[index as usize] else {
            unreachable!("an array initializer names an array descriptor")
        };
        let crate::bytecode::ArrayConstant {
            values,
            capacity,
            kind,
            ..
        } = &**array;
        let shape = self.array_shape();
        let made = self.alloc_object(
            shape,
            ObjectData::Array {
                length: values.len() as u32,
            },
        );
        // A literal of only integers shares one run.
        if shares_literal(array, next) {
            let held = self.share_literal(code, index);
            // SAFETY: the run the literal made since the last collection, which emptied it, one no
            // sweep has freed.
            let run = unsafe { crate::heap::object::Elements::shared_at(held) };
            self.objects.get_mut(made).install_shared(run, *kind);
            return made;
        }
        // The run made with room for the whole literal and the constants copied straight in, under
        // the kind they were found to make.
        if crate::heap::object::raw_doubles() {
            self.literal_became(code, index, array);
        }
        self.objects.get_mut(made).install_dense_copy(
            values,
            *capacity as usize,
            array.made_kind(),
        );
        if crate::heap::object::raw_doubles() {
            self.array_sites.insert(
                (std::ptr::from_ref(code) as usize, LITERAL_SITE | index),
                made,
            );
        }
        made
    }

    /// What the array literal `index` made last became, noted on it (`ArrayConstant::became`).
    pub(super) fn literal_became(
        &self,
        code: &Code,
        index: u32,
        array: &crate::bytecode::ArrayConstant,
    ) {
        use crate::heap::object::kind;
        if let Some(&last) = self
            .array_sites
            .get(&(std::ptr::from_ref(code) as usize, LITERAL_SITE | index))
            && let Some(made) = self.objects.try_get(last)
            && kind::is_dense(made.elements_kind())
        {
            array.became.fetch_or(
                kind::classes(made.elements_kind()),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }

    /// The run literal `index` shares, made where it holds none since the last collection.
    pub(crate) fn share_literal(&mut self, code: &Code, index: u32) -> u64 {
        let Constant::Array(array) = &code.constants[index as usize] else {
            unreachable!("a shared literal names an array descriptor")
        };
        let held = array.shared.load(std::sync::atomic::Ordering::Relaxed);
        if held != 0 {
            return held;
        }
        let place = std::ptr::from_ref(self.objects.get(self.realm.array_prototype)).cast();
        let run = crate::heap::object::Elements::shared_for(place, &array.values).word();
        array
            .shared
            .store(run, std::sync::atomic::Ordering::Relaxed);
        self.shared_runs.push(std::ptr::from_ref(&array.shared));
        run
    }

    /// Appends rooted operand values to an array still being built.
    pub(crate) fn append_array_values(&mut self, array: ObjectId, start: usize, count: usize) {
        let object = self.objects.get_mut(array);
        if !object.dense_extend(&self.stack[start..start + count]) {
            // A spread before them took the run past the most a dense one holds, so it is a map.
            for at in start..start + count {
                let value = self.stack[at];
                self.array_push(array, value);
            }
            return;
        }
        let ObjectData::Array { length } = object.data_mut() else {
            unreachable!("a literal initializer receives an array")
        };
        *length += count as u32;
    }

    /// Appends to a dense array, which is what an array literal builds.
    pub(crate) fn array_push(&mut self, array: ObjectId, value: Value) {
        let object = self.objects.get_mut(array);
        // At the length, as `push` puts it, which a sparse array keeps, where its largest index
        // would be a walk of every one.
        let length = match *object.data() {
            ObjectData::Array { length } => length,
            _ => 0,
        };
        if !object.dense_push(value) {
            // A run at the most a dense one holds ([`crate::heap::object::MAX_DENSE`]) goes on as a
            // map, as a far write's does.
            if object.elements.is_dense() {
                object.make_elements_sparse();
            }
            match object.writable().view_mut() {
                ElementsMut::None => object.install_dense(vec![value]),
                ElementsMut::Sparse(map) => {
                    let next = length;
                    let element = crate::heap::object::SparseElement {
                        value,
                        setter: Value::EMPTY,
                        attributes: Attributes::DEFAULT,
                    };
                    map.insert(next, element);
                }
                ElementsMut::Dense(_) | ElementsMut::Doubles => {
                    unreachable!("a full run was made a map above")
                }
            }
        }
        if let ObjectData::Array { length } = self.objects.get_mut(array).data_mut() {
            *length += 1;
        }
    }

    /// Appends a spread's values in one run extension where the array is dense.
    pub(crate) fn array_extend(&mut self, array: ObjectId, values: &[Value]) {
        let target = self.objects.get_mut(array);
        if let ObjectData::Array { length } = *target.data()
            && target.elements.is_dense()
            && target.dense_len() == length as usize
            && target.dense_extend(values)
        {
            if let ObjectData::Array { length } = target.data_mut() {
                *length += values.len() as u32;
            }
            return;
        }
        for &value in values {
            self.array_push(array, value);
        }
    }

    /// The length of an array-like, from its own slot when it has one.
    ///
    /// # Errors
    /// Whatever reading `length` throws.
    pub(crate) fn length_of(&mut self, object: ObjectId) -> JsResult<u64> {
        if let ObjectData::Array { length } = *self.objects.get(object).data() {
            return Ok(u64::from(length));
        }
        let key = self.length_key();
        let value = self.get(object, key)?;
        self.to_length(value)
    }

    /// `CreateAsyncFromSyncIterator`, an iterator that answers with promises.
    ///
    /// # Errors
    /// Whatever reading the wrapper's own `next` throws, which is nothing.
    pub(crate) fn wrap_sync_iterator(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> JsResult<(Value, Value)> {
        let wrapper = self.new_object(self.realm.async_from_sync_iterator_prototype);
        self.set_internal_slot(wrapper, "syncIterator", iterator);
        self.set_internal_slot(wrapper, "syncNext", next);
        let value = Value::object(wrapper.raw());
        let next_key = self.realm.keys.next;
        let next = self.get(wrapper, next_key)?;
        Ok((value, next))
    }

    /// `GetIterator(obj, async)`, the async iterator, or a synchronous one wrapped as one.
    ///
    /// The wrapper lets `for await` run over an array, waiting for each promise in it.
    ///
    /// # Errors
    /// A `TypeError` if the object is not iterable either way, and whatever the methods throw.
    pub(crate) fn open_async_iterator(&mut self, iterable: Value) -> JsResult<(Value, Value)> {
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::AsyncIterator));
        let method = self.get_on_value(iterable, key)?;
        let (iterator, next) = self.async_iterator_from(iterable, method)?;
        if let Some(next) = next {
            return Ok((iterator, next));
        }
        let next_key = self.realm.keys.next;
        let next = self.get(ObjectId::from_raw(iterator.as_handle()), next_key)?;
        Ok((iterator, next))
    }

    /// The async iterator `method` makes of `iterable`, or a synchronous one's wrapper.
    ///
    /// The half of [`Engine::open_async_iterator`] after the method is read.
    ///
    /// # Errors
    /// As [`Engine::open_async_iterator`].
    pub(crate) fn async_iterator_from(
        &mut self,
        iterable: Value,
        method: Value,
    ) -> JsResult<(Value, Option<Value>)> {
        if method.is_nullish() {
            let (iterator, next) = self.open_iterator(iterable)?;
            let (iterator, next) = self.wrap_sync_iterator(iterator, next)?;
            return Ok((iterator, Some(next)));
        }
        if !self.is_callable(method) {
            let error = self.not_iterable(iterable);
            return Err(error);
        }
        // `%AsyncIteratorPrototype%[@@asyncIterator]` answers its receiver, so it is skipped.
        let own = self.realm.async_iterator_self;
        let iterator = if own.is_some() && method.as_handle() == own.raw() {
            iterable
        } else {
            self.call(method, iterable, &[])?
        };
        if !iterator.is_object() {
            return self.throw_type_error(Message::SymbolAsyncIteratorInvalid, &[]);
        }
        Ok((iterator, None))
    }

    /// `IteratorClose` for a normal completion, an iterator abandoned early is told so.
    ///
    /// So a generator's `finally` runs when a loop over it breaks.
    ///
    /// # Errors
    /// Whatever `return` throws, and a `TypeError` if it hands back a primitive.
    pub(crate) fn close_iterator(&mut self, iterator: Value) -> JsResult<()> {
        if !iterator.is_object() {
            return Ok(());
        }
        let object = ObjectId::from_raw(iterator.as_handle());
        let key = self.realm.keys.return_key;
        let hook = self.get(object, key)?;
        if hook.is_nullish() {
            return Ok(());
        }
        if !self.is_callable(hook) {
            let site = self.default_call_site(hook);
            return self.throw_type_error(Message::CalledNonCallable, &[&site]);
        }
        let result = self.call(hook, iterator, &[])?;
        // Worded two ways, the bytecode's naming the answer, a built-in's not.
        if !result.is_object() {
            if self.running_native.is_some() {
                return self.throw_type_error(Message::CalledOnNonObject, &["return"]);
            }
            let shown = self.describe(result);
            return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        }
        Ok(())
    }

    /// The same, for an iterator being abandoned *because* something threw.
    ///
    /// Whatever the close says is dropped, the reason for closing outranks anything the closing can
    /// report, and letting `return` replace the original exception would lose it.
    pub(crate) fn close_iterator_quietly(&mut self, iterator: Value) {
        if !iterator.is_object() {
            return;
        }
        let object = ObjectId::from_raw(iterator.as_handle());
        let key = self.realm.keys.return_key;
        let Ok(hook) = self.get(object, key) else {
            return;
        };
        if self.is_callable(hook) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "closing drops what return() says, because the error that closed it outranks it"
            )]
            let _ = self.call(hook, iterator, &[]);
        }
    }

    /// Whether `ArraySpeciesCreate` on a plain array of this realm makes one, from layouts alone.
    pub(crate) fn plain_array_species(&self, array: ObjectId) -> bool {
        // The realm's own array layout inherits from `Array.prototype` and has no property of its
        // own, a `constructor` among them, the layout says the first two questions, with no lookup.
        let shape = self.objects.get(array).shape;
        if shape.is_some() && shape == self.realm.array_shape {
            return self.untouched(Protected::ArrayConstructor)
                && self.untouched(Protected::ArraySpecies);
        }
        self.plain_species(
            array,
            self.realm.array_prototype,
            Protected::ArrayConstructor,
            Protected::ArraySpecies,
        )
    }

    /// The three species questions answered without asking the program ([`Engine::untouched`]).
    pub(super) fn plain_species(
        &self,
        object: ObjectId,
        prototype: ObjectId,
        constructor: Protected,
        species: Protected,
    ) -> bool {
        let shape = self.objects.get(object).shape;
        self.shapes.get(shape).proto == prototype
            && self
                .shapes
                .lookup(shape, self.realm.keys.constructor)
                .is_none()
            && self.untouched(constructor)
            && self.untouched(species)
    }

    /// Whether a promise's `constructor` and `Symbol.species` are still the realm's own.
    ///
    /// So the promise a `then` hands back is built without asking the program.
    pub(crate) fn plain_promise_species(&self, promise: ObjectId) -> bool {
        let shape = self.objects.get(promise).shape;
        if shape.is_some() && shape == self.realm.promise_shape {
            return self.untouched(Protected::PromiseConstructor)
                && self.untouched(Protected::PromiseSpecies);
        }
        self.plain_species(
            promise,
            self.realm.promise_prototype,
            Protected::PromiseConstructor,
            Protected::PromiseSpecies,
        )
    }

    /// Whether `object` is a realm-made iterator result with no `then` above it.
    pub(crate) fn plain_iter_result(&self, object: ObjectId) -> bool {
        let shape = self.objects.get(object).shape;
        if shape.is_none() || shape != self.realm.iter_result_shape {
            return false;
        }
        // Its own names are `value` and `done`, and above it is `Object.prototype` alone.
        self.object_prototype_thenless()
    }

    /// Whether `Object.prototype` has no `then` and nothing above it, per layout.
    pub(crate) fn object_prototype_thenless(&self) -> bool {
        let above = self.objects.get(self.realm.object_prototype).shape;
        if above.is_some() && self.realm.then_absent_at.get() == above {
            return true;
        }
        let absent = self.shapes.lookup(above, self.realm.keys.then).is_none()
            && self.shapes.get(above).proto.is_none();
        if absent {
            self.realm.then_absent_at.set(above);
        }
        absent
    }

    /// Whether no `then` can be read off `value`, so `Await` of it fulfills at once.
    pub(crate) fn never_thenable(&mut self, value: Value) -> bool {
        if !value.is_object() {
            return true;
        }
        let object = ObjectId::from_raw(value.as_handle());
        let held = self.objects.get(object);
        let shape = held.shape;
        if !matches!(*held.data(), ObjectData::Ordinary { .. }) || shape.is_none() {
            return false;
        }
        let key = self.realm.keys.then;
        if self.remembered_or_absent(shape, key) == Some(None) {
            return true;
        }
        if self.shapes.lookup(shape, key).is_some()
            || self.lazy_name(object, key)
            || !matches!(self.inherited(object, key), Inherited::Nothing)
        {
            return false;
        }
        self.remember_absent(shape, key);
        true
    }

    /// The watched-write count at which the realm's promise protectors were all untouched.
    ///
    /// What a walk over many promises asks once instead of [`Engine::untouched`] per promise.
    pub(crate) fn promise_protectors_at(&self) -> Option<u32> {
        let settled = self.watches.with(|watches| watches.settled());
        [
            Protected::PromiseThen,
            Protected::PromiseConstructor,
            Protected::PromiseSpecies,
        ]
        .into_iter()
        .all(|which| {
            self.untouched(which) && self.realm.protected_at[which as usize].get() == settled
        })
        .then_some(settled)
    }

    /// Whether reading `then` off `object` gives the realm's own.
    ///
    /// Decided by the layout every promise starts with.
    pub(crate) fn plain_promise_then(&self, object: ObjectId) -> bool {
        let shape = self.objects.get(object).shape;
        shape.is_some()
            && shape == self.realm.promise_shape
            && self.untouched(Protected::PromiseThen)
    }

    /// The layout a promise the realm makes starts with, noted where it is first made.
    pub(crate) fn promise_shape(&mut self) -> ShapeId {
        if self.realm.promise_shape.is_none() {
            // A promise's state is its data, nothing in its record.
            self.realm.promise_shape = self.root_shape(
                self.realm.promise_prototype,
                crate::heap::object::capacity::exactly(0),
            );
        }
        self.realm.promise_shape
    }

    /// The layout an async function's generator object is made with.
    pub(crate) fn async_object_shape(&mut self) -> ShapeId {
        if self.realm.async_object_shape.is_none() {
            // Its state is its data, and nothing is put on an object no program sees.
            self.realm.async_object_shape = self.root_shape(
                self.realm.async_generator_prototype,
                crate::heap::object::capacity::exactly(0),
            );
        }
        self.realm.async_object_shape
    }

    /// Whether a [`Protected`] property still holds what the realm put there.
    ///
    /// Found where it was last while its holder keeps that layout, looked up and remembered where
    /// not.
    #[inline]
    pub(crate) fn untouched(&self, which: Protected) -> bool {
        // While no watched slot was written since, it holds.
        let settled = self.watches.with(|watches| watches.settled());
        if self.realm.protected_at[which as usize].get() == settled {
            return true;
        }
        // Where the holder keeps the layout it was found in, the slot is the property's still and
        // its value decides, without the holder, the key and a symbol looked up afresh each time.
        let found = self.realm.protected[which as usize].get();
        if found.shape.is_some() {
            let held = self.objects.get(found.holder);
            if held.shape == found.shape {
                let holds = held.slot(found.slot) == found.expected;
                if holds {
                    self.note_constant(which, found.holder, found.slot, settled);
                }
                return holds;
            }
        }
        self.untouched_found(which)
    }

    /// Remembers that a [`Protected`] property holds the realm's value until a watched write.
    #[inline]
    pub(super) fn note_constant(
        &self,
        which: Protected,
        holder: ObjectId,
        slot: u32,
        settled: u32,
    ) {
        if self
            .watches
            .with(|watches| watches.constant(holder.raw(), slot))
        {
            self.realm.protected_at[which as usize].set(settled);
        }
    }

    /// [`Engine::untouched`] where the holder's layout moved, looked up and remembered again.
    #[inline(never)]
    pub(super) fn untouched_found(&self, which: Protected) -> bool {
        let realm = &self.realm;
        let species = || PropertyKey::Symbol(realm.symbol(WellKnown::Species));
        let (holder, key, expected, accessor) = match which {
            Protected::PromiseThen => (
                realm.promise_prototype,
                realm.keys.then,
                realm.promise_then,
                false,
            ),
            Protected::PromiseConstructor => (
                realm.promise_prototype,
                realm.keys.constructor,
                realm.promise_constructor,
                false,
            ),
            Protected::PromiseSpecies => (
                realm.promise_constructor,
                species(),
                realm.promise_species,
                true,
            ),
            Protected::ArrayConstructor => (
                realm.array_prototype,
                realm.keys.constructor,
                realm.array_constructor,
                false,
            ),
            Protected::ArraySpecies => (
                realm.array_constructor,
                species(),
                realm.array_species,
                true,
            ),
            Protected::RegExpConstructor => (
                realm.regexp_prototype,
                realm.keys.constructor,
                realm.regexp_constructor,
                false,
            ),
            Protected::RegExpSpecies => (
                realm.regexp_constructor,
                species(),
                realm.regexp_species,
                true,
            ),
            Protected::ArrayIterator => (
                realm.array_prototype,
                PropertyKey::Symbol(realm.symbol(WellKnown::Iterator)),
                realm.array_values,
                false,
            ),
            Protected::ArrayIteratorNext => (
                realm.array_iterator_prototype,
                realm.keys.next,
                realm.array_iterator_next,
                false,
            ),
            Protected::StringIterator => (
                realm.string_prototype,
                PropertyKey::Symbol(realm.symbol(WellKnown::Iterator)),
                realm.string_iterator_function,
                false,
            ),
            Protected::StringIteratorNext => (
                realm.string_iterator_prototype,
                realm.keys.next,
                realm.string_iterator_next,
                false,
            ),
            Protected::ArrayToString => (
                realm.array_prototype,
                realm.keys.to_string,
                realm.array_to_string,
                false,
            ),
            Protected::ArrayJoin => (
                realm.array_prototype,
                realm.keys.join,
                realm.array_join,
                false,
            ),
            Protected::FunctionToString => (
                realm.function_prototype,
                realm.keys.to_string,
                realm.function_to_string,
                false,
            ),
            Protected::ObjectValueOf => (
                realm.object_prototype,
                realm.keys.value_of,
                realm.object_value_of,
                false,
            ),
            Protected::StringValueOf => (
                realm.string_prototype,
                realm.keys.value_of,
                realm.string_value_of,
                false,
            ),
            Protected::StringToString => (
                realm.string_prototype,
                realm.keys.to_string,
                realm.string_to_string,
                false,
            ),
            Protected::TypedArrayIterator => (
                realm.typed_array_prototype,
                PropertyKey::Symbol(realm.symbol(WellKnown::Iterator)),
                realm.typed_array_values,
                false,
            ),
            Protected::SetIterator => (
                realm.set_prototype,
                PropertyKey::Symbol(realm.symbol(WellKnown::Iterator)),
                realm.set_values,
                false,
            ),
            Protected::SetIteratorNext => (
                realm.set_iterator_prototype,
                realm.keys.next,
                realm.set_iterator_next,
                false,
            ),
            Protected::MapIteratorNext => (
                realm.map_iterator_prototype,
                realm.keys.next,
                realm.map_iterator_next,
                false,
            ),
            Protected::IteratorSelf => (
                realm.iterator_prototype,
                PropertyKey::Symbol(realm.symbol(WellKnown::Iterator)),
                realm.iterator_self,
                false,
            ),
        };
        let shape = self.objects.get(holder).shape;
        let Some(location) = self.shapes.lookup(shape, key) else {
            return false;
        };
        let kind = if accessor {
            location.attributes.is_accessor()
        } else {
            location.attributes.is_direct_data()
        };
        if !kind {
            return false;
        }
        let expected = Value::object(expected.raw());
        if shape.is_some() {
            realm.protected[which as usize].set(crate::realm::Found {
                shape,
                slot: location.slot,
                holder,
                expected,
            });
        }
        let holds = self.objects.get(holder).slot(location.slot) == expected;
        if holds {
            let settled = self.watches.with(|watches| watches.settled());
            self.note_constant(which, holder, location.slot, settled);
        }
        holds
    }

    /// Whether an expression's species is this realm's untouched `RegExp`.
    ///
    /// Then building `split`'s splitter runs nothing a program could see.
    pub(crate) fn plain_regexp_species(&self, expression: ObjectId) -> bool {
        // The layout every expression the realm makes starts with inherits from its prototype and
        // has no `constructor`, only the two protected properties are left to ask, as of a promise.
        let shape = self.objects.get(expression).shape;
        if shape.is_some() && shape == self.realm.regexp_instance_shape {
            return self.untouched(Protected::RegExpConstructor)
                && self.untouched(Protected::RegExpSpecies);
        }
        self.plain_species(
            expression,
            self.realm.regexp_prototype,
            Protected::RegExpConstructor,
            Protected::RegExpSpecies,
        )
    }

    /// The dense run of a plain array whose run is its whole length.
    pub(crate) fn plain_dense_array(&self, array: ObjectId) -> Option<usize> {
        let held = self.objects.get(array);
        let ObjectData::Array { length } = *held.data() else {
            return None;
        };
        if !held.elements.is_dense() {
            return None;
        }
        let run = held.dense_len();
        if run != length as usize || !self.array_length_attributes(array).is_writable() {
            return None;
        }
        // A hole reads as nothing only while no prototype has an element.
        (self.plain_array_species(array) && self.jit.no_elements()).then_some(run)
    }

    /// `ArraySpeciesCreate`, the array a method like `map` or `slice` builds its answer in.
    ///
    /// So a subclass of `Array` gets back its own kind.
    ///
    /// # Errors
    /// A `TypeError` if the species is not a constructor, plus whatever the reads throw.
    pub(crate) fn array_species_create(
        &mut self,
        original: ObjectId,
        length: u64,
    ) -> JsResult<ObjectId> {
        self.array_species_result(original, length)
            .map(ArraySpeciesResult::object)
    }

    /// The same species operation, retaining its private-allocation proof for a copying loop.
    pub(crate) fn array_species_result(
        &mut self,
        original: ObjectId,
        length: u64,
    ) -> JsResult<ArraySpeciesResult> {
        // An array of the realm's own species, needs none of the reads.
        if matches!(*self.objects.get(original).data(), ObjectData::Array { .. })
            && self.plain_array_species(original)
        {
            return self
                .plain_array_of_length(length)
                .map(|object| ArraySpeciesResult {
                    object,
                    private: true,
                });
        }
        // Held here, since a copying method fills it with getters and traps between writes.
        if !self.is_array_value(Value::object(original.raw()))? {
            return self
                .plain_array_of_length(length)
                .map(|object| ArraySpeciesResult {
                    object,
                    private: true,
                });
        }
        let key = self.realm.keys.constructor;
        let mut constructor = self.get(original, key)?;
        // Another realm's own `Array` counts as none, so results stay in the asking realm.
        if self.is_constructor(constructor) {
            let owner = self.function_realm(ObjectId::from_raw(constructor.as_handle()));
            if owner != self.realm_index
                && let Some(realm) = self.realm_at(owner)
                && Value::object(realm.array_constructor.raw()) == constructor
            {
                constructor = Value::UNDEFINED;
            }
        }
        if constructor.is_object() {
            let species_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Species));
            let species = self.get(ObjectId::from_raw(constructor.as_handle()), species_key)?;
            constructor = if species.is_null() {
                Value::UNDEFINED
            } else {
                species
            };
        }
        if constructor.is_undefined() {
            return self
                .plain_array_of_length(length)
                .map(|object| ArraySpeciesResult {
                    object,
                    private: true,
                });
        }
        if !self.is_constructor(constructor) {
            return self.throw_type_error(Message::SpeciesNotConstructor, &[]);
        }
        let made = self.construct(constructor, &[Value::from(length)], constructor)?;
        if !made.is_object() {
            return self.throw_type_error(Message::SpeciesNotConstructor, &[]);
        }
        self.root(made);
        // Only this exact intrinsic may hand back a private result, no other constructor.
        let private = constructor == Value::object(self.realm.array_constructor.raw());
        Ok(ArraySpeciesResult {
            object: ObjectId::from_raw(made.as_handle()),
            private,
        })
    }

    /// `ArrayCreate(length)`, an ordinary array of that length, held for the caller.
    ///
    /// # Errors
    /// A `RangeError` for a length above `2 ** 32 - 1`.
    pub(super) fn plain_array_of_length(&mut self, length: u64) -> JsResult<ObjectId> {
        let Ok(length) = u32::try_from(length) else {
            return self.throw_range_error(Message::InvalidArrayLength, &[]);
        };
        let made = self.new_array_of_length(length);
        self.root_object(made);
        Ok(made)
    }

    /// `IsArray`, which sees through a proxy to whatever it wraps.
    ///
    /// # Errors
    /// A `TypeError` if a revoked proxy is asked.
    pub(crate) fn is_array_value(&mut self, value: Value) -> JsResult<bool> {
        self.is_array_for(value, "IsArray")
    }

    /// The same, a revoked proxy refused in the name of the asking operation.
    ///
    /// # Errors
    /// A `TypeError` for a revoked proxy.
    pub(crate) fn is_array_for(&mut self, value: Value, operation: &str) -> JsResult<bool> {
        if !value.is_object() {
            return Ok(false);
        }
        let mut at = ObjectId::from_raw(value.as_handle());
        loop {
            if self.objects.get(at).data().is_array() {
                return Ok(true);
            }
            let Some(proxy) = self.proxy_of(at) else {
                return Ok(false);
            };
            if proxy.revoked() {
                return self.throw_type_error(Message::ProxyRevoked, &[operation]);
            }
            at = proxy.target;
        }
    }

    /// `CreateListFromArrayLike` of property keys, a proxy's `ownKeys` answer, as a list.
    ///
    /// An element that is no key is refused as it is read, before any after it, as the
    /// specification orders it, and so before an answer claiming a length it never had grows the
    /// list.
    ///
    /// # Errors
    /// A `TypeError` if the value is not an object, naming the abstract operation, or for an
    /// element that is no key, a `RangeError` past the longest list, and whatever reading it
    /// throws.
    pub(crate) fn create_key_list_from_array_like(&mut self, value: Value) -> JsResult<Vec<Value>> {
        if !value.is_object() {
            return self.throw_type_error(Message::CalledOnNonObject, &["CreateListFromArrayLike"]);
        }
        let object = ObjectId::from_raw(value.as_handle());
        let length = self.length_of(object)?;
        let mut values = Vec::with_capacity(length.min(1024) as usize);
        for index in 0..length {
            // No list is longer than an array's elements can be.
            if index >= u64::from(crate::heap::object::MAX_DENSE) {
                return self.throw_range_error(Message::InvalidArrayLength, &[]);
            }
            let item = self.get_index(object, index)?;
            if !item.is_string() && !item.is_symbol() {
                let shown = self.describe(item);
                return self.throw_type_error(Message::NotPropertyName, &[&shown]);
            }
            self.push_rooted(&mut values, item);
        }
        Ok(values)
    }

    /// `CreateListFromArrayLike` for a call's arguments, which must fit the stack left.
    ///
    /// # Errors
    /// A `TypeError` if the value is not an object, naming the abstract operation, a `RangeError`
    /// for a list too long or past the stack left, and whatever reading it throws.
    pub(crate) fn create_argument_list(&mut self, value: Value) -> JsResult<Vec<Value>> {
        self.array_like_list(value, true)
    }

    /// Whether `count` arguments fit on the stack left.
    ///
    /// On wasm they live in the heap, so the default budget measures them, not the host's lower one.
    /// They go on the engine's stack, which a recursion of such calls grows a list at a time while
    /// the machine stack barely moves, so what it holds already counts against the same room, and
    /// against the heap's budget where that is less.
    ///
    /// # Errors
    /// The stack overflow `RangeError`.
    pub(crate) fn arguments_fit(&mut self, count: usize) -> JsResult<()> {
        if self.stack_floor != 0 && count > 4096 {
            let room = if cfg!(target_family = "wasm") {
                crate::engine::STACK_BUDGET
            } else {
                rockjumper_syntax::stack_here().saturating_sub(self.stack_floor)
            };
            let held = count.saturating_add(self.stack_top);
            if held.saturating_mul(8) > room.min(self.memory_budget()) {
                return self.throw_range_error(Message::StackOverflow, &[]);
            }
        }
        Ok(())
    }

    pub(super) fn array_like_list(&mut self, value: Value, on_stack: bool) -> JsResult<Vec<Value>> {
        if !value.is_object() {
            return self.throw_type_error(Message::CalledOnNonObject, &["CreateListFromArrayLike"]);
        }
        let object = ObjectId::from_raw(value.as_handle());
        let length = self.length_of(object)?;
        // No list is longer than an array's elements can be.
        if length > u64::from(crate::heap::object::MAX_DENSE) {
            return self.throw_range_error(Message::InvalidArrayLength, &[]);
        }
        if on_stack {
            self.arguments_fit(length as usize)?;
        }
        let mut values = Vec::with_capacity(length.min(1024) as usize);
        // A typed array's elements are read in place, since nothing runs between two reads.
        if let Some(view) = self.typed_array_of(object) {
            if self.read_elements(view, length as usize, &mut values) {
                return Ok(values);
            }
            for index in 0..length as usize {
                let item = self.read_element(view, index).unwrap_or(Value::UNDEFINED);
                self.push_rooted(&mut values, item);
            }
            return Ok(values);
        }
        for index in 0..length {
            // Every element is read through the object model, so a getter or a trap runs between
            // one and the next while the list so far is a Rust vector.
            let item = self.get_index(object, index)?;
            self.push_rooted(&mut values, item);
        }
        Ok(values)
    }

    /// `GetIterator`, the iterator object and its `next` method.
    ///
    /// # Errors
    /// A `TypeError` if the value is not iterable.
    pub(crate) fn open_iterator(&mut self, iterable: Value) -> JsResult<(Value, Value)> {
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        let method = self.get_on_value(iterable, key)?;
        let iterator = self.iterator_from(iterable, method)?;
        let next_key = self.realm.keys.next;
        let next = self.get(ObjectId::from_raw(iterator.as_handle()), next_key)?;
        Ok((iterator, next))
    }

    /// The iterator `@@iterator` makes of `iterable`, short where the method is the realm's.
    ///
    /// # Errors
    /// A `TypeError` where the method cannot be called or makes no object, and whatever it throws.
    pub(crate) fn iterator_from(&mut self, iterable: Value, method: Value) -> JsResult {
        if !self.is_callable(method) {
            let error = self.not_iterable(iterable);
            return Err(error);
        }
        let realm = &self.realm;
        let is = |intrinsic: ObjectId| intrinsic.is_some() && method.as_handle() == intrinsic.raw();
        let iterator = if is(realm.array_values) {
            let rooted = self.roots.len();
            let made = crate::builtins::array::make_array_iterator(
                self,
                iterable,
                crate::builtins::array::KIND_VALUE,
            );
            self.roots.truncate(rooted);
            made?
        } else if is(realm.iterator_self) {
            // Every generator is opened with it, without the native call path.
            iterable
        } else if is(realm.string_iterator_function) && iterable.is_string() {
            crate::builtins::string::make_string_iterator(self, iterable)?
        } else if is(realm.map_entries) {
            use crate::heap::ordered::{IterKind, TableKind};
            crate::builtins::collection::make_iterator(
                self,
                iterable,
                TableKind::Map,
                IterKind::Entry,
                "Map.prototype.entries",
            )?
        } else if is(realm.set_values) {
            use crate::heap::ordered::{IterKind, TableKind};
            crate::builtins::collection::make_iterator(
                self,
                iterable,
                TableKind::Set,
                IterKind::Value,
                "Set.prototype.values",
            )?
        } else {
            self.call(method, iterable, &[])?
        };
        if !iterator.is_object() {
            return self.throw_type_error(Message::SymbolIteratorInvalid, &[]);
        }
        Ok(iterator)
    }

    /// The same, with both halves rooted while the built-in that opened them runs.
    ///
    /// # Errors
    /// As [`Engine::open_iterator`].
    pub(crate) fn open_iterator_rooted(&mut self, iterable: Value) -> JsResult<(Value, Value)> {
        let (iterator, next) = self.open_iterator(iterable)?;
        self.root(iterator);
        self.root(next);
        Ok((iterator, next))
    }

    /// `{ value, done }`, which every iterator's `next` returns.
    pub(crate) fn iter_result(&mut self, value: Value, done: bool) -> Value {
        // Every `for…of` step builds one, so the layout is made once and reused.
        let shape = self.iter_result_shape();
        let made = self.alloc_object(shape, ObjectData::ORDINARY);
        let object = self.objects.get_mut(made);
        object.slots_mut()[0] = value;
        object.slots_mut()[1] = Value::bool(done);
        Value::object(made.raw())
    }

    /// The layout of `{value, done}`, rebuilt if collected.
    pub(crate) fn iter_result_shape(&mut self) -> ShapeId {
        if self.realm.iter_result_shape.is_some() {
            return self.realm.iter_result_shape;
        }
        let root = self.root_shape(
            self.realm.object_prototype,
            crate::heap::object::capacity::exactly(2),
        );
        let (value_key, done_key) = (self.realm.keys.value, self.realm.keys.done);
        let shape = self.add_any_field(root, value_key, Attributes::DEFAULT);
        let shape = self.add_any_field(shape, done_key, Attributes::DEFAULT);
        self.realm.iter_result_shape = shape;
        shape
    }

    /// Runs an iterator to exhaustion, which is what a spread does.
    ///
    /// # Errors
    /// Whatever the iterator throws. The same, for a caller that has already fetched the
    /// `Symbol.iterator` method and must not ask for it twice, `%TypedArray%.from` reads it once
    /// and a getter can count.
    ///
    /// # Errors
    /// Whatever the iterator throws.
    pub(crate) fn iterate_method_to_vec(
        &mut self,
        iterable: Value,
        method: Value,
    ) -> JsResult<Vec<Value>> {
        if !self.is_callable(method) {
            let error = self.not_iterable(iterable);
            return Err(error);
        }
        // Where the iterable's iteration is the realm's, the method found is that iteration's, and
        // what it yields is read where it lies.
        if let Some(values) = self.iterated_in_place(iterable)? {
            return Ok(values);
        }
        let iterator = self.call(method, iterable, &[])?;
        if !iterator.is_object() {
            return self.throw_type_error(Message::SymbolIteratorInvalid, &[]);
        }
        // The iterator and its `next` are held by nothing else for the whole of the walk below.
        self.root(iterator);
        let next_key = self.realm.keys.next;
        let next = self.get(ObjectId::from_raw(iterator.as_handle()), next_key)?;
        self.root(next);
        self.drain_iterator(iterator, next)
    }

    /// Whether walking a string by code point equals stepping its untouched iterator.
    pub(crate) fn string_iteration_is_the_realm_s(&self) -> bool {
        self.untouched(Protected::StringIterator) && self.untouched(Protected::StringIteratorNext)
    }

    /// The unchecked half of [`Api::iterate_to_vec`](crate::Api::iterate_to_vec).
    pub(crate) fn iterate_to_vec(&mut self, iterable: Value) -> JsResult<Vec<Value>> {
        if let Some(values) = self.iterated_in_place(iterable)? {
            return Ok(values);
        }
        let (iterator, next) = self.open_iterator_rooted(iterable)?;
        self.drain_iterator(iterator, next)
    }

    /// What iterating `iterable` yields, read where it lies where its iteration is the realm's,
    /// `None` where it is not.
    #[inline]
    fn iterated_in_place(&mut self, iterable: Value) -> JsResult<Option<Vec<Value>>> {
        // A string by code point, what its iterator would hand out one `{value, done}` at a time.
        if iterable.is_string() && self.string_iteration_is_the_realm_s() {
            return crate::builtins::string::code_points(
                self,
                StringId::from_raw(iterable.as_handle()),
            )
            .map(Some);
        }
        // A plain array with untouched elements is walked directly. The check is cheap and the
        // case is nearly every spread in a real program.
        if iterable.is_object()
            && let Some(values) = self.iterated_run(ObjectId::from_raw(iterable.as_handle()))
        {
            return Ok(Some(values.collect()));
        }
        // A set, or a set's or a map's iterator of keys or of values, off its table.
        if iterable.is_object()
            && let Some(values) = self.iterated_table(ObjectId::from_raw(iterable.as_handle()))
        {
            // The steps draining it counted, one a value.
            self.count_steps(values.len())?;
            return Ok(Some(values));
        }
        Ok(None)
    }

    /// `[...iterable]` onto `array` in one copy, where both are plain and dense.
    ///
    /// `false` where either is not so, and nothing done.
    pub(crate) fn append_array(&mut self, array: ObjectId, iterable: Value) -> bool {
        if !iterable.is_object() {
            return false;
        }
        let source = ObjectId::from_raw(iterable.as_handle());
        if source == array {
            return false;
        }
        if let Some(appended) = self.append_packed_run(array, source) {
            return appended;
        }
        let Some(values) = self.iterated_run(source) else {
            return false;
        };
        let copied: smallvec::SmallVec<[Value; 16]> = values.collect();
        self.extend_run(array, &copied)
    }

    /// `values` onto the end of `array`'s dense run in one extension, or `false`.
    pub(super) fn extend_run(&mut self, array: ObjectId, values: &[Value]) -> bool {
        let target = self.objects.get_mut(array);
        let ObjectData::Array { length } = *target.data() else {
            return false;
        };
        if !target.elements.is_dense()
            || target.dense_len() != length as usize
            || !target.dense_extend(values)
        {
            return false;
        }
        if let ObjectData::Array { length } = target.data_mut() {
            *length += values.len() as u32;
        }
        true
    }

    /// [`Engine::append_array`] of a set or a set's or map's key or value iterator.
    ///
    /// # Errors
    /// What counting the walk's steps throws, a budget run out, an interrupt.
    pub(crate) fn append_table(&mut self, array: ObjectId, iterable: Value) -> JsResult<bool> {
        if !iterable.is_object() {
            return Ok(false);
        }
        let source = ObjectId::from_raw(iterable.as_handle());
        let Some(values) = self.table_walked(source) else {
            return Ok(false);
        };
        if !self.extend_run(array, &values) {
            return Ok(false);
        }
        self.run_out(source);
        // The steps draining it counted, one a value.
        self.count_steps(values.len())?;
        Ok(true)
    }

    /// `Array.from(array)` of a plain array iterated the realm's way, copied in one go.
    pub(crate) fn array_of_iterated_run(&mut self, source: ObjectId) -> Option<ObjectId> {
        let held = self.objects.get(source);
        let of = held.elements_kind();
        if let ObjectData::Array { length } = *held.data()
            && let ElementsRef::Dense(values) = held.elements.view()
            && !crate::heap::object::kind::is_holey(of)
            && values.len() == length as usize
            && self.array_iteration_is_the_realm_s(source)
        {
            let (at, len) = (values.as_ptr(), values.len());
            let shape = self.array_shape();
            let made = self.alloc_object(shape, ObjectData::Array { length });
            // SAFETY: the source run is the array's, live and where it was, placing an object
            // allocates in the object cage alone, and no collection runs inside it.
            let values = unsafe { std::slice::from_raw_parts(at, len) };
            self.objects
                .get_mut(made)
                .install_dense_copy(values, len, of);
            return Some(made);
        }
        let values: smallvec::SmallVec<[Value; 16]> = self.iterated_run(source)?.collect();
        Some(self.new_array_of_slice(&values, crate::heap::object::kind::of_all(&values)))
    }

    /// [`Engine::append_array`] of a packed run copied word for word.
    ///
    /// `None` where the source is no such run.
    pub(super) fn append_packed_run(&mut self, array: ObjectId, source: ObjectId) -> Option<bool> {
        let held = self.objects.get(source);
        let ObjectData::Array { length } = *held.data() else {
            return None;
        };
        let of = held.elements_kind();
        let ElementsRef::Dense(values) = held.elements.view() else {
            return None;
        };
        if crate::heap::object::kind::is_holey(of)
            || values.len() != length as usize
            || !self.array_iteration_is_the_realm_s(source)
        {
            return None;
        }
        let (at, len) = (values.as_ptr(), values.len());
        // SAFETY: the source's run, live and where it was, it is another object's than the
        // target's, and growing the target's run allocates a new cell of the runs' cage and frees
        // the old one, neither of which is this. No collection runs in between.
        let values = unsafe { std::slice::from_raw_parts(at, len) };
        let target = self.objects.get_mut(array);
        let ObjectData::Array { length } = *target.data() else {
            return Some(false);
        };
        if !target.elements.is_dense()
            || target.dense_len() != length as usize
            || !target.dense_extend_of(values, of)
        {
            return Some(false);
        }
        if let ObjectData::Array { length } = target.data_mut() {
            *length += len as u32;
        }
        Some(true)
    }

    /// The arguments a spread call gathered, read from the compiler's own list, never iterated.
    pub(crate) fn spread_arguments(&self, list: Value) -> Vec<Value> {
        if !list.is_object() {
            return Vec::new();
        }
        let object = ObjectId::from_raw(list.as_handle());
        let length = match *self.objects.get(object).data() {
            ObjectData::Array { length } => length,
            _ => 0,
        };
        (0..length)
            .map(|at| {
                self.objects
                    .get(object)
                    .elements
                    .get(at)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(Value::UNDEFINED)
            })
            .collect()
    }

    /// `callee(...iterable)` with that one spread argument, made without the list a spread gathers.
    ///
    /// What `AppendSpread` and `CallSpread` do together, the iteration first and then the call, the
    /// arguments checked against the stack left as the interpreter's `CallSpread` checks them.
    ///
    /// # Errors
    /// Whatever iterating throws, a `RangeError` for more arguments than fit, and whatever the call
    /// throws.
    pub(crate) fn call_spread_of(
        &mut self,
        callee: Value,
        this: Value,
        iterable: Value,
    ) -> JsResult {
        let values = self.iterate_to_vec(iterable)?;
        self.arguments_fit(values.len())?;
        // Nothing the collector sees holds them from here, and the call may collect.
        let guard = self.root_all(&values);
        let result = self.call(callee, this, &values);
        self.unroot(guard);
        result
    }

    /// One step of a realm-made iterator by its own `next`, `None` at the end.
    ///
    /// Without the `{value, done}` that `next` would build ([`Engine::iterator_step_of`]).
    pub(crate) fn step_realm_iterator(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> Option<JsResult<Option<Value>>> {
        if let Some(held) = self.intrinsic_array_iterator(iterator, next) {
            // The native boundary is what normally lets a built-in's roots go. Reached this way,
            // the step's own are released here.
            let rooted = self.roots.len();
            let outcome = crate::builtins::array::array_iterator_step(self, held);
            self.roots.truncate(rooted);
            return Some(outcome);
        }
        if let Some(held) = self.intrinsic_string_iterator(iterator, next) {
            let rooted = self.roots.len();
            let outcome = crate::builtins::string::string_iterator_step(self, held);
            self.roots.truncate(rooted);
            return Some(outcome);
        }
        if let Some((held, kind)) = self.intrinsic_table_iterator(iterator, next) {
            return Some(Ok(self.table_iterator_item(held, kind)));
        }
        None
    }

    /// What a `next` answered, its `value`, or `None` where it says `done`.
    ///
    /// # Errors
    /// A `TypeError` for an answer that is no object, and whatever a getter of the result throws.
    pub(crate) fn step_result(&mut self, result: Value) -> JsResult<Option<Value>> {
        if !result.is_object() {
            let shown = self.describe(result);
            return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        }
        let object = ObjectId::from_raw(result.as_handle());
        // A realm-made result is read from its two slots, not by name.
        let held = self.objects.get(object);
        if held.shape.is_some() && held.shape == self.realm.iter_result_shape {
            let (value, done) = (held.slots()[0], held.slots()[1]);
            return Ok((!self.to_boolean(done)).then_some(value));
        }
        let (done_key, value_key) = (self.realm.keys.done, self.realm.keys.value);
        // A result of a program's own iterator, its layout one every step, read where the shared
        // table says its two data properties are. The walk otherwise, which teaches it.
        let read = |engine: &Self, key| {
            let held = engine.objects.get(object);
            let (holder, slot) = engine.remembered(held.shape, key)?;
            Some(if holder.is_none() {
                held.slot(slot)
            } else {
                engine.objects.get(holder).slot(slot)
            })
        };
        if let Some(done) = read(self, done_key) {
            if self.to_boolean(done) {
                return Ok(None);
            }
            if let Some(value) = read(self, value_key) {
                return Ok(Some(value));
            }
        }
        let guard = self.root(result);
        let stepped = (|| {
            let done = self.get(object, done_key)?;
            self.remember_read(result, done_key);
            if self.to_boolean(done) {
                return Ok(None);
            }
            let value = self.get(object, value_key)?;
            self.remember_read(result, value_key);
            Ok(Some(value))
        })();
        self.unroot(guard);
        stepped
    }

    /// Steps an open iterator until it says it is done.
    ///
    /// # Errors
    /// Whatever the iterator throws.
    pub(super) fn drain_iterator(&mut self, iterator: Value, next: Value) -> JsResult<Vec<Value>> {
        let mut out = Vec::new();
        // The caller holds `next` for the walk, classified once, not at every step.
        let step = self.prepare_rooted_callback(next);
        loop {
            if let Some(step) = self.step_realm_iterator(iterator, next) {
                let Some(value) = step? else { return Ok(out) };
                self.push_rooted(&mut out, value);
                self.count_step()?;
                self.gathered(out.len())?;
                continue;
            }
            let result = self.call_prepared_callback(&step, iterator, &[])?;
            // Held, not merely collected, since the next `next` call is a whole program.
            let Some(value) = self.step_result(result)? else {
                return Ok(out);
            };
            self.push_rooted(&mut out, value);
            self.count_step()?;
            self.gathered(out.len())?;
        }
    }

    /// Whether walking an array's elements directly equals stepping its iterator.
    ///
    /// Its prototype, `Symbol.iterator` and the iterator's `next` must be the realm's.
    pub(crate) fn array_iteration_is_the_realm_s(&self, object: ObjectId) -> bool {
        // The realm's own array layout needs neither walk nor lookup.
        let shape = self.objects.get(object).shape;
        if shape == self.realm.array_shape && shape.is_some() {
            return self.untouched(Protected::ArrayIterator)
                && self.untouched(Protected::ArrayIteratorNext);
        }
        if self.ordinary_prototype_of(object) != self.realm.array_prototype {
            return false;
        }
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        // And the array must not have one of *its own*. `a[Symbol.iterator] = function* () {…}`
        // shadows the prototype's, and `[...a]` and `f(...a)` have to use it.
        if self.shapes.lookup(shape, key).is_some() {
            return false;
        }
        // The two the realm put there, asked as protectors are, a layout compare and a slot read
        // each.
        self.untouched(Protected::ArrayIterator) && self.untouched(Protected::ArrayIteratorNext)
    }

    /// The run a plain array's iteration would read, its values or its doubles, where that
    /// iteration is the realm's and the run is the whole array. A hole in it is
    /// [`Value::EMPTY`] or [`crate::heap::object::HOLE_NAN`], and reads `undefined` because no
    /// prototype has an element.
    pub(crate) fn iterated_runs(&self, object: ObjectId) -> Option<(&[Value], &[u64])> {
        let held = self.objects.get(object);
        let ObjectData::Array { length } = *held.data() else {
            return None;
        };
        if !self.array_iteration_is_the_realm_s(object) {
            return None;
        }
        let (values, words): (&[Value], &[u64]) = match held.elements.view() {
            ElementsRef::Dense(values) => (values, &[]),
            ElementsRef::Doubles(words) => (&[], words),
            ElementsRef::None | ElementsRef::Sparse(_) => return None,
        };
        if values.len() + words.len() != length as usize
            || (crate::heap::object::kind::is_holey(held.elements_kind())
                && !self.jit.no_elements())
        {
            return None;
        }
        Some((values, words))
    }

    /// What iterating a plain array yields, read straight off its run.
    ///
    /// A hole reads `undefined` because no prototype has an element.
    pub(crate) fn iterated_run(
        &self,
        object: ObjectId,
    ) -> Option<impl Iterator<Item = Value> + '_> {
        let (values, words) = self.iterated_runs(object)?;
        let words = words
            .iter()
            .map(|&word| crate::heap::object::double_value(word));
        Some(values.iter().copied().chain(words).map(|value| {
            if value.is_empty() {
                Value::UNDEFINED
            } else {
                value
            }
        }))
    }

    /// A typed array's elements where its iteration is the realm's.
    pub(crate) fn iterated_typed(&self, object: ObjectId) -> Option<Vec<Value>> {
        let view = self.typed_iterated_view(object)?;
        let length = u32::try_from(self.view_length(view)).ok()?;
        (0..length)
            .map(|index| self.typed_element(object, index))
            .collect()
    }

    /// The view of a typed array whose iteration is the realm's ([`Engine::iterated_typed`]).
    pub(crate) fn typed_iterated_view(&self, object: ObjectId) -> Option<crate::heap::table::View> {
        let view = self.typed_array_of(object)?;
        if self.view_out_of_bounds(view) {
            return None;
        }
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        let prototype = self.ordinary_prototype_of(object);
        if !self.realm.typed_array_prototypes.contains(&prototype)
            || self
                .shapes
                .lookup(self.objects.get(object).shape, key)
                .is_some()
            || self
                .shapes
                .lookup(self.objects.get(prototype).shape, key)
                .is_some()
            || !self.untouched(Protected::TypedArrayIterator)
            || !self.untouched(Protected::ArrayIteratorNext)
        {
            return None;
        }
        Some(view)
    }

    /// The element an array holds at an index, when reading it is a slot read.
    ///
    /// `None` for a hole, an index past the run, a sparse array or a non-element index.
    pub(crate) fn dense_element(&self, object: ObjectId, index: u64) -> Option<Value> {
        let held = self.objects.get(object);
        if !held.data().is_array() {
            return None;
        }
        let index = usize::try_from(index).ok()?;
        match held.elements.view() {
            ElementsRef::Dense(values) => {
                values.get(index).copied().filter(|value| !value.is_empty())
            }
            ElementsRef::Doubles(words) => words
                .get(index)
                .filter(|&&word| word != crate::heap::object::HOLE_NAN)
                .map(|&word| crate::heap::object::double_value(word)),
            ElementsRef::None | ElementsRef::Sparse(_) => None,
        }
    }

    /// The element an `arguments` object holds, when reading it is a slot read.
    ///
    /// A mapped element reads its parameter's scope slot. `None` for anything else.
    pub(crate) fn arguments_element(&self, object: ObjectId, index: u32) -> Option<Value> {
        let held = self.objects.get(object);
        let ObjectData::Arguments { map } = *held.data() else {
            return None;
        };
        let values = held.elements.dense_values()?;
        let value = *values.get(index as usize)?;
        if value.is_empty() {
            return None;
        }
        if map == u32::MAX {
            return Some(value);
        }
        let Some(Internal::Arguments(mapped)) = self.internals.get(map as usize) else {
            return None;
        };
        match mapped.slots.get(index as usize).copied() {
            Some(slot) if slot != u32::MAX => self
                .scopes
                .get(mapped.scope)
                .values
                .get(slot as usize)
                .copied(),
            _ => Some(value),
        }
    }

    /// A keyed read that cannot allocate or call JavaScript, or `None`.
    ///
    /// An integer element, or a name the shared table answers ([`Engine::named_element`]).
    #[inline(never)]
    pub(crate) fn keyed_element(&self, object: Value, key: Value) -> Option<Value> {
        let Some(index) = key.as_int() else {
            // A string spelling an index keys an element, so no name is looked for.
            if key.is_string()
                && let Some(index) = self.spelled_index(StringId::from_raw(key.as_handle()))
            {
                return self.keyed_element(object, Value::int(index));
            }
            return self.named_element(object, self.literal_key(key).unwrap_or(key));
        };
        if index < 0 {
            return None;
        }
        if object.is_string() {
            let unit = self
                .strings
                .single_at(StringId::from_raw(object.as_handle()), index as u32);
            return unit.map(Value::from_bits);
        }
        if !object.is_object() {
            return None;
        }
        let object = ObjectId::from_raw(object.as_handle());
        self.dense_element(object, index as u64)
            .or_else(|| self.arguments_element(object, index as u32))
            .or_else(|| self.typed_element(object, index as u32))
            .or_else(|| self.sparse_element(object, index as u32))
            .or_else(|| self.plain_element(object, index as u32))
    }

    /// An index of an ordinary object or array, answered by a slot or nothing.
    pub(crate) fn plain_element(&self, object: ObjectId, index: u32) -> Option<Value> {
        let held = self.objects.get(object);
        if !matches!(
            *held.data(),
            ObjectData::Ordinary { .. } | ObjectData::Array { .. }
        ) {
            return None;
        }
        match held.elements.view() {
            ElementsRef::Dense(values) => {
                if let Some(&value) = values.get(index as usize)
                    && !value.is_empty()
                {
                    return Some(value);
                }
            }
            ElementsRef::Doubles(words) => {
                if let Some(&word) = words.get(index as usize)
                    && word != crate::heap::object::HOLE_NAN
                {
                    return Some(crate::heap::object::double_value(word));
                }
            }
            // A present sparse element is `sparse_element`'s, or an accessor's and the long way's.
            ElementsRef::Sparse(map) => {
                if map.contains_key(&index) {
                    return None;
                }
            }
            ElementsRef::None => {}
        }
        let mut above = self.shapes.get(held.shape).proto;
        for _ in 0..PROTOTYPE_WALK {
            if above.is_none() {
                return Some(Value::UNDEFINED);
            }
            if !self.ordinary_indexed(above) {
                return None;
            }
            let proto = self.objects.get(above);
            if !proto.elements.is_empty() {
                return None;
            }
            above = self.shapes.get(proto.shape).proto;
        }
        None
    }

    /// A data element of a sparse map, read with one probe.
    pub(crate) fn sparse_element(&self, object: ObjectId, index: u32) -> Option<Value> {
        let held = self.objects.get(object);
        if !matches!(
            *held.data(),
            ObjectData::Ordinary { .. } | ObjectData::Array { .. }
        ) {
            return None;
        }
        let ElementsRef::Sparse(map) = held.elements.view() else {
            return None;
        };
        let element = map.get(&index)?;
        (!element.attributes.is_accessor()).then_some(element.value)
    }

    /// `{[key]: value}` for compiled code whose operands its caller roots.
    pub(crate) fn define_computed_field(
        &mut self,
        object: ObjectId,
        key: Value,
        value: Value,
    ) -> JsResult<()> {
        let key = self.to_property_key(key)?;
        self.create_data_property_or_throw(object, key, value)?;
        Ok(())
    }

    /// [`Engine::keyed_element`] at an interpreter site, noting what answered off the dense run.
    ///
    /// [`Code::SAW_TYPED`], [`Code::SAW_STRING`], [`Code::SAW_EXOTIC`].
    #[inline(never)]
    pub(crate) fn keyed_element_at(
        &self,
        code: &Code,
        next: *const crate::bytecode::Instr,
        object: Value,
        key: Value,
    ) -> Option<Value> {
        let Some(at) = key.as_int().filter(|&at| at >= 0) else {
            code.note_before(next, Code::SAW_EXOTIC);
            return self.named_element(object, self.literal_key(key).unwrap_or(key));
        };
        // `s[i]`, a string's unit, which compiled code reads where it is while that is all the site
        // has met.
        if object.is_string() {
            let unit = self
                .strings
                .single_at(StringId::from_raw(object.as_handle()), at as u32);
            code.note_before(
                next,
                if unit.is_some() {
                    Code::SAW_STRING
                } else {
                    Code::SAW_EXOTIC
                },
            );
            return unit.map(Value::from_bits);
        }
        if !object.is_object() {
            code.note_before(next, Code::SAW_EXOTIC);
            return None;
        }
        let object = ObjectId::from_raw(object.as_handle());
        if let Some(value) = self.dense_element(object, at as u64) {
            let held = self.objects.get(object);
            code.note_dense_before(next, held.elements_kind());
            if held.holds_shared_run() {
                code.note_before(next, Code::SAW_SHARED);
            }
            return Some(value);
        }
        if let Some(value) = self.typed_element(object, at as u32) {
            if let Some(kind) = self.view_kind(object) {
                code.note_kind_before(next, kind);
            }
            return Some(value);
        }
        // A sparse map's own data element, the interpreter's probe, and compiled code's, which this
        // site's bit sends to the engine.
        if let Some(value) = self.sparse_element(object, at as u32) {
            code.note_before(next, Code::SAW_EXOTIC);
            return Some(value);
        }
        // A hole of an array's run, or an index past it, what the prototypes answer, which compiled
        // code gives as `undefined` while they have no elements.
        let held = self.objects.get(object);
        let holey = held.data().is_array() && held.elements.is_dense();
        if holey {
            code.note_dense_before(next, held.elements_kind());
        }
        code.note_before(
            next,
            if holey {
                Code::SAW_HOLE
            } else {
                Code::SAW_EXOTIC
            },
        );
        self.arguments_element(object, at as u32)
    }

    /// The element kind of a typed array, as `ElementKind` numbers it.
    pub(crate) fn view_kind(&self, object: ObjectId) -> Option<u8> {
        let ObjectData::Internal(slot) = *self.objects.get(object).data() else {
            return None;
        };
        self.view_slot(slot).map(|view| view.kind as u8)
    }

    /// An element read in the dispatch loop, noting what answered where the loop writes feedback.
    #[inline(always)]
    pub(crate) fn element_read<const NOTE: bool>(
        &mut self,
        code: &Code,
        next: *const crate::bytecode::Instr,
        object: Value,
        index: Value,
    ) -> Option<Value> {
        if !index.is_int()
            && let Some(value) = self.keyed_site_read(code, next, object, index)
        {
            return Some(value);
        }
        if NOTE {
            self.keyed_element_at(code, next, object, index)
        } else {
            self.keyed_element(object, index)
        }
    }

    /// The name an `undefined`, `null` or boolean key reads as.
    #[inline]
    pub(crate) fn literal_key(&self, key: Value) -> Option<Value> {
        let at = if key.is_undefined() {
            0
        } else if key.is_null() {
            1
        } else if key.is_bool() {
            if key.as_bool() { 2 } else { 3 }
        } else {
            return None;
        };
        match self.realm.keys.literals[at] {
            PropertyKey::Name(name) => Some(Value::string(name.raw())),
            _ => None,
        }
    }

    /// The key a keyed access by a string or symbol names, the string's own identity.
    #[inline]
    pub(crate) fn key_as_found(key: Value) -> Option<PropertyKey> {
        if key.is_string() {
            Some(PropertyKey::Name(StringId::from_raw(key.as_handle())))
        } else if key.is_symbol() {
            Some(PropertyKey::Symbol(
                crate::heap::object::SymbolId::from_raw(key.as_handle()),
            ))
        } else {
            None
        }
    }

    /// `object[key]` by a name the shared table answers, as compiled code's keyed read.
    #[inline(never)]
    pub(crate) fn named_element(&self, object: Value, key: Value) -> Option<Value> {
        if !object.is_object() {
            return None;
        }
        let name = Self::key_as_found(key)?;
        let id = ObjectId::from_raw(object.as_handle());
        if !self.ordinary_named(id, name) {
            return None;
        }
        let held = self.objects.get(id);
        Some(match self.remembered_or_absent(held.shape, name)? {
            Some((holder, slot)) => {
                if holder.is_none() {
                    held.slot(slot)
                } else {
                    self.objects.get(holder).slot(slot)
                }
            }
            None => Value::UNDEFINED,
        })
    }

    /// `object[name]` on a plain object the table missed, in one walk, then remembered.
    ///
    /// `None` for an accessor, an exotic object or anything else.
    pub(crate) fn named_element_walked(&mut self, object: Value, key: Value) -> Option<Value> {
        if !object.is_object() {
            return None;
        }
        let name = if key.is_string() {
            let text = StringId::from_raw(key.as_handle());
            if !self.strings.is_canonical(text) {
                return None;
            }
            if !self.strings.is_name(text) {
                if self.string_as_index(text).is_some() {
                    return None;
                }
                self.strings.note_name(text);
            }
            PropertyKey::Name(text)
        } else {
            Self::key_as_found(key).filter(|key| matches!(key, PropertyKey::Symbol(_)))?
        };
        let id = ObjectId::from_raw(object.as_handle());
        let held = self.objects.get(id);
        if !self.remembers_reads(id, name)
            || !self.ordinary_named(id, name)
            || self.lazy_name(id, name)
        {
            return None;
        }
        let shape = held.shape;
        match self.shapes.lookup(shape, name) {
            Some(location) if location.attributes.is_direct_data() => {
                self.remember(shape, name, ObjectId::NONE, location.slot);
                Some(self.objects.get(id).slot(location.slot))
            }
            Some(_) => None,
            None => match self.inherited(id, name) {
                Inherited::Data(holder, slot) => {
                    self.remember(shape, name, holder, slot);
                    Some(self.objects.get(holder).slot(slot))
                }
                Inherited::Nothing => {
                    self.remember_absent(shape, name);
                    Some(Value::UNDEFINED)
                }
                Inherited::Accessor(..) | Inherited::Unknown => None,
            },
        }
    }

    /// `object[key] = value` adding a property by a non-canonical string's twin, where the object
    /// and everything above it are plain objects that leave the name to their layouts.
    ///
    /// The general write's own way for such a chain, in one walk, and taught to the shared table
    /// as it is. `false` for anything else, which the general write takes.
    pub(crate) fn add_by_twin(&mut self, object: Value, key: Value, value: Value) -> bool {
        if !object.is_object() || !key.is_string() {
            return false;
        }
        let text = StringId::from_raw(key.as_handle());
        if self.strings.is_canonical(text) {
            return false;
        }
        let Some(name) = self.name_twin(text) else {
            return false;
        };
        let key = PropertyKey::Name(name);
        let id = ObjectId::from_raw(object.as_handle());
        let held = self.objects.get(id);
        let before = held.shape;
        if !matches!(held.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
            || !held.extensible()
            || held.prototype()
            || held.watched()
            || self.has_lazy(id)
            || self.shapes.is_dictionary(before)
        {
            return false;
        }
        // Every link above plain too, so the name is its layout's or nobody's.
        let mut at = self.shapes.get(before).proto;
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                break;
            }
            let link = self.objects.get(at);
            if !matches!(link.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
                || self.has_lazy(at)
            {
                return false;
            }
            at = self.shapes.get(link.shape).proto;
        }
        if at.is_some() || !self.addition_holds(before, key) {
            return false;
        }
        self.add_named(id, key, Property::data(value, Attributes::DEFAULT));
        self.remember_write(object, key, before);
        true
    }

    /// `object[key]` by a non-canonical string through its twin.
    ///
    /// An own slot is remembered ([`Engine::remember_read`]).
    #[inline(never)]
    pub(crate) fn element_by_text(&mut self, object: Value, key: Value) -> Option<Value> {
        if !key.is_string() || !object.is_object() {
            return None;
        }
        let text = StringId::from_raw(key.as_handle());
        if self.strings.is_canonical(text) {
            return None;
        }
        let name = self.name_twin(text)?;
        let key = PropertyKey::Name(name);
        let id = ObjectId::from_raw(object.as_handle());
        if !self.ordinary_named(id, key) {
            return None;
        }
        let held = self.objects.get(id);
        let shape = held.shape;
        // Remembered for the kinds `remember_read` remembers for, a layout is no identity, and the
        // table's answer is read by the layout alone.
        let rememberable = self.remembers_reads(id, key);
        match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes.is_direct_data() => {
                if rememberable {
                    self.remember(shape, key, ObjectId::NONE, location.slot);
                }
                Some(self.objects.get(id).slot(location.slot))
            }
            Some(_) => None,
            // What the shared table forgot is walked for and remembered, as for a canonical key.
            None => self
                .named_element(object, Value::string(name.raw()))
                .or_else(|| self.named_element_walked(object, Value::string(name.raw()))),
        }
    }

    /// `key in object` for a name the shared table answers (`Op::HasMegamorphic`).
    #[inline]
    pub(crate) fn has_named(&self, object: Value, key: Value) -> Option<bool> {
        if !object.is_object() {
            return None;
        }
        let name = Self::key_as_found(key)?;
        let id = ObjectId::from_raw(object.as_handle());
        if !self.ordinary_named(id, name) {
            return None;
        }
        Some(
            self.remembered_or_absent(self.objects.get(id).shape, name)?
                .is_some(),
        )
    }

    /// `object[key] = value` by a name the shared table answers, else the general write.
    ///
    /// [`Engine::add_remembered`] and [`Engine::write_own_writable`].
    #[inline(never)]
    pub(crate) fn set_named_element(&mut self, object: Value, key: Value, value: Value) -> bool {
        let Some(name) = Self::key_as_found(key) else {
            return false;
        };
        self.add_remembered(object, name, value) || self.write_own_writable(object, name, value)
    }

    /// [`Engine::set_named_element`] by a non-canonical string, through its twin.
    #[inline(never)]
    pub(super) fn set_element_by_text(&mut self, object: Value, key: Value, value: Value) -> bool {
        if !key.is_string() {
            return false;
        }
        let text = StringId::from_raw(key.as_handle());
        if self.strings.is_canonical(text) {
            return false;
        }
        match self.name_twin(text) {
            Some(name) => self.set_named_element(object, Value::string(name.raw()), value),
            None => false,
        }
    }

    /// The index a flat string spells, as `"7"` does, which is an element's key and never a name.
    ///
    /// So a keyed access by such a string goes to the element, with no name or twin looked for.
    /// Read off the units in place, up to `i32::MAX`, past which the general read decides.
    #[inline]
    fn spelled_index(&self, text: StringId) -> Option<i32> {
        let units = match self.strings.flat_of(text)? {
            rockjumper_syntax::TextRef::Latin1(bytes) => bytes,
            // A wide string spelling digits is rare, and the general read answers it.
            rockjumper_syntax::TextRef::Utf16(_) => return None,
        };
        // Ten digits reach past `i32::MAX`, and a leading zero spells no index but `0` itself.
        let (&first, rest) = units.split_first()?;
        if !first.is_ascii_digit() || units.len() > 10 || (first == b'0' && !rest.is_empty()) {
            return None;
        }
        let mut value = u64::from(first - b'0');
        for &unit in rest {
            if !unit.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(unit - b'0');
        }
        i32::try_from(value).ok()
    }

    /// The canonical twin of a string's text where it names a property.
    pub(super) fn name_twin(&mut self, text: StringId) -> Option<StringId> {
        let name = self.strings.twin(text)?;
        if !self.strings.is_name(name) {
            if self.string_as_index(name).is_some() {
                return None;
            }
            self.strings.note_name(name);
        }
        Some(name)
    }

    /// [`Engine::set_keyed_element`] at an interpreter site, noting what took the write.
    ///
    /// [`Code::SAW_TYPED`] and [`Code::SAW_EXOTIC`].
    #[inline(never)]
    pub(crate) fn set_keyed_element_at(
        &mut self,
        code: &Code,
        next: *const crate::bytecode::Instr,
        object: Value,
        index: Value,
        value: Value,
    ) -> bool {
        // What a store site notes is the kind of the run it meets, before the store widens it, that
        // is what compiled code's check of the site must let through.
        if let Some(at) = index.as_int().filter(|&at| at >= 0 && object.is_object()) {
            let target = self.objects.get_mut(ObjectId::from_raw(object.as_handle()));
            let met = target.elements_kind();
            if matches!(*target.data(), ObjectData::Array { .. })
                && target.dense_overwrite(at as usize, value)
            {
                code.note_dense_before(next, met);
                return true;
            }
        }
        let met = object.is_object().then(|| {
            self.objects
                .get(ObjectId::from_raw(object.as_handle()))
                .elements_kind()
        });
        let (array, hole, append) = match index.as_int().filter(|&at| at >= 0 && object.is_object())
        {
            Some(at) => {
                let target = self.objects.get(ObjectId::from_raw(object.as_handle()));
                let array = matches!(*target.data(), ObjectData::Array { .. });
                let hole = array && target.elements.present(at as usize) == Some(false);
                // The index the run's length, of either representation, or the first of an array
                // that has no run yet.
                let append = array
                    && if target.elements.is_dense() {
                        target.dense_len() == at as usize
                    } else {
                        at == 0 && matches!(target.elements.view(), ElementsRef::None)
                    };
                (array, hole, append)
            }
            None => (false, false, false),
        };
        let done = self.set_keyed_element(object, index, value);
        if array && (hole || append) {
            // The kind met, or, where the array had no run, the one the store made.
            let made = self
                .objects
                .get(ObjectId::from_raw(object.as_handle()))
                .elements_kind();
            code.note_dense_before(
                next,
                met.filter(|&kind| kind != crate::heap::object::kind::NONE)
                    .unwrap_or(made),
            );
        }
        match (done, array, hole) {
            (true, _, true) => {
                code.note_before(next, Code::SAW_HOLE);
                code.note_fill_layout_before(
                    next,
                    self.objects
                        .get(ObjectId::from_raw(object.as_handle()))
                        .shape
                        .raw(),
                );
            }
            // An append, whether the run had room or the general path grew it.
            (_, true, false) if append => code.note_before(next, Code::SAW_APPEND),
            (true, false, _) => match object
                .is_object()
                .then(|| self.view_kind(ObjectId::from_raw(object.as_handle())))
                .flatten()
            {
                Some(kind) => code.note_kind_before(next, kind),
                None => code.note_before(next, Code::SAW_EXOTIC),
            },
            _ => code.note_before(next, Code::SAW_EXOTIC),
        }
        done
    }

    /// A write in the dispatch loop, noting what took it where the loop writes feedback.
    #[inline(always)]
    pub(crate) fn element_write<const NOTE: bool>(
        &mut self,
        code: &Code,
        next: *const crate::bytecode::Instr,
        object: Value,
        index: Value,
        value: Value,
    ) -> bool {
        if !index.is_int() && self.keyed_site_write(code, next, object, index, value) {
            return true;
        }
        if NOTE {
            self.set_keyed_element_at(code, next, object, index, value)
        } else {
            self.set_keyed_element(object, index, value)
        }
    }

    /// Overwrites an own dense or typed element without allocation, or a name the table knows.
    ///
    /// A hole or growth still asks the chain and `length`.
    #[inline(never)]
    pub(crate) fn set_keyed_element(&mut self, object: Value, key: Value, value: Value) -> bool {
        let Some(index) = key.as_int() else {
            // A string spelling an index keys an element, as for a read.
            if key.is_string()
                && let Some(index) = self.spelled_index(StringId::from_raw(key.as_handle()))
            {
                return self.set_keyed_element(object, Value::int(index), value);
            }
            return self.set_named_element(object, key, value)
                || self.set_element_by_text(object, key, value);
        };
        if index < 0 || !object.is_object() {
            return false;
        }
        let object = ObjectId::from_raw(object.as_handle());
        let target = self.objects.get_mut(object);
        if let ObjectData::Array { length } = *target.data() {
            if target.dense_overwrite(index as usize, value) {
                return true;
            }
            // Everything past the overwrite is a *define*, so it can give a prototype an element.
            self.note_indexed_on(object);
            let target = self.objects.get_mut(object);
            // A define is left, an append or a hole's first write, owing extensibility and
            // `length`.
            let Ok(index) = u32::try_from(index) else {
                return false;
            };
            let filling_hole = index < length;
            if !target.extensible() {
                return false;
            }
            let shape = target.shape;
            if !filling_hole && self.shapes.get(shape).slot_count != 0 {
                return false;
            }
            // And nothing above may own or answer for an index, as `OrdinarySet` asks.
            let mut above = self.shapes.get(shape).proto;
            for _ in 0..PROTOTYPE_WALK {
                if above.is_none() {
                    break;
                }
                if !self.ordinary_indexed(above) {
                    return false;
                }
                let held = self.objects.get(above);
                if !held.elements.is_empty() {
                    return false;
                }
                above = self.shapes.get(held.shape).proto;
            }
            if above.is_some() {
                return false;
            }
            let target = self.objects.get_mut(object);
            if filling_hole {
                // The run may not be dense after all, or the slot may not be a hole. Either way
                // `dense_fill_hole` says so and the general path takes it.
                if target.dense_fill_hole(index as usize, value) {
                    return true;
                }
                // A hole past the run inside the length grows the run.
                return target.dense_define(index, value);
            }
            if index == length {
                if target.dense_append_reserved(index as usize, value)
                    || target.dense_define(index, value)
                {
                    *target.data_mut() = ObjectData::Array { length: length + 1 };
                    return true;
                }
                return false;
            }
            // A define past the end grows the run with holes where a run is smaller
            // (`Object::run_may_reach`).
            if target.dense_define(index, value) {
                *target.data_mut() = ObjectData::Array { length: index + 1 };
                return true;
            }
            return false;
        }
        value.is_number() && self.set_typed_element(object, index as u32, value.as_number())
    }

    /// The element at an index, `None` for a hole, as array walks read it.
    ///
    /// # Errors
    /// Whatever a getter or a proxy trap throws.
    pub(crate) fn element_at(&mut self, object: ObjectId, index: u64) -> JsResult<Option<Value>> {
        if let Some(value) = self.dense_element(object, index) {
            return Ok(Some(value));
        }
        self.element_at_slow(object, index)
    }

    pub(crate) fn element_at_slow(
        &mut self,
        object: ObjectId,
        index: u64,
    ) -> JsResult<Option<Value>> {
        if index <= u64::from(PropertyKey::MAX_INDEX) {
            let key = PropertyKey::Index(index as u32);
            if !self.has_property(object, key)? {
                return Ok(None);
            }
            return self.get(object, key).map(Some);
        }
        self.element_at_name(object, index)
    }

    #[cold]
    #[inline(never)]
    fn element_at_name(&mut self, object: ObjectId, index: u64) -> JsResult<Option<Value>> {
        if self.no_name_for(object, index) {
            return Ok(None);
        }
        self.with_index_key(index, |engine, key| {
            if engine.has_property(object, key)? {
                engine.get(object, key).map(Some)
            } else {
                Ok(None)
            }
        })
    }

    /// Whether `HasProperty` at an index `object` holds no element at answers false and runs
    /// nothing, so a walk may pass its holes without asking each.
    ///
    /// Its indexed properties are its elements, and so are those of everything above it, which
    /// holds none.
    fn holes_answer_nothing(&self, object: ObjectId) -> bool {
        if !self.ordinary_indexed(object) {
            return false;
        }
        let mut above = self.ordinary_prototype_of(object);
        for _ in 0..PROTOTYPE_WALK {
            if above.is_none() {
                return true;
            }
            if !self.ordinary_indexed(above) || !self.objects.get(above).elements.is_empty() {
                return false;
            }
            above = self.ordinary_prototype_of(above);
        }
        false
    }

    /// The index a walk up `object`'s indices reads next, the holes from `index` on passed by.
    ///
    /// The least index from `index` below `end` the object holds an element at, `end` where it
    /// holds none. `index` itself where a hole could answer for something
    /// ([`Engine::holes_answer_nothing`]), past the indices elements can have, or in a map too
    /// large to search at every hole.
    pub(crate) fn element_from(&self, object: ObjectId, index: u64, end: u64) -> u64 {
        if index >= end || index > u64::from(PropertyKey::MAX_INDEX) {
            return index;
        }
        if !self.holes_answer_nothing(object) {
            return index;
        }
        // Past the largest index a key is a name, which the walk reads the long way.
        let end = end.min(u64::from(PropertyKey::MAX_INDEX) + 1);
        let start = index as usize;
        let found = match self.objects.get(object).elements.view() {
            ElementsRef::None => None,
            ElementsRef::Dense(values) => values
                .get(start..)
                .and_then(|rest| rest.iter().position(|value| !value.is_empty()))
                .map(|at| (start + at) as u64),
            ElementsRef::Doubles(words) => words
                .get(start..)
                .and_then(|rest| {
                    rest.iter()
                        .position(|&word| word != crate::heap::object::HOLE_NAN)
                })
                .map(|at| (start + at) as u64),
            ElementsRef::Sparse(map) if map.len() > HOLE_SEARCH_MOST => return index,
            ElementsRef::Sparse(map) => map
                .keys()
                .map(|&at| u64::from(at))
                .filter(|&at| at >= index)
                .min(),
        };
        found.map_or(end, |at| at.min(end))
    }

    /// The same walking down, the greatest index at or below `index` the object holds an element
    /// at, `None` where it holds none.
    pub(crate) fn element_down_from(&self, object: ObjectId, index: u64) -> Option<u64> {
        if index > u64::from(PropertyKey::MAX_INDEX) || !self.holes_answer_nothing(object) {
            return Some(index);
        }
        let below = index as usize + 1;
        match self.objects.get(object).elements.view() {
            ElementsRef::None => None,
            ElementsRef::Dense(values) => values[..below.min(values.len())]
                .iter()
                .rposition(|value| !value.is_empty())
                .map(|at| at as u64),
            ElementsRef::Doubles(words) => words[..below.min(words.len())]
                .iter()
                .rposition(|&word| word != crate::heap::object::HOLE_NAN)
                .map(|at| at as u64),
            ElementsRef::Sparse(map) if map.len() > HOLE_SEARCH_MOST => Some(index),
            ElementsRef::Sparse(map) => map
                .keys()
                .map(|&at| u64::from(at))
                .filter(|&at| at <= index)
                .max(),
        }
    }

    /// `[[Get]]` of the property an index names, `undefined` where nothing can have it.
    ///
    /// # Errors
    /// Whatever a getter or a proxy trap throws.
    #[inline]
    pub(crate) fn get_index(&mut self, object: ObjectId, index: u64) -> JsResult<Value> {
        if index <= u64::from(PropertyKey::MAX_INDEX) {
            return self.get(object, PropertyKey::Index(index as u32));
        }
        self.get_index_name(object, index)
    }

    #[cold]
    #[inline(never)]
    fn get_index_name(&mut self, object: ObjectId, index: u64) -> JsResult<Value> {
        if self.no_name_for(object, index) {
            return Ok(Value::UNDEFINED);
        }
        self.with_index_key(index, |engine, key| engine.get(object, key))
    }

    /// `DeletePropertyOrThrow` of the property an index names.
    ///
    /// # Errors
    /// A `TypeError` where the property will not go, or what a proxy trap throws.
    pub(crate) fn delete_index_or_throw(&mut self, object: ObjectId, index: u64) -> JsResult<()> {
        if self.no_name_for(object, index) {
            return Ok(());
        }
        self.with_index_key(index, |engine, key| {
            engine.delete_property_or_throw(object, key)
        })
    }

    /// `body` with the key an index makes, its root let go after.
    ///
    /// Past the last array index the key is a name, rooted as it is made, and a walk of an
    /// array-like's 2^53 positions would otherwise hold one root a position until the walk ends.
    fn with_index_key<T>(
        &mut self,
        index: u64,
        body: impl FnOnce(&mut Self, PropertyKey) -> JsResult<T>,
    ) -> JsResult<T> {
        let depth = self.roots.len();
        let key = self.index_key(index);
        let out = body(self, key);
        if let PropertyKey::Name(name) = key
            && self.roots.get(depth) == Some(&Value::string(name.raw()))
        {
            self.roots.remove(depth);
        }
        out
    }

    /// Whether no object on `object`'s chain can have the name `index` is spelled as.
    ///
    /// `index` is past the last array index, and a name never interned is in no layout. Asking
    /// makes nothing. Objects read by their layout alone, and typed arrays, take it as absent.
    pub(crate) fn no_name_for(&self, object: ObjectId, index: u64) -> bool {
        if index <= u64::from(PropertyKey::MAX_INDEX) {
            return false;
        }
        let mut digits = [0u8; 20];
        let mut at = digits.len();
        let mut rest = index;
        while rest > 0 {
            at -= 1;
            digits[at] = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        let text = std::str::from_utf8(&digits[at..]).expect("ASCII digits");
        if self.strings.lookup_str(text).is_some() {
            return false;
        }
        let mut current = object;
        while current.is_some() {
            let by_layout = match *self.objects.get(current).data() {
                ObjectData::Ordinary { .. }
                | ObjectData::Array { .. }
                | ObjectData::Function { .. }
                | ObjectData::Primitive(_)
                | ObjectData::Date(_)
                | ObjectData::Error
                | ObjectData::Arguments { .. }
                | ObjectData::Promise { .. }
                | ObjectData::Generator { .. }
                | ObjectData::Table { .. }
                | ObjectData::TableIterator { .. }
                | ObjectData::RegExp(_) => true,
                // A contextified global answers out of its sandbox.
                ObjectData::Internal(at) => {
                    !matches!(self.internals.get(at as usize), Some(Internal::Sandbox(_)))
                }
                _ => false,
            };
            if !by_layout {
                return false;
            }
            current = self.ordinary_prototype_of(current);
        }
        true
    }

    /// `GetMethod(value, @@iterator)`, without the call.
    ///
    /// # Errors
    /// Whatever the lookup throws.
    pub(crate) fn iterator_method(&mut self, value: Value) -> JsResult {
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        self.get_on_value(value, key)
    }

    /// The elements of an iterable, or of an array-like that is not one.
    ///
    /// Which is decided by whether the object has a `Symbol.iterator`.
    ///
    /// # Errors
    /// Whatever the iterator or the property reads throw.
    pub(crate) fn iterate_like(&mut self, value: Value) -> JsResult<Vec<Value>> {
        if value.is_nullish() {
            return self.throw_type("this value has no elements");
        }
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        let hook = self.get_on_value(value, key)?;
        // One that is there and no function is refused in the constructor's words.
        if !hook.is_nullish() && !self.is_callable(hook) {
            return self.throw_type_error(
                Message::FirstArgumentIteratorSymbolNonCallable,
                &["TypedArray's constructor"],
            );
        }
        if !hook.is_nullish() {
            // `GetIteratorFromMethod` with the method just read, reading `@@iterator` again would
            // call a getter on it a second time.
            if value.is_object()
                && let Some(values) = self.iterated_run(ObjectId::from_raw(value.as_handle()))
            {
                return Ok(values.collect());
            }
            let iterator = self.iterator_from(value, hook)?;
            self.root(iterator);
            let next_key = self.realm.keys.next;
            let next = self.get(ObjectId::from_raw(iterator.as_handle()), next_key)?;
            self.root(next);
            return self.drain_iterator(iterator, next);
        }
        let object = self.to_object(value)?;
        let length = self.length_of(object)?;
        // The heap budget refuses a gathering the collector could not see before it starts.
        self.gathered(usize::try_from(length).unwrap_or(usize::MAX))?;
        let mut out = Vec::with_capacity(length.min(4096) as usize);
        for index in 0..length {
            self.count_step()?;
            let item = self.get_index(object, index)?;
            self.push_rooted(&mut out, item);
        }
        Ok(out)
    }

    /// The same, and whether every name came from the object itself.
    ///
    /// Such a walk is answered once per layout ([`Engine::note_for_in`]), the one names array every
    /// walk of that layout reads.
    pub(crate) fn for_in_names_of(&mut self, value: Value) -> JsResult<(ObjectId, bool)> {
        if let Some(names) = self.for_in_indices_of(value) {
            return Ok((names, false));
        }
        let cacheable =
            value.is_object() && self.plain_chain(ObjectId::from_raw(value.as_handle()));
        let shape = cacheable.then(|| {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        });
        #[cfg(feature = "instr-profile")]
        crate::profile::note_found(
            match shape.map(|shape| {
                self.enum_cache
                    .get(&shape)
                    .map(|held| held.generation == self.protos)
            }) {
                None => "for-in: not cacheable",
                Some(None) => "for-in: layout not seen",
                Some(Some(false)) => "for-in: generation moved",
                Some(Some(true)) => "for-in: cached",
            },
            None,
        );
        if let Some(shape) = shape
            && let Some(held) = self.enum_cache.get(&shape)
            && held.generation == self.protos
        {
            return Ok((held.names, held.own_only));
        }
        let (keys, own_only) = self.in_root_scope(|engine| engine.enumerate_keys_inner(value))?;
        // Names are strings. An empty run starts as every empty array does.
        let of = if keys.is_empty() {
            crate::heap::object::kind::PACKED_SMI
        } else {
            crate::heap::object::kind::PACKED
        };
        let names = self.new_array_from(keys.into_iter(), of);
        if let Some(shape) = shape {
            self.enum_cache.insert(
                shape,
                crate::engine::EnumKeys {
                    generation: self.protos,
                    names,
                    own_only,
                },
            );
        }
        Ok((names, own_only))
    }

    /// The indices of an array with nothing but elements, over a chain enumerating nothing.
    ///
    /// [`Engine::for_in_next`] asks whether each is still there and names only those.
    pub(super) fn for_in_indices_of(&mut self, value: Value) -> Option<ObjectId> {
        if !value.is_object() {
            return None;
        }
        let held = self.objects.get(ObjectId::from_raw(value.as_handle()));
        if !matches!(*held.data(), ObjectData::Array { .. }) {
            return None;
        }
        let shape = held.shape;
        let indices: Vec<Value> = match held.elements.view() {
            ElementsRef::None => Vec::new(),
            ElementsRef::Dense(run) => run
                .iter()
                .enumerate()
                .filter(|(_, cell)| !cell.is_empty())
                .map(|(index, _)| Value::int(index as i32))
                .collect(),
            ElementsRef::Doubles(words) => words
                .iter()
                .enumerate()
                .filter(|&(_, &word)| word != crate::heap::object::HOLE_NAN)
                .map(|(index, _)| Value::int(index as i32))
                .collect(),
            ElementsRef::Sparse(_) => return None,
        };
        // An index is never a named property, so a layout with a slot has a name of its own.
        if self.shapes.get(shape).slot_count != 0 {
            return None;
        }
        let proto = self.shapes.get(shape).proto;
        if !self.chain_enumerates_nothing(proto) {
            return None;
        }
        Some(self.new_array_from(indices.into_iter(), crate::heap::object::kind::PACKED_SMI))
    }

    /// What the walk just begun may assume ([`rockjumper_jit::abi::World::for_in`]).
    ///
    /// Called with the subject on the stack, since collecting the names can collect.
    pub(crate) fn note_for_in(&mut self, value: Value, own_only: bool, names: ObjectId) {
        self.jit.set_for_in([u32::MAX; 3]);
        if !own_only || !value.is_object() {
            return;
        }
        let subject = ObjectId::from_raw(value.as_handle());
        let held = self.objects.get(subject);
        // A waiting name can go with the layout as it was, so a lazy subject is asked each time.
        if matches!(*held.data(), ObjectData::Ordinary { .. })
            && held.elements.is_none()
            && !held.lazy()
        {
            let witness = [names.raw(), subject.raw(), held.shape.raw()];
            self.jit.set_for_in(witness);
        }
    }

    /// Whether `object` and its chain enumerate nothing, so a `for…in` walk may stop there.
    pub(super) fn chain_enumerates_nothing(&mut self, object: ObjectId) -> bool {
        let mut at = object;
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                return true;
            }
            let held = self.objects.get(at);
            // `Array.prototype`'s `length` is its one exotic name, and its empty run no element.
            let no_elements = held.elements.is_none()
                || held
                    .elements
                    .dense_values()
                    .is_some_and(<[Value]>::is_empty);
            // A name waiting to be made is not in the layout, which then cannot say nothing is.
            if !matches!(
                *held.data(),
                ObjectData::Ordinary { .. } | ObjectData::Array { .. }
            ) || !no_elements
                || self.names_wait(at)
            {
                return false;
            }
            let shape = held.shape;
            let nothing = match self.enum_nothing.get(&shape) {
                Some(&(generation, nothing)) if generation == self.protos => nothing,
                _ => {
                    let nothing = self
                        .shapes
                        .properties_of(shape)
                        .iter()
                        .all(|(key, location)| {
                            matches!(key, PropertyKey::Symbol(_) | PropertyKey::Private(_))
                                || !location.attributes.is_enumerable()
                        });
                    self.enum_nothing.insert(shape, (self.protos, nothing));
                    nothing
                }
            };
            if !nothing {
                return false;
            }
            at = self.shapes.get(shape).proto;
        }
        false
    }

    /// Whether an object and its chain are ordinary, element-free and named by their layouts.
    pub(super) fn plain_chain(&self, object: ObjectId) -> bool {
        let mut at = object;
        loop {
            let held = self.objects.get(at);
            // Names declared lazily are listed where declared, waiting or made, by a table and
            // not by the layout.
            if !matches!(*held.data(), ObjectData::Ordinary { .. })
                || !held.elements.is_none()
                || held.lazy()
            {
                return false;
            }
            let proto = self.shapes.get(held.shape).proto;
            if proto.is_none() {
                return true;
            }
            at = proto;
        }
    }

    pub(super) fn enumerate_keys_inner(&mut self, value: Value) -> JsResult<(Vec<Value>, bool)> {
        if value.is_nullish() {
            return Ok((Vec::new(), true));
        }
        let mut out = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        let subject = self.to_object(value)?;
        let mut own = 0;
        let mut at = subject;
        let mut hops = 0;
        loop {
            // The rest of the chain enumerates nothing, so the walk ends here.
            if at != subject && self.chain_enumerates_nothing(at) {
                let own_only = out.len() == own;
                return Ok((out, own_only));
            }
            let keys = self.own_keys(at)?;
            self.root_keys(&keys);
            for key in keys {
                if key.is_symbol() {
                    continue;
                }
                if !seen.insert(key) {
                    continue;
                }
                // A name waiting to be made is named or passed over as it was declared, unmade,
                // so a walk of a global's names loads nothing.
                let enumerable = match self.waiting_enumerable(at, key) {
                    Some(enumerable) => enumerable,
                    None => self
                        .get_own_property(at, key)?
                        .is_some_and(|property| property.attributes.is_enumerable()),
                };
                if !enumerable {
                    continue;
                }
                let text = match key {
                    PropertyKey::Index(index) => {
                        let formatted = index.to_string();
                        self.string(&formatted)
                    }
                    PropertyKey::Name(id) => id,
                    PropertyKey::Symbol(_) | PropertyKey::Private(_) => continue,
                };
                self.push_rooted(&mut out, Value::string(text.raw()));
            }
            // How many names the subject itself gave, anything past that came from the chain, which
            // the subject's own layout cannot answer for.
            if at == subject {
                own = out.len();
            }
            at = self.prototype_step(at, &mut hops)?;
            if at.is_none() {
                let own_only = out.len() == own;
                return Ok((out, own_only));
            }
        }
    }

    /// Copies every own enumerable property, for `{...x}` and `Object.assign`.
    ///
    /// # Errors
    /// Whatever a getter throws.
    pub(crate) fn copy_own_enumerable(
        &mut self,
        source: Value,
        target: ObjectId,
        skip: &[PropertyKey],
        assigning: bool,
    ) -> JsResult<()> {
        self.in_root_scope(|engine| {
            engine.copy_own_enumerable_inner(source, target, skip, assigning)
        })
    }

    pub(super) fn copy_own_enumerable_inner(
        &mut self,
        source: Value,
        target: ObjectId,
        skip: &[PropertyKey],
        assigning: bool,
    ) -> JsResult<()> {
        if source.is_nullish() {
            return Ok(());
        }
        let from = self.to_object(source)?;
        // The target is being built as this runs and the keys are a Rust vector. A getter on the
        // source is a program, and it runs between one key and the next.
        self.root_object(target);
        let skip = &Skipped::new(skip);
        // An object whose layout says what it holds is copied slot by slot from its list.
        if let Some(run) = self.plain_source(from) {
            // A plan writes only what both an assignment and a spread's definition would, plain
            // data, no setter on the chain, so `{...x}` takes it as `Object.assign` does.
            if skip.list.is_empty() && self.copy_plain_plan(from, target, &run) {
                return Ok(());
            }
            return self.copy_plain_run(from, source, target, &run, skip, assigning);
        }
        let keys = self.own_keys(from)?;
        self.root_keys(&keys);
        for key in keys {
            self.copy_one_enumerable(from, source, target, key, skip, assigning)?;
        }
        Ok(())
    }

    /// One key of [`Engine::copy_own_enumerable`], copied if it is an own enumerable property.
    pub(super) fn copy_one_enumerable(
        &mut self,
        from: ObjectId,
        source: Value,
        target: ObjectId,
        key: PropertyKey,
        skip: &Skipped<'_>,
        assigning: bool,
    ) -> JsResult<()> {
        // A waiting name that is not enumerable is passed over unmade.
        if skip.has(key) || self.waiting_enumerable(from, key) == Some(false) {
            return Ok(());
        }
        let Some(property) = self.get_own_property(from, key)? else {
            return Ok(());
        };
        if !property.attributes.is_enumerable() {
            return Ok(());
        }
        let value = self.get_property(from, key, source)?;
        self.root(value);
        if assigning {
            // `Object.assign` assigns and runs setters, unlike spread, which defines.
            self.set_or_throw(target, key, value)
        } else {
            self.define_own_property(target, key, Property::data(value, Attributes::DEFAULT))
                .map(drop)
        }
    }

    /// An ordinary object's properties, all data, by its layout ([`Shapes::plain_run`]).
    ///
    /// [`Shapes::plain_run`]: crate::heap::shape::Shapes::plain_run
    pub(crate) fn plain_source(&mut self, object: ObjectId) -> Option<Rc<[PlainProperty]>> {
        let held = self.objects.get(object);
        if !matches!(*held.data(), ObjectData::Ordinary { .. })
            || !held.elements.is_empty()
            || held.lazy()
        {
            return None;
        }
        let (shape, watched) = (held.shape, held.watched());
        self.shapes.plain_run(shape, watched)
    }

    /// Whether `CreateDataProperty` on this object is [`Engine::define_named`] alone.
    pub(crate) fn defines_plainly(&self, object: ObjectId) -> bool {
        let held = self.objects.get(object);
        matches!(*held.data(), ObjectData::Ordinary { .. }) && held.extensible() && !held.lazy()
    }

    /// `CreateDataProperty` on an object [`Engine::defines_plainly`].
    pub(crate) fn define_plain_data(&mut self, object: ObjectId, key: PropertyKey, value: Value) {
        let property = Property::data(value, Attributes::DEFAULT);
        let shape = self.objects.get(object).shape;
        match self.shapes.lookup(shape, key) {
            Some(location) if location.attributes != Attributes::DEFAULT => {
                self.define_known(object, key, property);
            }
            Some(_) => {
                self.define_named(object, key, property);
            }
            // Added at once, as `define_named` adds a key it does not find, without looking again.
            None => {
                self.unpristine(object);
                self.note_reshape(object);
                self.add_named(object, key, property);
            }
        }
    }

    /// `Set(object, key, value, true)` where nothing can run or refuse.
    ///
    /// `false` with nothing done otherwise.
    pub(super) fn set_plain_data(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
    ) -> bool {
        let held = self.objects.get(object);
        if !matches!(*held.data(), ObjectData::Ordinary { .. }) || held.lazy() {
            return false;
        }
        if let Some(location) = self.shapes.lookup(held.shape, key) {
            if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
                return false;
            }
            self.write_field(object, key, location.slot, value);
            return true;
        }
        if !held.extensible() {
            return false;
        }
        let mut at = self.ordinary_prototype_of(object);
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                self.define_named(object, key, Property::data(value, Attributes::DEFAULT));
                return true;
            }
            let proto = self.objects.get(at);
            // A prototype with names waiting is plain for every other name, its members, a node's
            // expandos are not.
            if !matches!(*proto.data(), ObjectData::Ordinary { .. })
                || proto.lazy() && self.lazies.waits(at, key)
            {
                return false;
            }
            if let Some(location) = self.shapes.lookup(proto.shape, key) {
                if !location.attributes.is_direct_data() || !location.attributes.is_writable() {
                    return false;
                }
                // A writable data property is shadowed by the one this makes.
                self.define_named(object, key, Property::data(value, Attributes::DEFAULT));
                return true;
            }
            at = self.ordinary_prototype_of(at);
        }
        false
    }

    /// [`Engine::copy_own_enumerable`] of an object [`Engine::plain_source`] listed.
    ///
    /// Where a setter may run the layout is checked before every key.
    pub(super) fn copy_plain_run(
        &mut self,
        from: ObjectId,
        source: Value,
        target: ObjectId,
        run: &[PlainProperty],
        skip: &Skipped<'_>,
        assigning: bool,
    ) -> JsResult<()> {
        let shape = self.objects.get(from).shape;
        let defines_plainly = !assigning && target != from && self.defines_plainly(target);
        for (at, property) in run.iter().enumerate() {
            // The layout is looked at before the list is believed about *any* key, a skipped one
            // too, a setter that made a name enumerable has to be seen when its turn comes.
            let held = self.objects.get(from);
            if held.shape != shape || !held.elements.is_empty() {
                // A setter changed the source, what is left of the keys is asked of it.
                for rest in &run[at..] {
                    self.copy_one_enumerable(from, source, target, rest.key, skip, assigning)?;
                }
                return Ok(());
            }
            if !property.enumerable || skip.has(property.key) {
                continue;
            }
            if let PropertyKey::Symbol(symbol) = property.key
                && self.symbols.get(symbol).private
            {
                continue;
            }
            let value = held.slot(property.slot);
            if defines_plainly {
                self.define_plain_data(target, property.key, value);
            } else {
                self.root(value);
                if assigning {
                    if !self.set_plain_data(target, property.key, value) {
                        self.set_or_throw(target, property.key, value)?;
                    }
                } else {
                    self.define_own_property(
                        target,
                        property.key,
                        Property::data(value, Attributes::DEFAULT),
                    )?;
                }
            }
        }
        Ok(())
    }

    // Operators that need the heap

    /// The arithmetic operators when a `BigInt` is involved, or `None` when none is.
    ///
    /// Both sides must be one, `1n + 1` is a `TypeError`.
    ///
    /// # Errors
    /// A `TypeError` for a mixed pair, and whatever the operation itself throws.
    pub(crate) fn try_bigint_arithmetic(
        &mut self,
        instr: crate::bytecode::Instr,
        left: Value,
        right: Value,
    ) -> JsResult<Option<Value>> {
        use crate::bytecode::Instr;
        use crate::ops::bigint::Op;
        if !left.is_bigint() && !right.is_bigint() {
            return Ok(None);
        }
        if left.is_bigint() != right.is_bigint() {
            return self
                .throw_type_error(Message::BigIntMixedTypes, &[])
                .map(Some);
        }
        let op = match instr {
            Instr::Sub
            | Instr::SubLocals { .. }
            | Instr::SubLocal { .. }
            | Instr::SubLocalNumber { .. }
            | Instr::SubLocalsToLocal { .. }
            | Instr::SubLocalNumberToLocal { .. } => Op::Sub,
            Instr::Mul
            | Instr::MulLocals { .. }
            | Instr::MulLocal { .. }
            | Instr::MulLocalNumber { .. }
            | Instr::MulLocalsToLocal { .. } => Op::Mul,
            Instr::Div | Instr::DivToLocal(_) => Op::Div,
            Instr::Rem => Op::Rem,
            Instr::Pow => Op::Pow,
            Instr::BitAnd => Op::And,
            Instr::BitOr => Op::Or,
            Instr::BitXor => Op::Xor,
            Instr::Shl => Op::Shl,
            Instr::Shr => Op::Shr,
            Instr::Add
            | Instr::AddLocalNumber { .. }
            | Instr::AddLocalsToLocal { .. }
            | Instr::AddLocalNumberToLocal { .. } => Op::Add,
            // `>>>` has no `BigInt` form, there is no width for the zeroes to come from.
            _ => return self.throw_type_error(Message::BigIntShr, &[]).map(Some),
        };
        self.bigint_arithmetic(op, left, right).map(Some)
    }

    /// The unchecked half of [`Api::add`](crate::Api::add), for the engine's own callers.
    ///
    /// `+`, arithmetic or concatenation, decided once both sides are primitives.
    pub(crate) fn add(&mut self, left: Value, right: Value) -> JsResult {
        // Two numbers is the case worth checking first. It skips both coercions entirely.
        if let (Some(a), Some(b)) = (left.as_int(), right.as_int())
            && let Some(sum) = a.checked_add(b)
        {
            return Ok(Value::int(sum));
        }
        if left.is_number() && right.is_number() {
            return Ok(Value::number(left.as_number() + right.as_number()));
        }

        // Two strings join without a root, since nothing between can run a program.
        if left.is_string() && right.is_string() {
            let a = StringId::from_raw(left.as_handle());
            let b = StringId::from_raw(right.as_handle());
            let Some(joined) = self.strings.concat(a, b) else {
                return self.throw_range_error(Message::InvalidStringLength, &[]);
            };
            return Ok(Value::string(joined.raw()));
        }

        // Past here a `valueOf` or `toString` may run, so the operands are rooted.
        let guard = self.root(left);
        self.root(right);
        let sum = self.add_coercing(left, right);
        self.unroot(guard);
        sum
    }

    /// `+` once it is known that something has to be converted first.
    ///
    /// # Errors
    /// Whatever the conversions throw.
    pub(super) fn add_coercing(&mut self, left: Value, right: Value) -> JsResult {
        let a = self.to_primitive(left, Hint::Default)?;
        self.root(a);
        let b = self.to_primitive(right, Hint::Default)?;
        self.root(b);
        if a.is_string() || b.is_string() {
            let left_text = self.to_string_value(a)?;
            self.root(Value::string(left_text.raw()));
            let right_text = self.to_string_value(b)?;
            let Some(joined) = self.strings.concat(left_text, right_text) else {
                // A join longer than a string may be. `a += a` a hundred times is this, and
                // reporting it is the difference between an answer and a string of length zero.
                return self.throw_range_error(Message::InvalidStringLength, &[]);
            };
            return Ok(Value::string(joined.raw()));
        }
        if let Some(value) = self.try_bigint_arithmetic(crate::bytecode::Instr::Add, a, b)? {
            return Ok(value);
        }
        let x = self.to_number(a)?;
        let y = self.to_number(b)?;
        Ok(Value::number(x + y))
    }

    /// The unchecked half of [`Api::instance_of`](crate::Api::instance_of).
    pub(crate) fn instance_of(&mut self, value: Value, constructor: Value) -> JsResult<bool> {
        if !constructor.is_object() {
            return self.throw_type_error(Message::NonObjectInInstanceOfCheck, &[]);
        }
        let constructor_id = ObjectId::from_raw(constructor.as_handle());
        let left_shape = if value.is_object() {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        } else {
            ShapeId::NONE
        };
        if let Some(answer) = self.remembered_instance_of_shape(constructor_id, left_shape) {
            return Ok(answer);
        }
        self.in_root_scope(|engine| {
            // Either lookup can call JavaScript after both operands left the stack, so both are
            // rooted.
            engine.root(value);
            engine.root(constructor);
            engine.instance_of_uncached(value, constructor)
        })
    }

    pub(super) fn instance_of_uncached(
        &mut self,
        value: Value,
        constructor: Value,
    ) -> JsResult<bool> {
        let constructor_id = ObjectId::from_raw(constructor.as_handle());
        let key = PropertyKey::Symbol(self.realm.symbol(WellKnown::HasInstance));
        let hook = self.get_on_value(constructor, key)?;
        // The built-in hook is `OrdinaryHasInstance` and nothing else, done here rather than
        // called, and remembered where the walk it made would come out the same next time.
        if hook.is_object() && hook.as_handle() == self.realm.function_has_instance.raw() {
            let answer = self.ordinary_has_instance(constructor, value)?;
            let left = if value.is_object() {
                ObjectId::from_raw(value.as_handle())
            } else {
                ObjectId::NONE
            };
            self.remember_instance(constructor_id, left, answer);
            return Ok(answer);
        }
        self.instance_of_by_hook(value, constructor, hook)
    }

    /// `InstanceofOperator` past its read of `hook`, the `Symbol.hasInstance` of `constructor`.
    ///
    /// # Errors
    /// A `TypeError` for a hook or a constructor that cannot be called, or what the hook throws.
    pub(crate) fn instance_of_by_hook(
        &mut self,
        value: Value,
        constructor: Value,
        hook: Value,
    ) -> JsResult<bool> {
        if !hook.is_nullish() {
            if hook.is_object() && hook.as_handle() == self.realm.function_has_instance.raw() {
                return self.ordinary_has_instance(constructor, value);
            }
            if !self.is_callable(hook) {
                let site = self.default_call_site(hook);
                return self.throw_type_error(Message::CalledNonCallable, &[&site]);
            }
            let result = self.call(hook, constructor, &[value])?;
            return Ok(self.to_boolean(result));
        }
        // Only *here* is being callable required, an object with a `Symbol.hasInstance` decides for
        // itself, and one without has nothing to decide with.
        if !self.is_callable(constructor) {
            return self.throw_type_error(Message::NonCallableInInstanceOfCheck, &[]);
        }
        self.ordinary_has_instance(constructor, value)
    }

    /// The remembered `instanceof` answer, keyed by the left side's layout.
    ///
    /// A primitive is keyed by `ShapeId::NONE`, since the entry's guards already witness its
    /// `false`.
    pub(crate) fn remembered_instance_of_shape(
        &self,
        constructor: ObjectId,
        shape: ShapeId,
    ) -> Option<bool> {
        let table = self.instances.as_ref()?;
        // Asked rather than indexed, the probe is inside the table by construction, but a bounds
        // check's panic is a call and this is read from a handler, where a call means a frame.
        let entry = *table.get(Self::instance_probe(constructor, shape))?;
        let held = self.objects.get(constructor);
        (entry.constructor == constructor
            && entry.shape == shape
            && entry.constructor_shape == held.shape
            && entry.generation == self.protos
            && held.slot(entry.prototype_slot) == Value::object(entry.prototype.raw()))
        .then_some(entry.answer)
    }

    /// Remembers `answer` for `value instanceof constructor`, where its guards witness the walk.
    pub(crate) fn remember_instance(
        &mut self,
        constructor: ObjectId,
        value: ObjectId,
        answer: bool,
    ) {
        // A left side that is not an object is keyed by `ShapeId::NONE`. See
        // `Engine::remembered_instance_of_shape`. `ObjectId::NONE` is how the caller says so.
        let value_shape = if value.is_none() {
            ShapeId::NONE
        } else {
            self.objects.get(value).shape
        };
        let held = self.objects.get(constructor);
        let ObjectData::Function { state, .. } = *held.data() else {
            return;
        };
        if matches!(self.functions.get(state).kind, FunctionKind::Bound { .. }) {
            return;
        }
        let constructor_shape = held.shape;
        let key = self.realm.keys.prototype;
        let Some(location) = self.shapes.lookup(constructor_shape, key) else {
            return;
        };
        if !location.attributes.is_direct_data() {
            return;
        }
        let prototype = held.slot(location.slot);
        if !prototype.is_object() {
            return;
        }
        // The left side's chain must hold no proxy, since a walk past one can answer differently
        // next time. A left side that is not an object has no chain at all.
        let mut at = value;
        for _ in 0..16 {
            if at.is_none() {
                break;
            }
            if self.answers_itself(at) {
                return;
            }
            at = self.ordinary_prototype_of(at);
        }
        if at.is_some() {
            return;
        }
        let shape = value_shape;
        let entry = Instance {
            constructor,
            constructor_shape,
            prototype_slot: location.slot,
            prototype: ObjectId::from_raw(prototype.as_handle()),
            shape,
            generation: self.protos,
            answer,
        };
        let at = Self::instance_probe(constructor, shape);
        let table = self.instances.get_or_insert_with(Instance::empty_table);
        let was = std::mem::replace(&mut table[at], entry).constructor;
        // The index follows the record, off the constructor it was about, onto this one.
        let position = at as u32;
        if was.is_some()
            && was != constructor
            && let Some(held) = self.instance_index.get_mut(&was.raw())
        {
            held.retain(|&mut kept| kept != position);
            if held.is_empty() {
                self.instance_index.remove(&was.raw());
            }
        }
        let held = self.instance_index.entry(constructor.raw()).or_default();
        if !held.contains(&position) {
            if held.len() == held.inline_size() {
                held.remove(0);
            }
            held.push(position);
        }
        self.instances_changed = self.instances_changed.wrapping_add(1);
    }

    /// Where a constructor and a receiver layout go in the `instanceof` table.
    pub(super) fn instance_probe(constructor: ObjectId, shape: ShapeId) -> usize {
        use rockjumper_jit::layout as contract;
        // Thirty-two bits of each product are all the probe reads, which is what lets compiled
        // code compute it with word multiplies.
        let mixed = constructor
            .raw()
            .wrapping_mul(contract::INSTANCE_HASH_RIGHT)
            ^ shape.raw().wrapping_mul(contract::INSTANCE_HASH_LAYOUT);
        (mixed >> contract::INSTANCE_SHIFT) as usize % INSTANCES_SIZE
    }

    /// Builds a function object over compiled code and a scope, arrows included.
    ///
    /// What it takes from its outer function lives in that function's scope.
    pub(crate) fn make_closure(&mut self, code: CodeId, scope: ScopeId) -> ObjectId {
        let flags = self.codes.get(code).flags;
        let scope = if flags.contains(CodeFlags::INDEPENDENT_SCOPE) {
            ScopeId::NONE
        } else {
            scope
        };
        let arrow = flags.contains(CodeFlags::ARROW);
        let method = flags.contains(CodeFlags::METHOD);
        let strict = flags.contains(CodeFlags::STRICT);
        let this_mode = if arrow {
            ThisMode::Lexical
        } else if strict {
            ThisMode::Strict
        } else {
            ThisMode::Global
        };
        // Only an ordinary function declaration or expression is a constructor.
        let suspends = flags.contains(CodeFlags::GENERATOR) || flags.contains(CodeFlags::ASYNC);
        let constructor = if arrow || method || suspends {
            ConstructorKind::None
        } else {
            ConstructorKind::Base
        };
        self.codes.get(code).note_closures(1);
        let realm = self.realm_index;
        let make = move || FunctionState {
            kind: FunctionKind::Js {
                code,
                home: ObjectId::NONE,
            },
            this_mode,
            constructor,
            fields: ObjectId::NONE,
            initializer: ObjectId::NONE,
            private_methods: false,
            leaf: false,
            realm,
            arithmetic: None,
            initial_name: StringId::NONE,
        };
        let state = self.shared_state(code, make);

        let (name, arity) = {
            let code = self.codes.get(code);
            (code.name, code.arity)
        };
        // The layout of each kind is built once and cached on the realm.
        let shape = self.closure_shape(ClosureLayout::of(flags));
        let slot_count = self.shapes.get(shape).slot_count as usize;
        let made =
            self.alloc_object_sized(shape, ObjectData::function(code, state, scope), slot_count);
        // `length`, then `name`, in the order `closure_shape` adds them. A `prototype` slot stays
        // `undefined`, which is what its lazy attribute means.
        let object = self.objects.get_mut(made);
        object.slots_mut()[0] = Value::from(arity);
        object.slots_mut()[1] = Value::string(name.raw());
        made
    }

    /// Marks a native as arithmetic, so calling it need not be a call.
    ///
    /// So it has no side effects either ([`Effects::None`]).
    ///
    /// [`Effects::None`]: crate::function::Effects::None
    pub(crate) fn set_arithmetic(
        &mut self,
        function: ObjectId,
        arithmetic: crate::function::Arithmetic,
    ) {
        if let ObjectData::Function { state, .. } = *self.objects.get(function).data() {
            self.functions.get_mut(state).arithmetic = Some(arithmetic);
        }
        self.set_effects(function, crate::function::Effects::None);
    }

    /// The code a function value is of, where it is a JavaScript function.
    #[must_use]
    pub(crate) fn code_of_function(&self, function: Value) -> Option<CodeId> {
        if !function.is_object() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            return None;
        };
        match self.functions.get(state).kind {
            FunctionKind::Js { code, .. } => Some(code),
            _ => None,
        }
    }

    /// `%HaveSameMap`, whether two objects have the same layout.
    #[must_use]
    #[doc(hidden)]
    pub fn have_same_shape(&self, a: Value, b: Value) -> bool {
        self.door(a);
        self.door(b);
        if !a.is_object() || !b.is_object() {
            return false;
        }
        let shape = |value: Value| {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        };
        shape(a) == shape(b)
    }

    /// A native closing over values, which the Rust function reads back when it runs.
    ///
    /// Kept in its record's `scope`.
    pub(crate) fn make_native_holding(
        &mut self,
        name: &str,
        arity: u32,
        call: NativeFn,
        captured: &[Value],
    ) -> ObjectId {
        let object = self.make_native(name, arity, call);
        let scope = self.native_scope(ScopeId::NONE, captured);
        if let ObjectData::Function { scope: slot, .. } = self.objects.get_mut(object).data_mut() {
            *slot = scope;
        }
        object
    }

    /// Another closure of a template's native over `scope`, allocating only the object.
    pub(crate) fn native_closure(&mut self, template: ObjectId, scope: ScopeId) -> ObjectId {
        let held = self.objects.get(template);
        let ObjectData::Function { state, .. } = *held.data() else {
            unreachable!("a template is a native function")
        };
        let (shape, length, name) = (held.shape, held.slot(0), held.slot(1));
        let made = self.alloc_object_sized(
            shape,
            ObjectData::Function {
                code: CodeId::NONE,
                state,
                scope,
            },
            2,
        );
        let object = self.objects.get_mut(made);
        object.slots_mut()[0] = length;
        object.slots_mut()[1] = name;
        made
    }

    /// A bound function under the plain function layout, `length` and `name` its slots.
    pub(crate) fn make_bound(
        &mut self,
        target: ObjectId,
        this: Value,
        bound: &[Value],
        length: Value,
        name: StringId,
    ) -> ObjectId {
        let constructor = if self.is_constructor(Value::object(target.raw())) {
            ConstructorKind::Base
        } else {
            ConstructorKind::None
        };
        let state = self.alloc_function(FunctionState {
            kind: FunctionKind::Bound {
                target,
                this,
                // No copy for none, `bind(this)` the most of them.
                args: if bound.is_empty() {
                    Box::default()
                } else {
                    bound.into()
                },
            },
            this_mode: ThisMode::Strict,
            constructor,
            fields: ObjectId::NONE,
            initializer: ObjectId::NONE,
            private_methods: false,
            leaf: false,
            realm: self.realm_index,
            arithmetic: None,
            initial_name: StringId::NONE,
        });
        let shape = self.closure_shape(ClosureLayout::Plain);
        let slot_count = self.shapes.get(shape).slot_count as usize;
        let made = self.alloc_object_sized(shape, ObjectData::native_function(state), slot_count);
        let object = self.objects.get_mut(made);
        object.slots_mut()[0] = length;
        object.slots_mut()[1] = Value::string(name.raw());
        made
    }

    /// The scope the running native closes over, or [`ScopeId::NONE`].
    pub(crate) fn running_scope(&self) -> ScopeId {
        self.scope_of_native(self.running_native)
    }

    /// The scope a native function closes over, or [`ScopeId::NONE`].
    pub(crate) fn scope_of_native(&self, function: ObjectId) -> ScopeId {
        if function.is_none() {
            return ScopeId::NONE;
        }
        match *self.objects.get(function).data() {
            ObjectData::Function { code, scope, .. } if code.is_none() => scope,
            _ => ScopeId::NONE,
        }
    }

    /// One of the values the running native closes over.
    ///
    /// `Value::EMPTY` where there is no native running or it closes over nothing there, which is a
    /// programming error rather than something a program can cause.
    pub(crate) fn captured(&self, index: usize) -> Value {
        self.captured_of(self.running_native, index)
    }

    /// One of the values a particular native function closes over.
    pub(crate) fn captured_of(&self, function: ObjectId, index: usize) -> Value {
        let scope = self.scope_of_native(function);
        if scope.is_none() {
            return Value::EMPTY;
        }
        self.scopes
            .get(scope)
            .values
            .get(index)
            .copied()
            .unwrap_or(Value::EMPTY)
    }

    /// The unchecked half of [`Api::make_native`](crate::Api::make_native).
    pub(crate) fn make_native(&mut self, name: &str, arity: u32, call: NativeFn) -> ObjectId {
        // Made first, the state's `[[InitialName]]` as well as its `name` property.
        let text = self.string_value(name);
        let state = self.alloc_function(FunctionState {
            kind: FunctionKind::Native {
                effects: crate::function::Effects::Any,
                call,
                construct: None,
                host: None,
            },
            this_mode: ThisMode::Strict,
            constructor: ConstructorKind::None,
            fields: ObjectId::NONE,
            initializer: ObjectId::NONE,
            private_methods: false,
            leaf: false,
            realm: self.realm_index,
            arithmetic: None,
            initial_name: StringId::from_raw(text.as_handle()),
        });
        // `length` and `name` under the cached closure layout, once a function prototype exists.
        if self.realm.function_prototype.is_some() {
            let shape = self.closure_shape(ClosureLayout::Plain);
            let slot_count = self.shapes.get(shape).slot_count as usize;
            let made =
                self.alloc_object_sized(shape, ObjectData::native_function(state), slot_count);
            let object = self.objects.get_mut(made);
            object.slots_mut()[0] = Value::from(arity);
            object.slots_mut()[1] = text;
            return made;
        }
        let proto = self.realm.function_prototype;
        let object = self.new_object(proto);
        *self.objects.get_mut(object).data_mut() = ObjectData::native_function(state);
        // Both keys are absent on an object made from the function prototype's root layout a
        // moment ago, so neither definition has anything to decide. See `Engine::define_on_new`.
        let length_key = self.length_key();
        self.define_on_new(
            object,
            length_key,
            Property::data(Value::from(arity), Attributes::CONFIGURABLE),
        );
        let name_key = self.realm.keys.name;
        self.define_on_new(
            object,
            name_key,
            Property::data(text, Attributes::CONFIGURABLE),
        );
        object
    }

    /// Defines a getter or a setter, merging with whichever half is already there.
    ///
    /// # Errors
    /// Only from an exotic object.
    pub(crate) fn define_accessor(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
        function: Value,
        is_getter: bool,
        enumerable: bool,
    ) -> JsResult<()> {
        let existing = self.get_own_property(object, key)?;
        let (mut get, mut set) = match existing {
            Some(property) if property.is_accessor() => (property.value, property.setter),
            _ => (Value::EMPTY, Value::EMPTY),
        };
        if is_getter {
            get = function;
        } else {
            set = function;
        }
        // A class's members are not enumerable and an object literal's are. That is the only
        // difference between the two, and it is the one the caller passes in.
        let mut attributes = Attributes::CONFIGURABLE;
        if enumerable {
            attributes = attributes.with(Attributes::ENUMERABLE);
        }
        if !self.define_own_property(object, key, Property::accessor(get, set, attributes))? {
            return self.refuse_define(object, key);
        }
        Ok(())
    }

    /// The home object of the running function, the object a `super` in it looks above.
    ///
    /// It is fixed where the method is defined and travels with it.
    pub(crate) fn current_home(&self) -> ObjectId {
        let Some(frame) = self.frames.last() else {
            return ObjectId::NONE;
        };
        self.home_of(frame.function)
    }

    /// A function's home object, see [`Engine::current_home`].
    pub(crate) fn home_of(&self, function: ObjectId) -> ObjectId {
        if function.is_none() {
            return ObjectId::NONE;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return ObjectId::NONE;
        };
        match self.functions.get(state).kind {
            FunctionKind::Js { home, .. } => home,
            _ => ObjectId::NONE,
        }
    }

    /// What `super` reaches, the prototype of the home object.
    ///
    /// # Errors
    /// A `TypeError` if there is no home object, which the parser normally rules out.
    pub(crate) fn super_base(&mut self, home: Value) -> JsResult {
        if !home.is_object() {
            return Err(self.error_from(NativeError::Reference, Message::UnsupportedSuper, &[]));
        }
        let parent = self.get_prototype_of(ObjectId::from_raw(home.as_handle()))?;
        Ok(if parent.is_some() {
            Value::object(parent.raw())
        } else {
            Value::NULL
        })
    }

    /// Where a direct `eval`'s text finds an implicit binding ([`Instr::GetImplicit`]).
    ///
    /// [`Instr::GetImplicit`]: crate::bytecode::Instr::GetImplicit
    pub(super) fn implicit_slot(&self, name: StringId) -> Option<(ScopeId, u32)> {
        let mut scope = self.frames.last()?.scope;
        while scope.is_some() {
            let held = self.scopes.get(scope);
            if held.object.is_none()
                && let Some(slot) = held.index_of(name)
            {
                return Some((scope, slot));
            }
            scope = held.parent;
        }
        None
    }

    /// An implicit binding read by a direct `eval`'s text, by constant `index` of `code`.
    ///
    /// # Errors
    /// A `ReferenceError` for a derived constructor's `this` before `super()`.
    pub(crate) fn implicit_binding(&mut self, code: &Rc<Code>, index: u32) -> JsResult {
        let PropertyKey::Name(name) = self.site_key(code, index) else {
            return Ok(Value::UNDEFINED);
        };
        match self.implicit_slot(name) {
            Some((scope, slot)) => {
                let value = self.scopes.get(scope).values[slot as usize];
                if value.is_empty() {
                    return self.throw_reference_error(Message::SuperNotCalled, &[]);
                }
                Ok(value)
            }
            None if name == self.atom_string(rockjumper_syntax::Atom::THIS) => {
                Ok(self.realm.global_this)
            }
            None => Ok(Value::UNDEFINED),
        }
    }

    /// Binds `this` from a direct `eval`'s text, after its `super()` made the object.
    ///
    /// # Errors
    /// A `ReferenceError` where a `super()` has already bound one.
    pub(crate) fn bind_implicit_this(&mut self, instance: Value) -> JsResult<()> {
        let name = self.atom_string(rockjumper_syntax::Atom::THIS);
        let bound = match self.implicit_slot(name) {
            Some((scope, slot)) => std::mem::replace(
                &mut self.scopes.get_mut(scope).values[slot as usize],
                instance,
            ),
            None => match self.frames.last_mut() {
                Some(frame) => std::mem::replace(&mut frame.this, instance),
                None => Value::EMPTY,
            },
        };
        if !bound.is_empty() {
            return self.throw_reference_error(Message::SuperAlreadyCalled, &[]);
        }
        Ok(())
    }

    /// What `function.prototype` is, read off the layout where no program can run.
    pub(crate) fn plain_prototype_property(&self, function: ObjectId) -> Option<ObjectId> {
        let held = self.objects.get(function);
        if !matches!(*held.data(), ObjectData::Function { .. }) {
            return None;
        }
        let location = self.shapes.lookup(held.shape, self.realm.keys.prototype)?;
        if !location.attributes.is_direct_data() {
            return None;
        }
        let value = held.slot(location.slot);
        value
            .is_object()
            .then(|| ObjectId::from_raw(value.as_handle()))
    }

    /// The prototype a native constructor should give what it builds.
    ///
    /// `new.target.prototype` when there is one, so that `class B extends Array {}` makes a `B`.
    /// The built-in's own prototype otherwise.
    ///
    /// # Errors
    /// Whatever reading `prototype` off the target throws.
    pub(crate) fn prototype_from_new_target(&mut self, fallback: ObjectId) -> JsResult<ObjectId> {
        let target = self.native_new_target;
        if !target.is_object() {
            return Ok(fallback);
        }
        let object = ObjectId::from_raw(target.as_handle());
        if let Some(prototype) = self.plain_prototype_property(object) {
            return Ok(prototype);
        }
        let key = self.realm.keys.prototype;
        let prototype = self.get(object, key)?;
        if prototype.is_object() {
            return Ok(ObjectId::from_raw(prototype.as_handle()));
        }
        // A `new.target` without an object prototype falls back to its own realm's intrinsic.
        let realm = self.function_realm_or_throw(object, "GetFunctionRealm")?;
        Ok(self.same_intrinsic_in(self.realm_index, realm, fallback))
    }

    /// One realm by index, the running one inline.
    pub(crate) fn realm_at(&self, index: u32) -> Option<&crate::realm::Realm> {
        if index == self.realm_index {
            Some(&self.realm)
        } else {
            self.realms.get(index as usize).and_then(Option::as_deref)
        }
    }

    /// The object realm `to` has where realm `from` has `intrinsic`.
    ///
    /// Realms list their intrinsics in the same order.
    pub(crate) fn same_intrinsic_in(
        &mut self,
        from: u32,
        to: u32,
        intrinsic: ObjectId,
    ) -> ObjectId {
        if from == to {
            return intrinsic;
        }
        let Some(at) = self
            .realm_at(from)
            .and_then(|here| here.intrinsics().iter().position(|&id| id == intrinsic))
        else {
            return intrinsic;
        };
        let missing = |engine: &Self| {
            engine
                .realm_at(to)
                .is_some_and(|there| there.intrinsics().get(at).is_some_and(|id| id.is_none()))
        };
        // A namespace that realm makes at first use, `Intl` or `Temporal`, makes its intrinsics now.
        if missing(self) && self.realm_is_alive(to as usize) {
            self.in_realm(to as usize, crate::builtins::make_lazy_namespaces);
        }
        self.realm_at(to)
            .and_then(|there| there.intrinsics().get(at).copied())
            .filter(|id| id.is_some())
            .unwrap_or(intrinsic)
    }

    /// Gives a freshly built built-in the prototype `new.target` asks for.
    ///
    /// # Errors
    /// Whatever reading `prototype` off the target throws.
    pub(crate) fn retarget(&mut self, object: ObjectId) -> JsResult<()> {
        if self.native_new_target.is_object() {
            let target = ObjectId::from_raw(self.native_new_target.as_handle());
            if let Some(wanted) = self.plain_prototype_property(target) {
                if wanted != self.ordinary_prototype_of(object) {
                    self.ordinary_set_prototype_of(object, wanted);
                }
                return Ok(());
            }
            // Reading `new.target.prototype` may run a program, so the object is rooted here.
            self.root_object(object);
            let current = self.ordinary_prototype_of(object);
            let wanted = self.prototype_from_new_target(current)?;
            if wanted != current {
                self.ordinary_set_prototype_of(object, wanted);
            }
        }
        Ok(())
    }

    /// The text a function was written as, for `Function.prototype.toString`.
    ///
    /// `None` for a native, a bound function, and anything else with no source behind it.
    pub(crate) fn source_text_of(&mut self, function: ObjectId) -> Option<StringId> {
        self.source_text_within(function).ok().flatten()
    }

    /// The text of a function [`Engine::compile_function`] made, as V8 shows one it compiled from a
    /// body alone, the parameters apart by a comma and a space and the body on a line of its own.
    ///
    /// The engine's text has no break after the brace, so the body's first line is the file's.
    fn shown_as_v8_body(&mut self, text: StringId) -> StringId {
        // As WTF-8, so a lone surrogate the body holds is kept.
        let own = self.strings.to_wtf8(text);
        let find = |needle: &[u8]| own.windows(needle.len()).position(|at| at == needle);
        // The wrapper's parameters are identifiers only, so its first `) {` closes the list.
        let (Some(open), Some(close)) = (find(b"("), find(b") {")) else {
            return text;
        };
        if close < open {
            return text;
        }
        let mut shown = Vec::with_capacity(own.len() + 8);
        shown.extend_from_slice(&own[..=open]);
        for &unit in &own[open + 1..close] {
            shown.push(unit);
            if unit == b',' {
                shown.push(b' ');
            }
        }
        shown.extend_from_slice(b") {\n");
        shown.extend_from_slice(&own[close + 3..]);
        self.strings.from_wtf8(&shown)
    }

    /// [`Engine::source_text_of`], refusing a text longer than a string may be.
    ///
    /// # Errors
    /// `RangeError: Invalid string length`.
    pub(crate) fn source_text_within(&mut self, function: ObjectId) -> JsResult<Option<StringId>> {
        // A class that writes no constructor has no compiled body to read a span off, and the
        // text it must give back was put in a slot when the constructor was supplied for it.
        let slot = self.internal_slot_key("sourceText");
        if let Some(property) = self.ordinary_own_property(function, slot)
            && property.value.is_string()
        {
            return Ok(Some(StringId::from_raw(property.value.as_handle())));
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Ok(None);
        };
        let FunctionKind::Js { code, .. } = self.functions.get(state).kind else {
            return Ok(None);
        };
        let body = Rc::clone(self.codes.get(code));
        let cached = body.source_text.get();
        if cached.is_some() {
            return Ok(Some(cached));
        }
        let (start, end) = body.span;
        if end <= start || end > self.source_len(body.source) {
            return Ok(None);
        }
        // A slice of the source as the engine keeps it, of the ASCII string, or of the text's WTF-8
        // bytes, made a string of only the function's own text.
        let Some(mut text) = self.source_slice(body.source, start, end) else {
            return self.throw_range_error(Message::InvalidStringLength, &[]);
        };
        // A host's function body is shown as V8 shows one, which it never wraps in text.
        let wrapped = self.internal_slot_key("hostBody");
        if self.ordinary_own_property(function, wrapped).is_some() {
            text = self.shown_as_v8_body(text);
        }
        body.source_text.set(text);
        // The barrier for a strong handle written through a `Cell` on shared code.
        self.codes.get_mut(code);
        Ok(Some(text))
    }

    /// Runs the whole loop, microtasks before timers, until nothing is queued, due or awaited.
    ///
    /// Sleeps until the next timer or a waiter's wake where nothing else is left. A throwing job
    /// is reported, not propagated. [`Engine::run_jobs_for`] gives up after a limit.
    pub fn run_jobs(&mut self) {
        loop {
            // Jobs before timers, always, so a timer loop cannot starve promises.
            if self.run_microtasks() == crate::host::Turn::Terminated {
                return;
            }
            if self.run_due_timer() {
                continue;
            }
            // Nothing left to run, so waiting for a timer or a waiter is worth the wall clock.
            if self.await_next_timer() || self.await_one_waiter() {
                continue;
            }
            break;
        }
    }

    /// The realm a job runs in, its handler's, its resumed body's or its callee's.
    pub(crate) fn job_realm(&self, job: &crate::engine::Job) -> u32 {
        use crate::engine::Job;
        let held = match *job {
            Job::Reaction { handler, own, .. } if own.is_the_engine_s() => {
                return self
                    .generator(ObjectId::from_raw(handler.as_handle()))
                    .map_or(self.realm_index, |(_, run)| run.realm());
            }
            Job::Reaction { handler, .. } => handler,
            Job::Call(function, _) => function,
            Job::Adopt { then, .. } => then,
        };
        if held.is_object()
            && let ObjectData::Function { state, .. } = *self
                .objects
                .get(ObjectId::from_raw(held.as_handle()))
                .data()
        {
            return self.functions.get(state).realm;
        }
        self.realm_index
    }

    /// Runs one job off the microtask queue, in the realm already entered for it.
    ///
    /// # Errors
    /// Whatever the job threw, which every caller discards.
    pub(crate) fn run_job(&mut self, job: crate::engine::Job) -> JsResult {
        // A job is a root boundary, as a native call is.
        let depth = self.roots.len();
        let floor = std::mem::replace(&mut self.job_floor, self.frames.len());
        let answer = self.run_one_job(job);
        self.job_floor = floor;
        self.roots.truncate(depth);
        answer
    }

    /// The promise a reaction's `Before` and `After` name, or none.
    ///
    /// None without a promise hook or where the reaction settles none, as an async generator's
    /// steps. Rooted by the caller for the reaction, which may collect it before `After`.
    fn reported_promise(&self, target: ObjectId, resolve: Value) -> ObjectId {
        if self.on_promise.is_none() {
            return ObjectId::NONE;
        }
        crate::builtins::promise::reaction_promise(self, target, resolve)
    }

    pub(super) fn run_one_job(&mut self, job: crate::engine::Job) -> JsResult {
        use crate::engine::Job;
        // Off the queue a job's values are in Rust locals, so they are rooted here.
        match job {
            Job::Call(function, args) => self.call(function, Value::UNDEFINED, &args),
            // No handler forwards the outcome, which is what makes `p.then(undefined, f)` and
            // `p.catch(f)` the same thing.
            Job::Reaction {
                handler,
                own,
                resolve,
                reject,
                value,
                rejecting,
                target,
            } => {
                // The host is told what runs and what finished, so it can restore its context.
                if own.is_the_engine_s() {
                    use crate::heap::table::Own;
                    // A combinator's item, registered only where no host watches promises.
                    if matches!(own, Own::Element | Own::ElementRejected) {
                        return crate::builtins::promise::element_arrived(
                            self,
                            handler,
                            resolve,
                            value,
                            own == Own::ElementRejected,
                        );
                    }
                    // Where an error made in this job begins the chain of what awaits it, the job's
                    // kind and the body it resumes, read only by an error.
                    self.stacks.task.what = own as u8;
                    self.stacks.task.handler = handler;
                    let generator = ObjectId::from_raw(handler.as_handle());
                    let take = |engine: &mut Self| match own {
                        Own::Resume => crate::builtins::promise::drive(
                            engine,
                            generator,
                            value,
                            crate::generator::Resume::Next,
                        ),
                        Own::Throw => crate::builtins::promise::drive(
                            engine,
                            generator,
                            value,
                            crate::generator::Resume::Throw,
                        ),
                        // An async generator's resumption answers its own queue, which is not the
                        // plain drive above.
                        _ => crate::builtins::asyncgen::own_reaction(engine, own, generator, value),
                    };
                    let about = self.reported_promise(target, resolve);
                    if about.is_none() {
                        take(self);
                        return Ok(Value::UNDEFINED);
                    }
                    // The host's hook may collect, and the job's values are Rust locals now.
                    let held = self.root_all(&[Value::object(about.raw()), handler, value]);
                    self.promise_event(crate::host::PromiseEvent::Before(about));
                    take(self);
                    // An `await`'s own promise is resolved once the body ran on, as V8 resolves its
                    // throwaway promise, the body's throw included.
                    if matches!(
                        own,
                        Own::Resume | Own::Throw | Own::GeneratorResume | Own::GeneratorThrow
                    ) && about == target
                    {
                        crate::builtins::promise::resolve_promise(self, about, Value::UNDEFINED);
                    }
                    // Paired however the body ended, neither of those answers anything nor swallows
                    // anything, so this runs for a body that threw as well.
                    self.promise_event(crate::host::PromiseEvent::After(about));
                    self.unroot(held);
                    return Ok(Value::UNDEFINED);
                }
                // A function of the program's, the promise it settles is where the chain goes on.
                self.stacks.task.what = crate::trace::Task::PLAIN;
                self.stacks.task.resolve = resolve;
                self.stacks.task.target = target;
                let about = self.reported_promise(target, resolve);
                if about.is_none() {
                    let answer =
                        self.run_reaction(handler, resolve, reject, value, rejecting, target);
                    // A hook the handler installed hears of its end, no `Before` having gone to one.
                    if self.on_promise.is_some() {
                        self.after_unseen(target, resolve);
                    }
                    return answer;
                }
                // The host's hook may collect, and the job's values are Rust locals now.
                let held =
                    self.root_all(&[Value::object(about.raw()), handler, resolve, reject, value]);
                if target.is_some() {
                    self.root_object(target);
                }
                self.promise_event(crate::host::PromiseEvent::Before(about));
                let answer = self.run_reaction(handler, resolve, reject, value, rejecting, target);
                // Paired with `Before` however the handler ended, throw included.
                self.promise_event(crate::host::PromiseEvent::After(about));
                self.unroot(held);
                answer
            }
            Job::Adopt {
                promise,
                then,
                thenable,
            } => {
                self.stacks.task.what = crate::trace::Task::ADOPT;
                self.stacks.task.target = promise;
                if self.on_promise.is_none() {
                    return crate::builtins::promise::adopt(self, promise, then, thenable);
                }
                // A host is told around the adoption as around a reaction of the promise, as V8
                // brackets its `PromiseResolveThenableJob`.
                let held = self.root_all(&[Value::object(promise.raw()), then, thenable]);
                self.promise_event(crate::host::PromiseEvent::Before(promise));
                let answer = crate::builtins::promise::adopt(self, promise, then, thenable);
                self.promise_event(crate::host::PromiseEvent::After(promise));
                self.unroot(held);
                answer
            }
        }
    }

    /// One promise reaction, the handler, and what settles with what it answered.
    ///
    /// Its own method, so the host's `Before` and `After` bracket every exit.
    ///
    /// # Errors
    /// Whatever the handler threw, where there is no promise for it to reject instead.
    pub(super) fn run_reaction(
        &mut self,
        handler: Value,
        resolve: Value,
        reject: Value,
        value: Value,
        rejecting: bool,
        target: ObjectId,
    ) -> JsResult {
        {
            use crate::builtins::promise::{reject_promise, resolve_promise};
            // No handler forwards the outcome unchanged.
            if !self.is_callable(handler) {
                if target.is_some() {
                    if rejecting {
                        reject_promise(self, target, value);
                    } else {
                        resolve_promise(self, target, value);
                    }
                    return Ok(Value::UNDEFINED);
                }
                let forward = if rejecting { reject } else { resolve };
                return self.call(forward, Value::UNDEFINED, &[value]);
            }
            self.begin_reaction(handler, value, resolve, reject, target);
            let answer = self.call_as_no_native(handler, Value::UNDEFINED, &[value]);
            self.complete_reaction(answer)
        }
    }

    /// A reaction's handler is about to be called, so what finishing it needs is rooted.
    ///
    /// Kept in the running job's place ([`Task`]) for [`Engine::complete_reaction`].
    ///
    /// [`Task`]: crate::trace::Task
    pub(crate) fn begin_reaction(
        &mut self,
        handler: Value,
        value: Value,
        resolve: Value,
        reject: Value,
        target: ObjectId,
    ) {
        // `ObjectId::NONE` names no object, so it is not something to root.
        let settled = if target.is_some() {
            Value::object(target.raw())
        } else {
            resolve
        };
        let task = &mut self.stacks.task;
        task.resolve = resolve;
        task.reject = reject;
        task.target = target;
        task.depth = self.roots.len();
        // The handler and its argument too, the job that held them has left the queue, and the call
        // that is about to be made may be one whose callee nothing but this keeps.
        self.roots
            .extend_from_slice(&[handler, value, resolve, reject, settled]);
    }

    /// Settles what a reaction's handler answered, returned or thrown, as the reaction says.
    ///
    /// # Errors
    /// Whatever the handler threw, where there is no promise for it to reject instead.
    pub(crate) fn complete_reaction(&mut self, answer: JsResult) -> JsResult {
        use crate::builtins::promise::{reject_promise, resolve_promise};
        let (target, depth) = (self.stacks.task.target, self.stacks.task.depth);
        let answer = match answer {
            // A handler a termination stopped settles nothing and is no uncaught throw, as V8
            // unwinds it without running anything more.
            Err(_) if self.terminating => Ok(Value::UNDEFINED),
            // What the handler returned settles the promise `then` gave back.
            Ok(result) if target.is_some() => {
                resolve_promise(self, target, result);
                Ok(Value::UNDEFINED)
            }
            // A handler that throws rejects it instead.
            Err(error) if target.is_some() => {
                reject_promise(self, target, error);
                Ok(Value::UNDEFINED)
            }
            // An `await`'s reactions have no capability, so nothing is left to settle.
            Ok(result) => {
                let resolve = self.stacks.task.resolve;
                if self.is_callable(resolve) {
                    self.call(resolve, Value::UNDEFINED, &[result])
                } else {
                    Ok(result)
                }
            }
            Err(error) => {
                let reject = self.stacks.task.reject;
                if self.is_callable(reject) {
                    self.call(reject, Value::UNDEFINED, &[error])
                } else {
                    Err(error)
                }
            }
        };
        self.roots.truncate(depth);
        answer
    }

    /// Runs the timer that is due and soonest, if one is due at all. Says whether it ran one.
    pub(crate) fn run_due_timer(&mut self) -> bool {
        if self
            .earliest_due_timer(crate::os::time::Instant::now())
            .is_none()
        {
            return false;
        }
        self.run_soonest_timer();
        true
    }

    /// When the first timer due by `by` is due, in HTML's order, earliest deadline then first set.
    pub(crate) fn earliest_due_timer(
        &self,
        by: crate::os::time::Instant,
    ) -> Option<crate::os::time::Instant> {
        self.timers
            .soonest()
            .map(|timer| timer.due)
            .filter(|&due| due <= by)
    }

    /// Takes the soonest timer off the list and calls it, reporting what it throws.
    pub(crate) fn run_soonest_timer(&mut self) {
        let Some(timer) = self.timers.take_soonest() else {
            return;
        };
        if let Err(error) = self.call(timer.callback, Value::UNDEFINED, &timer.args) {
            if !self.terminating {
                self.timer_failures += 1;
            }
            // Reported in the realm of the timer's function, as a job's error is in its callback's,
            // the `window` whose `error` event it is.
            let was = self.realm_index;
            if let Some(function) = timer.callback.as_object() {
                self.enter_realm(self.function_realm(function));
            }
            self.report_uncaught(error);
            self.enter_realm(was);
        }
    }

    /// How many timer callbacks threw since last asked, each already reported.
    ///
    /// A throwing task fails a shell's run, so a shell asks this at the end.
    pub fn take_timer_failures(&mut self) -> u32 {
        std::mem::take(&mut self.timer_failures)
    }

    /// Waits for the next timer, when there is nothing else to do.
    pub(crate) fn await_next_timer(&self) -> bool {
        let Some(soonest) = self.timers.soonest().map(|timer| timer.due) else {
            return false;
        };
        let left = soonest.saturating_duration_since(crate::os::time::Instant::now());
        if !left.is_zero() {
            crate::os::time::sleep(left);
        }
        true
    }

    /// Settles every `Atomics.waitAsync` already due, without waiting for anything.
    ///
    /// Says whether it settled any.
    pub(crate) fn settle_due_waiters(&mut self) -> bool {
        if self.waiters.is_empty() {
            return false;
        }
        // Every waiter due leaves in one pass, the woken ones before the timed out, each in the
        // order it began waiting, which is the order one at a time settled them in. A `notify` of
        // many is then settled in time linear in their number.
        // Nothing is due unless a `notify` woke one since the last look or a deadline has passed.
        let now = crate::os::time::Instant::now();
        let notified = self
            .waiters_woken
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        if !notified && self.waiters_due.is_none_or(|due| due > now) {
            return false;
        }
        let woken_now =
            |waiter: &crate::engine::Waiter| crate::builtins::atomics::woken(&waiter.signal);
        let due_now = |waiter: &crate::engine::Waiter| {
            woken_now(waiter) || waiter.deadline.is_some_and(|when| when <= now)
        };
        if !self.waiters.iter().any(due_now) {
            return false;
        }
        let (due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.waiters)
            .into_iter()
            .partition(due_now);
        self.waiters_due = kept.iter().filter_map(|waiter| waiter.deadline).min();
        self.waiters = kept;
        if !due.is_empty() {
            let signals: Vec<_> = due
                .iter()
                .map(|waiter| std::sync::Arc::clone(&waiter.signal))
                .collect();
            crate::builtins::atomics::unpark_all(&signals);
            // Only off the list is each answer final, as one whose time ran out may have been taken
            // off it by a `notify` meanwhile, which counted it as woken.
            let (woken, expired): (Vec<_>, Vec<_>) = due.into_iter().partition(woken_now);
            // Out of the list the collector reads, each promise is held until it is settled, as
            // settling one tells a host's hook, which may collect.
            let depth = self.roots.len();
            for waiter in woken.iter().chain(&expired) {
                self.roots.push(Value::object(waiter.promise.raw()));
            }
            for (due, answer) in [(woken, "ok"), (expired, "timed-out")] {
                for waiter in due {
                    let answer = self.string_value(answer);
                    crate::builtins::resolve_host_promise(self, waiter.promise, answer);
                }
            }
            self.roots.truncate(depth);
            return true;
        }
        false
    }

    /// Waits until one is due, when there is nothing else left to do.
    ///
    /// `false` when there is nothing to wait for, which ends the turn.
    pub(crate) fn await_one_waiter(&mut self) -> bool {
        if self.waiters.is_empty() {
            return false;
        }
        if self.waiters.iter().all(|waiter| waiter.deadline.is_none()) && self.no_other_agents() {
            return false;
        }
        // A host that has finished with its agents ends the cluster, and a wait with no deadline
        // gives up rather than keeping the thread for the life of the process.
        loop {
            if self.settle_due_waiters() {
                return true;
            }
            if self.cluster_ended() {
                self.waiters.clear();
                self.waiters_due = None;
                return false;
            }
            // A host's request reaches a loop that runs no program as much as one that does, a
            // `terminate()` from a worker's parent would otherwise wait here for good.
            if self.poll_interrupt() {
                return false;
            }
            // Woken every so often even where nothing is due, another agent's `notify` sets a flag
            // this loop reads rather than a condition it waits on.
            let left = self
                .waiters
                .iter()
                .filter_map(|waiter| waiter.deadline)
                .min()
                .map(|when| when.saturating_duration_since(crate::os::time::Instant::now()));
            let pause = left.unwrap_or(std::time::Duration::from_millis(5)).clamp(
                std::time::Duration::from_millis(1),
                std::time::Duration::from_millis(50),
            );
            crate::os::time::sleep(pause);
        }
    }

    /// Whether this agent is alone, so a wait with no deadline can never end.
    pub(super) fn no_other_agents(&self) -> bool {
        !self.waits_for_others
    }

    /// `CleanupFinalizationRegistry`, hands the callback each dead target's held value.
    ///
    /// # Errors
    /// Whatever the callback throws, which stops the rest of the cells being reported this turn.
    pub(crate) fn run_cleanup(&mut self, index: u32, callback: Value) -> JsResult<()> {
        let cleanup = match self.internals.get(index as usize) {
            Some(Internal::Registry(state)) if callback.is_undefined() => state.cleanup,
            Some(Internal::Registry(_)) => callback,
            _ => return Ok(()),
        };
        loop {
            // One at a time, re-read each turn, the callback may register or unregister, and the
            // cell it is told about is removed before it runs so it cannot be told twice.
            let found = match self.internal_mut(index) {
                Some(Internal::Registry(state)) => state.take_dead(),
                _ => None,
            };
            let Some(held) = found else { return Ok(()) };
            self.call(cleanup, Value::UNDEFINED, &[held])?;
        }
    }

    /// Puts a value on a function object where no program can see it.
    ///
    /// Under a private key, where a native `fn` pointer keeps what it would have captured.
    pub(crate) fn set_internal_slot(&mut self, function: ObjectId, name: &str, value: Value) {
        let key = self.internal_slot_key(name);
        self.set_slot(function, key, value);
    }

    /// The same, under a private key the caller already holds.
    pub(crate) fn set_slot(&mut self, object: ObjectId, key: PropertyKey, value: Value) {
        // A slot the object already has is stored into directly, since no program can reach its
        // key.
        let shape = self.objects.get(object).shape;
        if let Some(location) = self.shapes.lookup(shape, key)
            && location.attributes.is_direct_data()
        {
            self.write_field(object, key, location.slot, value);
            return;
        }
        let property = Property::data(value, Attributes::NONE);
        self.define_known(object, key, property);
    }

    /// Reads an internal slot off a given object rather than off the running native.
    ///
    /// # Errors
    /// Whatever the read throws, which for a data property is nothing.
    pub(crate) fn slot_of_running_object(&mut self, object: ObjectId, name: &str) -> JsResult {
        let key = self.internal_slot_key(name);
        self.get(object, key)
    }

    /// Reads one off the native that is running.
    ///
    /// # Errors
    /// A `TypeError` if there is no native running, which cannot happen from inside one.
    pub(crate) fn slot_of_running(&mut self, name: &str) -> JsResult {
        let function = self.running_native;
        if function.is_none() {
            return self.throw_type("this helper was called from nowhere");
        }
        let key = self.internal_slot_key(name);
        self.get(function, key)
    }

    /// Marks the running native as used, reporting whether it already was.
    ///
    /// A promise's `resolve` and `reject` share the flag ([`Engine::CALLED`]), so either disables
    /// both.
    ///
    /// # Errors
    /// A `TypeError` where no native closing over such a scope is running.
    pub(crate) fn take_already_called(&mut self) -> JsResult<bool> {
        let scope = self.running_scope();
        if scope.is_none() {
            return self.throw_type("this helper was called from nowhere");
        }
        if self.scopes.get(scope).values[Self::CALLED] == Value::TRUE {
            return Ok(true);
        }
        self.scopes.get_mut(scope).values[Self::CALLED] = Value::TRUE;
        Ok(false)
    }

    /// Where a resolver pair's scope keeps the flag that one has been used.
    pub(crate) const CALLED: usize = 1;

    /// The private key one internal slot lives under, made once per name.
    pub(crate) fn internal_key(&mut self, name: &str) -> PropertyKey {
        self.internal_slot_key(name)
    }

    /// The three private names an array iterator keeps its state under, interned once.
    pub(crate) fn array_iterator_keys(&mut self) -> [PropertyKey; 3] {
        if let Some(keys) = self.array_iterator_keys {
            return keys;
        }
        let keys = [
            self.internal_slot_key("array iterator index"),
            self.internal_slot_key("array iterator target"),
            self.internal_slot_key("array iterator kind"),
        ];
        self.array_iterator_keys = Some(keys);
        keys
    }

    /// The private key an internal slot lives under, for the slot helpers.
    pub(crate) fn internal_slot_key(&mut self, name: &str) -> PropertyKey {
        if let Some(&existing) = self.internal_slots.get(name) {
            return PropertyKey::Private(existing);
        }
        let description = self.string(name);
        let symbol = self.symbols.alloc(crate::heap::object::Symbol {
            description: Some(description),
            well_known: false,
            registered: false,
            private: true,
        });
        self.internal_slots.insert(name.to_string(), symbol);
        PropertyKey::Private(symbol)
    }

    /// Whether a function object is a derived class constructor.
    pub(crate) fn is_derived(&self, function: ObjectId) -> bool {
        if function.is_none() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        matches!(
            self.functions.get(state).constructor,
            ConstructorKind::Derived | ConstructorKind::DefaultDerived
        )
    }

    pub(crate) fn is_default_derived(&self, function: ObjectId) -> bool {
        if function.is_none() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        self.functions.get(state).constructor == ConstructorKind::DefaultDerived
    }

    /// Whether a class's constructor does nothing but construct its parent, a made one with no
    /// fields or private methods to give the instance.
    pub(crate) fn only_forwards(&self, function: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        let held = self.functions.get(state);
        held.constructor == ConstructorKind::DefaultDerived
            && held.initializer.is_none()
            && !held.private_methods
    }

    /// `super.x`, whose receiver is `this` and whose lookup starts above the home object.
    ///
    /// # Errors
    /// A `TypeError` if there is nothing above the home object, or whatever a getter throws.
    pub(crate) fn get_super(&mut self, base: Value, key: PropertyKey, this: Value) -> JsResult {
        if !base.is_object() {
            let error = self.load_from_nullish(base, Self::key_to_value(key));
            return Err(error);
        }
        let object = ObjectId::from_raw(base.as_handle());
        self.get_property(object, key, this)
    }

    /// `super.x = v`, which writes to `this` and not to the prototype it looked through.
    ///
    /// # Errors
    /// A `TypeError` in strict mode if the write is refused, or whatever a setter throws.
    pub(crate) fn set_super(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
        this: Value,
        strict: bool,
    ) -> JsResult<()> {
        if !base.is_object() {
            let error = self.store_to_nullish(base, Self::key_to_value(key));
            return Err(error);
        }
        let object = ObjectId::from_raw(base.as_handle());
        let ok = self.set_property(object, key, value, this)?;
        if !ok && strict {
            // Refused as a write to `this` is, the receiver is what was written.
            let receiver = if this.is_object() {
                ObjectId::from_raw(this.as_handle())
            } else {
                object
            };
            // A data property defined over an own accessor is what refused.
            if this.is_object()
                && self
                    .ordinary_own_property(receiver, key)
                    .is_some_and(Property::is_accessor)
                && !self.ordinary_chain_has(object, key)
            {
                return self.refuse_define(receiver, key);
            }
            return self.refuse_assign(receiver, this, key);
        }
        Ok(())
    }

    /// Whether an ordinary object or its chain has this name, a proxy counting as yes.
    pub(super) fn ordinary_chain_has(&mut self, object: ObjectId, key: PropertyKey) -> bool {
        let mut at = object;
        for _ in 0..PROTOTYPE_WALK {
            if at.is_none() {
                return false;
            }
            if self.proxy_of(at).is_some() || self.ordinary_own_property(at, key).is_some() {
                return true;
            }
            at = self.ordinary_prototype_of(at);
        }
        true
    }

    /// `GetSuperConstructor`, what a `super()` in `function` will call, its prototype.
    ///
    /// `null` is no error here, refused only after the arguments ([`Engine::super_call`]).
    ///
    /// # Errors
    /// Whatever a proxy's `getPrototypeOf` trap throws.
    pub(crate) fn super_constructor(&mut self, function: Value) -> JsResult<Value> {
        // The running function as the compiler reads it, though a cache may hand anything, and
        // what is no object has no parent to construct with.
        if !function.is_object() {
            return Ok(Value::NULL);
        }
        let parent = self.get_prototype_of(ObjectId::from_raw(function.as_handle()))?;
        Ok(if parent.is_none() {
            Value::NULL
        } else {
            Value::object(parent.raw())
        })
    }

    /// `super(...)`, building the instance with the parent constructor and `new.target`.
    ///
    /// `parent` is the running function object's prototype, found before the arguments.
    ///
    /// # Errors
    /// A `TypeError` if the parent is not a constructor, or whatever the parent throws.
    pub(crate) fn super_call(
        &mut self,
        parent: Value,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        // Whether the parent is a constructor is asked here, after the arguments, which is the
        // order the specification puts the two in.
        if !self.is_constructor(parent) {
            let error = self.not_super_constructor(parent);
            return Err(error);
        }
        self.construct(parent, args, new_target)
    }

    /// Hands a string method over to its argument, if the argument says it knows better.
    ///
    /// `None` when the argument has no such method.
    ///
    /// # Errors
    /// Whatever the argument's method throws.
    pub(crate) fn delegate(
        &mut self,
        this: Value,
        target: Value,
        which: WellKnown,
        args: &[Value],
    ) -> JsResult<Option<Value>> {
        if this.is_nullish() {
            return self.throw_string_method_on_nullish();
        }
        // Only an object is asked, a primitive becomes a regular expression instead.
        if !target.is_object() {
            return Ok(None);
        }
        // An untouched expression runs the built-in in place, unless a side-effect watch forbids
        // it.
        if (self.effects.is_none() || self.temporary(target))
            && let Some(body) = crate::builtins::untouched_symbol(self, target, which)
        {
            return body(self, target, &[this, Self::arg(args, 1)]).map(Some);
        }
        let key = PropertyKey::Symbol(self.realm.symbol(which));
        let hook = self.get_on_value(target, key)?;
        if hook.is_nullish() {
            return Ok(None);
        }
        // The receiver is handed over as it is, not as a string.
        let rest: Vec<Value> = std::iter::once(this)
            .chain(args.iter().skip(1).copied())
            .collect();
        self.call(hook, target, &rest).map(Some)
    }

    /// A class member's key, a private name stays private, anything else is an ordinary key.
    ///
    /// # Errors
    /// Whatever `ToPropertyKey` throws on a computed key.
    pub(crate) fn member_key(&mut self, value: Value) -> JsResult<PropertyKey> {
        if value.is_symbol()
            && self
                .symbols
                .get(crate::heap::object::SymbolId::from_raw(value.as_handle()))
                .private
        {
            return Ok(Self::private_key(value));
        }
        self.to_property_key(value)
    }

    /// The property key a private name value stands for.
    pub(crate) fn private_key(name: Value) -> PropertyKey {
        if name.is_symbol() {
            return PropertyKey::Private(crate::heap::object::SymbolId::from_raw(name.as_handle()));
        }
        // Not a private name at all, which the compiler does not produce, a key nothing can have.
        PropertyKey::Index(u32::MAX)
    }

    /// Reads a private member.
    ///
    /// # Errors
    /// A `TypeError` if the object does not have it, which *is* the brand check, a private name
    /// only exists on objects made by the class that declared it.
    pub(crate) fn get_private(&mut self, object: Value, name: Value) -> JsResult {
        let key = Self::private_key(name);
        if object.is_nullish() {
            return Err(self.private_member_of_nullish(object, key, false));
        }
        if !object.is_object() {
            return Err(self.private_member_missing(key, false));
        }
        let target = ObjectId::from_raw(object.as_handle());
        self.check_private_access(target)?;
        // Read straight off the object, a private member is not a property, so a proxy neither
        // forwards it to its target nor gets to see that it was asked for.
        let held = self.objects.get(target);
        let Some(location) = self.shapes.lookup(held.shape, key) else {
            return Err(self.private_member_missing(key, false));
        };
        let value = held.slot(location.slot);
        if location.attributes.is_accessor() {
            // A setter with no getter holds nothing where the getter would be.
            if value.is_empty() || value.is_undefined() {
                let name = self.describe_key(key);
                return self.throw_type_error(Message::InvalidPrivateGetterAccess, &[&name]);
            }
            return self.call(value, object, &[]);
        }
        Ok(value)
    }

    /// Writes one. A private member cannot be created by assignment, only by its class.
    ///
    /// # Errors
    /// A `TypeError` if the object does not have it, or if it is a method or a getter with no
    /// setter, neither of which may be assigned to.
    pub(crate) fn set_private(&mut self, object: Value, name: Value, value: Value) -> JsResult<()> {
        let key = Self::private_key(name);
        if object.is_nullish() {
            return Err(self.private_member_of_nullish(object, key, true));
        }
        if !object.is_object() {
            return Err(self.private_member_missing(key, true));
        }
        let target = ObjectId::from_raw(object.as_handle());
        // The value is the caller's alone, an interpreter's operand already off its stack, while
        // the host's check may collect.
        let guard = self.root(value);
        let checked = self.check_private_access(target);
        self.unroot(guard);
        checked?;
        let held = self.objects.get(target);
        let Some(location) = self.shapes.lookup(held.shape, key) else {
            return Err(self.private_member_missing(key, true));
        };
        if location.attributes.is_accessor() {
            let setter = held.slot(location.slot + 1);
            if setter.is_empty() || setter.is_undefined() {
                let name = self.describe_key(key);
                return self.throw_type_error(Message::InvalidPrivateSetterAccess, &[&name]);
            }
            self.call(setter, object, &[value])?;
            return Ok(());
        }
        if !location.attributes.is_writable() {
            let name = self.describe_key(key);
            return self.throw_type_error(Message::InvalidPrivateMethodWrite, &[&name]);
        }
        // Private data fields are existing own slots even on frozen or exotic objects.
        // Updating the value changes neither the layout nor any public property descriptor.
        self.write_field(target, key, location.slot, value);
        Ok(())
    }

    /// Records one field initializer on a class constructor.
    ///
    /// They are kept as key-and-closure pairs in one array rather than as a `Vec` on the function
    /// state, so that the collector reaches them the way it reaches everything else.
    pub(crate) fn append_field(&mut self, class: ObjectId, kind: u32, key: Value, value: Value) {
        let Some(state) = self.own_state(class) else {
            return;
        };
        // The key is resolved once, when the class is defined.
        let packed = self.member_key(key).ok().map_or(f64::NAN, packed_key);
        let entry = [Value::from(kind), key, value, Value::number(packed)];
        if matches!(kind, METHOD_MEMBER | GETTER_MEMBER | SETTER_MEMBER) {
            self.functions.get_mut(state).private_methods = true;
        }
        let mut list = self.functions.get(state).fields;
        if list.is_none() {
            // Filled at once, because there is always an entry when this runs, an empty array would
            // come back as `Elements::None` and have nowhere to put it.
            list = self.new_array(entry.to_vec());
            self.functions.get_mut(state).fields = list;
            return;
        }
        let held = self.objects.get_mut(list);
        if held.dense_extend(&entry) {
            let count = held.elements.len();
            *held.data_mut() = ObjectData::Array { length: count };
        }
    }

    /// Whether an object is an ordinary one that still takes new properties.
    ///
    /// Then `define_named` is the whole of a definition.
    pub(super) fn plainly_extensible(&self, object: ObjectId) -> bool {
        let held = self.objects.get(object);
        matches!(*held.data(), ObjectData::Ordinary { .. }) && held.extensible()
    }

    /// Runs the field initializers a constructor carries, on a fresh instance.
    ///
    /// They run *before* the constructor body, and for a derived class before anything the body
    /// does after `super()`, which is what lets a constructor read a field it did not set.
    ///
    /// # Errors
    /// Whatever an initializer throws. Gives an instance everything the class puts on it before the
    /// constructor's body runs, the private methods and accessors, then the fields through the
    /// class's initializer. The derived paths, a `super()` returning, a derived class that wrote no
    /// constructor, come here. A base class's own code calls the initializer itself, and its
    /// receiver only needs [`Engine::install_private_methods`].
    pub(crate) fn run_field_initializers(
        &mut self,
        function: ObjectId,
        instance: Value,
    ) -> JsResult<()> {
        self.install_private_methods(function, instance)?;
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Ok(());
        };
        let initializer = self.functions.get(state).initializer;
        if initializer.is_none() {
            return Ok(());
        }
        self.call(Value::object(initializer.raw()), instance, &[])?;
        Ok(())
    }

    /// The private methods `new` puts on its instance, as additions from its first layout `from`.
    ///
    /// For a compile to write in place of [`Engine::install_private_methods`]. `None` where a
    /// member is an accessor or an addition's layout does not exist yet.
    pub(crate) fn private_method_additions(
        &self,
        function: ObjectId,
        from: ShapeId,
    ) -> Option<Vec<(u32, ShapeId, Value)>> {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        let list = self.functions.get(state).fields;
        if list.is_none() {
            return Some(Vec::new());
        }
        let ElementsRef::Dense(values) = self.objects.get(list).elements.view() else {
            return None;
        };
        let mut shape = from;
        let mut additions = Vec::new();
        for entry in values.as_chunks::<4>().0 {
            match entry[0].to_number().unwrap_or(0.0) as u32 {
                METHOD_MEMBER => {}
                GETTER_MEMBER | SETTER_MEMBER => return None,
                _ => continue,
            }
            let key = unpacked_key(entry[3])?;
            if !matches!(key, PropertyKey::Private(_)) {
                return None;
            }
            let next = self.shapes.transition(shape, key, Attributes::NONE)?;
            additions.push((self.shapes.get(next).location.slot, next, entry[2]));
            shape = next;
        }
        Some(additions)
    }

    /// `HostEnsureCanAddPrivateElement`, which HTML uses to refuse a `WindowProxy`.
    ///
    /// # Errors
    /// A `TypeError` when the object's class refuses.
    pub(crate) fn ensure_can_add_private_element(&mut self, object: ObjectId) -> JsResult<()> {
        self.check_private_access(object)?;
        if let Some(class) = self.host_class_of(object)
            && self.host_classes.get(class).refuse_private_elements
        {
            return self.throw_type("a private element cannot be added to this object");
        }
        Ok(())
    }

    /// A host's say over a host exotic object's private elements before any access.
    ///
    /// # Errors
    /// The host's refusal.
    ///
    /// [`HostExotic::check_private_access`]: crate::host::exotic::HostExotic::check_private_access
    pub(crate) fn check_private_access(&mut self, object: ObjectId) -> JsResult<()> {
        let Some(exotic) = self.host_exotic(object) else {
            return Ok(());
        };
        let held = self.root_object(object);
        let answer = self.in_host(|engine| exotic.check_private_access(engine, object));
        self.unroot(held);
        answer
    }

    /// Installs the class's private methods and accessors on an instance before any of it runs.
    ///
    /// An instance of a layout the members were installed on before takes the layout and the
    /// slots that install ended with ([`PrivateInstalls`]), rather than a definition a member.
    pub(crate) fn install_private_methods(
        &mut self,
        function: ObjectId,
        instance: Value,
    ) -> JsResult<()> {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Ok(());
        };
        if !self.functions.get(state).private_methods {
            return Ok(());
        }
        // An ordinary object no host made, which no host refuses a private element.
        let list = self.functions.get(state).fields;
        if let Some(target) = instance.as_object()
            && self.install_as_remembered(list, target)
        {
            return self.count_step();
        }
        self.in_root_scope(|engine| engine.install_private_methods_inner(function, instance))
    }

    /// Whether the members' install may be remembered for `object`'s layout, or taken from it.
    ///
    /// An ordinary object nothing watches, no prototype and none the host made, which takes
    /// properties. What adding a private name does to such an object follows from its layout.
    fn installs_by_layout(&self, object: ObjectId) -> bool {
        let held = self.objects.get(object);
        let shape = self.shapes.get(held.shape);
        held.extensible()
            && !held.watched()
            && !held.prototype()
            && !held.pristine_any()
            && matches!(held.data(), ObjectData::Ordinary { class, .. } if *class == crate::host::class::HostClass::NONE)
            && !shape.unique()
            && !self.shapes.is_dictionary(held.shape)
    }

    /// Installs `list`'s members on `object` as they were installed on the last object of its
    /// layout, answering whether there was one to follow.
    fn install_as_remembered(&mut self, list: ObjectId, object: ObjectId) -> bool {
        if self.private_installs.major != self.majors || !self.installs_by_layout(object) {
            return false;
        }
        let Some(install) = self.private_installs.by_list.get(&list) else {
            return false;
        };
        if self.objects.get(object).shape != install.from {
            return false;
        }
        let slot_count = self.shapes.get(install.to).slot_count as usize;
        let target = self.objects.get_mut(object);
        target.shape = install.to;
        let slots = target.slots_mut();
        slots.resize(slot_count, Value::UNDEFINED);
        for &(slot, value) in &install.writes {
            slots[slot as usize] = value;
        }
        true
    }

    /// The layout `list`'s members were last installed on, while that is remembered.
    pub(crate) fn installed_from(&self, list: ObjectId) -> Option<ShapeId> {
        if self.private_installs.major != self.majors {
            return None;
        }
        self.private_installs
            .by_list
            .get(&list)
            .map(|install| install.from)
    }

    /// Remembers what installing `list`'s members `added` did to an object of layout `from`.
    fn remember_install(
        &mut self,
        list: ObjectId,
        from: ShapeId,
        object: ObjectId,
        added: &[PropertyKey],
    ) {
        if !self.installs_by_layout(object) {
            return;
        }
        let to = self.objects.get(object).shape;
        let mut writes = Vec::with_capacity(added.len());
        for &key in added {
            let Some(location) = self.shapes.lookup(to, key) else {
                return;
            };
            let slots = self.objects.get(object).slots();
            writes.push((location.slot, slots[location.slot as usize]));
            if location.attributes.is_accessor() {
                writes.push((location.slot + 1, slots[location.slot as usize + 1]));
            }
        }
        let installs = &mut self.private_installs;
        if installs.major != self.majors {
            installs.by_list.clear();
            installs.major = self.majors;
        }
        let install = PrivateInstall {
            from,
            to,
            writes: writes.into_boxed_slice(),
        };
        installs.by_list.insert(list, install);
    }

    pub(super) fn install_private_methods_inner(
        &mut self,
        function: ObjectId,
        instance: Value,
    ) -> JsResult<()> {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Ok(());
        };
        let list = self.functions.get(state).fields;
        if list.is_none() {
            return Ok(());
        }
        let pairs: Vec<Value> = match self.objects.get(list).elements.view() {
            ElementsRef::Dense(values) => values.to_vec(),
            _ => return Ok(()),
        };
        let target = self.to_object(instance)?;
        self.ensure_can_add_private_element(target)?;
        // The object being built, the list of members and the names already installed are all
        // Rust locals between one member and the next.
        self.root_object(target);
        self.root_object(function);
        self.root_all(&pairs);
        let from = self
            .installs_by_layout(target)
            .then(|| self.objects.get(target).shape);
        let mut public = false;
        // A private member is installed once, so a reused instance is refused here.
        let mut added: smallvec::SmallVec<[PropertyKey; 8]> = smallvec::SmallVec::new();
        // Past a few members the names are asked of a set, a search of the list would square a
        // long class's count on every instance.
        let mut seen: Option<rustc_hash::FxHashSet<PropertyKey>> =
            (pairs.len() > 4 * 16).then(rustc_hash::FxHashSet::default);
        for entry in pairs.as_chunks::<4>().0 {
            self.count_step()?;
            let kind = entry[0].to_number().unwrap_or(0.0) as u32;
            if !matches!(kind, METHOD_MEMBER | GETTER_MEMBER | SETTER_MEMBER) {
                continue;
            }
            let key = match unpacked_key(entry[3]) {
                Some(key) => key,
                None => self.member_key(entry[1])?,
            };
            public |= !matches!(key, PropertyKey::Private(_));
            // A private member is stored *on* the object, so an object that refuses new
            // properties refuses these too.
            if matches!(key, PropertyKey::Private(_))
                && !self.objects.get(target).extensible()
                && !self.v8_private_elements
            {
                let name = self.describe_key(key);
                return self.throw_type_error(Message::DefineDisallowed, &[&name]);
            }
            let fresh = match &mut seen {
                Some(seen) => seen.insert(key),
                None => !added.contains(&key),
            };
            if matches!(key, PropertyKey::Private(_)) && fresh {
                // A getter and setter of one name are added together, so only new names are asked.
                if self.ordinary_own_property(target, key).is_some() {
                    let class = self.name_of_function(function);
                    let class = if class.is_empty() {
                        "anonymous".to_string()
                    } else {
                        class
                    };
                    return self
                        .throw_type_error(Message::InvalidPrivateBrandReinitialization, &[&class]);
                }
                added.push(key);
            }
            if kind == METHOD_MEMBER {
                let property = Property::data(entry[2], Attributes::NONE);
                self.ordinary_define_own_property(target, key, property)?;
            } else {
                // Straight onto the object rather than through `define_accessor`, this is a private
                // member, which a proxy must neither see nor forward.
                let existing = self.ordinary_own_property(target, key);
                let (mut get, mut set) = match existing {
                    Some(property) if property.is_accessor() => (property.value, property.setter),
                    _ => (Value::EMPTY, Value::EMPTY),
                };
                if kind == GETTER_MEMBER {
                    get = entry[2];
                } else {
                    set = entry[2];
                }
                let property = Property::accessor(get, set, Attributes::NONE);
                self.ordinary_define_own_property(target, key, property)?;
            }
        }
        // Every member a private name, so the next object of this layout takes the same at once.
        if let Some(from) = from
            && !public
        {
            self.remember_install(list, from, target, &added);
        }
        Ok(())
    }

    /// Makes `initializer` the class's field initializer, with its home and member list.
    pub(crate) fn set_initializer(
        &mut self,
        class: ObjectId,
        prototype: Value,
        initializer: Value,
    ) {
        if !initializer.is_object() {
            return;
        }
        let function = ObjectId::from_raw(initializer.as_handle());
        if prototype.is_object() {
            self.set_home_object(initializer, ObjectId::from_raw(prototype.as_handle()));
        }
        let Some(state) = self.own_state(class) else {
            return;
        };
        self.functions.get_mut(state).initializer = function;
        let list = self.functions.get(state).fields;
        if let Some(inner) = self.own_state(function) {
            self.functions.get_mut(inner).fields = list;
        }
    }

    /// The key of the `n`th computed field in a function's member list.
    pub(crate) fn field_key(&self, function: ObjectId, n: u32) -> Value {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Value::UNDEFINED;
        };
        let list = self.functions.get(state).fields;
        if list.is_none() {
            return Value::UNDEFINED;
        }
        let Some(values) = self.objects.get(list).elements.dense_values() else {
            return Value::UNDEFINED;
        };
        let mut seen = 0;
        for entry in values.as_chunks::<4>().0 {
            if entry[0].to_number().unwrap_or(0.0) as u32 == KEY_MEMBER {
                if seen == n {
                    return entry[1];
                }
                seen += 1;
            }
        }
        Value::UNDEFINED
    }

    /// Adds a private field to an object being made, learning the layout transition.
    pub(crate) fn define_private_field(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        target: ObjectId,
        name: Value,
        value: Value,
    ) -> JsResult<()> {
        let key = Self::private_key(name);
        let entry = code.caches.line(index as usize);
        let held = self.objects.get(target);
        if entry.learned == Learned::Definition
            && entry.shape == held.shape
            && entry.key == key
            && held.extensible()
            && matches!(*held.data(), ObjectData::Ordinary { .. })
        {
            let (slot, next) = (entry.slot as usize, entry.next);
            self.note_reshape(target);
            self.fit_field(next, value);
            let object = self.objects.get_mut(target);
            object.shape = next;
            if object.slots().len() <= slot {
                object
                    .slots_mut()
                    .resize(self.shapes.room_after(next, slot + 1), Value::UNDEFINED);
            }
            object.slots_mut()[slot] = value;
            return Ok(());
        }
        if !held.extensible() && !self.v8_private_elements {
            let name = self.describe_key(key);
            return self.throw_type_error(Message::DefineDisallowed, &[&name]);
        }
        // As in `set_private`, the value is held while the host's check may collect.
        let guard = self.root(value);
        let checked = self.ensure_can_add_private_element(target);
        self.unroot(guard);
        checked?;
        if self.ordinary_own_property(target, key).is_some() {
            let name = self.describe_key(key);
            return self.throw_type_error(Message::InvalidPrivateFieldReinitialization, &[&name]);
        }
        let property = Property::data(value, Attributes::WRITABLE);
        if !self.plainly_extensible(target) {
            self.ordinary_define_own_property(target, key, property)?;
            return Ok(());
        }
        self.unpristine(target);
        let shape = self.objects.get(target).shape;
        self.define_named(target, key, property);
        // Learned only where the new member is the last slot there is, as a public definition is,
        // then the count the layout needs is the slot and one more.
        let next = self.objects.get(target).shape;
        if self.learnable(shape)
            && self.learnable(next)
            && let Some(location) = self.shapes.lookup(next, key)
        {
            let count = self.shapes.get(next).slot_count;
            if count == location.slot + 1 {
                code.relearn(
                    index,
                    Cache {
                        shape,
                        slot: location.slot,
                        next,
                        key,
                        learned: Learned::Definition,
                        ..entry
                    },
                );
            }
        }
        Ok(())
    }

    pub(crate) fn set_home_object(&mut self, function: Value, home: ObjectId) {
        if !function.is_object() {
            return;
        }
        let object = ObjectId::from_raw(function.as_handle());
        if let Some(state) = self.own_state(object)
            && let FunctionKind::Js { home: slot, .. } = &mut self.functions.get_mut(state).kind
        {
            *slot = home;
        }
    }

    /// The `arguments` object of the running frame, built the first time it is asked for.
    pub(crate) fn build_arguments(&mut self) -> Value {
        let at = self.arguments_frame();
        self.build_arguments_of(at)
    }

    /// Which frame an `arguments` object is built from, past direct `eval` frames.
    pub(crate) fn arguments_frame(&self) -> usize {
        let mut at = self.frames.len().saturating_sub(1);
        while at > 0 && self.codes.get(self.frames[at].code).eval_ctx.is_some() {
            at -= 1;
        }
        at
    }

    /// The same for a frame further down, which is what `f.arguments` reads.
    pub(crate) fn build_arguments_of(&mut self, at: usize) -> Value {
        let existing = self.frames[at].arguments;
        if !existing.is_empty() {
            return existing;
        }
        let frame = &self.frames[at];
        let (args_base, argc) = (frame.args_base, frame.argc as usize);
        let values = self.stack[args_base..args_base + argc].to_vec();
        let frame = &self.frames[at];
        let (scope, code, function) = (frame.scope, frame.code, frame.function);
        let value = self.arguments_object(values, scope, code, function);
        self.frames[at].arguments = value;
        value
    }

    /// What `f.arguments` answers, a fresh unmapped copy of the parameter slots.
    pub(crate) fn copy_arguments_of(&mut self, at: usize) -> Value {
        let frame = &self.frames[at];
        let (args_base, argc, base) = (frame.args_base, frame.argc as usize, frame.base);
        let (code, function) = (frame.code, frame.function);
        let mut values = self.stack[args_base..args_base + argc].to_vec();
        let body = self.codes.get(code);
        if body.flags.contains(CodeFlags::SIMPLE_PARAMS) {
            let slots = argc.min(body.param_count as usize);
            values[..slots].copy_from_slice(&self.stack[base..base + slots]);
        }
        self.arguments_object(values, ScopeId::NONE, code, function)
    }

    /// An `arguments` object of `values`, mapped onto the parameters where sloppy and simple.
    pub(crate) fn arguments_object(
        &mut self,
        values: Vec<Value>,
        scope: ScopeId,
        code: CodeId,
        function: ObjectId,
    ) -> Value {
        let argc = values.len();
        let mut scope = scope;
        // The slots are the variable environment's, so the chain is walked back to it.
        while scope.is_some() && !self.scopes.get(scope).variable_environment() {
            scope = self.scopes.get(scope).parent;
        }
        let parameters = &self.codes.get(code).mapped_params;
        let map = if parameters.is_empty() || scope.is_none() {
            u32::MAX
        } else {
            // Read where they are, without a copy of the parameters' slots.
            let slots: Vec<u32> = (0..argc)
                .map(|index| parameters.get(index).copied().unwrap_or(u32::MAX))
                .collect();
            self.alloc_internal(Internal::Arguments(crate::heap::table::ArgumentsMap {
                scope,
                slots,
            }))
        };
        // `callee`. A strict function's `arguments` refuses to say what made it, the property is
        // there, is an accessor, and throws either way. A sloppy one's is the function itself.
        let flags = self.codes.get(code).flags;
        let mapped = !flags.contains(CodeFlags::STRICT) && flags.contains(CodeFlags::SIMPLE_PARAMS);

        // The layout is the same for every `arguments` object of its kind, so it is built once and
        // the object is an allocation and three slot writes.
        let shape = self.arguments_shape(mapped);
        let slot_count = self.shapes.get(shape).slot_count as usize;
        let (function_value, array_values) = (
            Value::object(function.raw()),
            Value::object(self.realm.array_values.raw()),
        );
        let thrower = Value::object(self.realm.throw_type_error.raw());
        let array = self.alloc_object_sized(shape, ObjectData::Arguments { map }, slot_count);
        let object = self.objects.get_mut(array);
        object.slots_mut()[0] = Value::from(argc);
        if mapped {
            object.slots_mut()[1] = function_value;
            object.slots_mut()[2] = array_values;
        } else {
            object.slots_mut()[1] = thrower;
            object.slots_mut()[2] = thrower;
            object.slots_mut()[3] = array_values;
        }
        if !values.is_empty() {
            let held = self.objects.get_mut(array);
            held.install_dense(values);
            if map != u32::MAX {
                held.map_elements();
            }
        }
        Value::object(array.raw())
    }

    /// Names a just-made function, as `const f = () => {}` does.
    ///
    /// Where it keeps the closure layout this is one slot write.
    ///
    /// # Errors
    /// Only from the general way, for a function whose layout has moved on.
    pub(crate) fn name_function(&mut self, object: ObjectId, name: StringId) -> JsResult<()> {
        let shape = self.objects.get(object).shape;
        if self.realm.is_closure_shape(shape) {
            // Slot 1 is `name`, `closure_shape` adds `length` and then it.
            self.objects
                .get_mut(object)
                .set_slot(1, Value::string(name.raw()));
            return Ok(());
        }
        let key = self.realm.keys.name;
        let property = Property::data(Value::string(name.raw()), Attributes::CONFIGURABLE);
        self.define_own_property(object, key, property)?;
        Ok(())
    }

    /// The layout every closure of this kind in this realm has, built once.
    ///
    /// Not guarded by `Shapes::holds`, a collection empties it instead.
    pub(super) fn closure_shape(&mut self, layout: ClosureLayout) -> ShapeId {
        let held = self.realm.closure_shapes[layout as usize];
        if held.is_some() {
            return held;
        }
        let realm = &self.realm;
        let prototype = match layout {
            ClosureLayout::Plain | ClosureLayout::Constructor => realm.function_prototype,
            ClosureLayout::Async => realm.async_function_prototype,
            ClosureLayout::Generator => realm.generator_function_prototype,
            ClosureLayout::AsyncGenerator => realm.async_generator_function_prototype,
        };
        let mut shape = self.root_shape(prototype, crate::heap::object::capacity::FUNCTION);
        let length_key = self.length_key();
        // Fields the engine writes whatever it is given into, they hold anything.
        shape = self.add_any_field(shape, length_key, Attributes::CONFIGURABLE);
        let name_key = self.realm.keys.name;
        shape = self.add_any_field(shape, name_key, Attributes::CONFIGURABLE);
        if layout.has_prototype() {
            let prototype_key = self.realm.keys.prototype;
            let attributes = Attributes::WRITABLE.with(Attributes::LAZY_PROTOTYPE);
            shape = self.add_any_field(shape, prototype_key, attributes);
        }
        // Before its prototype exists a kind's layout is not kept, the next closure asks again.
        if prototype.is_some() {
            self.realm.closure_shapes[layout as usize] = shape;
        }
        shape
    }

    /// The layout every `arguments` object of this realm has, built once.
    ///
    /// `length`, `callee`, `@@iterator` in the specification's order.
    pub(super) fn arguments_shape(&mut self, mapped: bool) -> ShapeId {
        // Not guarded by `Shapes::holds`, since a swept shape's id is reused.
        let held = if mapped {
            self.realm.arguments_shape
        } else {
            self.realm.arguments_shape_strict
        };
        if held.is_some() {
            return held;
        }
        let object_prototype = self.realm.object_prototype;
        // `length`, `callee`, a strict one's an accessor, two slots, and `@@iterator`.
        let slots = if mapped { 3 } else { 4 };
        let mut shape = self.root_shape(
            object_prototype,
            crate::heap::object::capacity::exactly(slots),
        );
        let length_key = self.length_key();
        shape = self.add_any_field(shape, length_key, Attributes::BUILTIN);
        let callee_key = self.key("callee");
        let callee = if mapped {
            Attributes::BUILTIN
        } else {
            Attributes::NONE.with(Attributes::ACCESSOR)
        };
        shape = self.add_any_field(shape, callee_key, callee);
        let iterator_key = PropertyKey::Symbol(self.realm.symbol(WellKnown::Iterator));
        shape = self.add_any_field(shape, iterator_key, Attributes::BUILTIN);
        if mapped {
            self.realm.arguments_shape = shape;
        } else {
            self.realm.arguments_shape_strict = shape;
        }
        shape
    }

    /// Builds a class, the constructor, its prototype, and the link between them.
    ///
    /// # Errors
    /// A `TypeError` if the `extends` clause is not a constructor.
    pub(crate) fn make_class(
        &mut self,
        constructor: Value,
        heritage: Value,
        scope: ScopeId,
    ) -> JsResult<(Value, Value)> {
        // `heritage` is empty for no `extends`, `null` for `extends null`, and a constructor
        // otherwise, three cases with three different prototype chains.
        let (parent_prototype, parent_constructor) = if heritage.is_empty() {
            (self.realm.object_prototype, self.realm.function_prototype)
        } else if heritage.is_null() {
            (ObjectId::NONE, self.realm.function_prototype)
        } else {
            if !self.is_constructor(heritage) {
                let shown = self.describe(heritage);
                return self.throw_type_error(Message::ExtendsValueNotConstructor, &[&shown]);
            }
            let parent = ObjectId::from_raw(heritage.as_handle());
            let key = self.realm.keys.prototype;
            let prototype = self.get(parent, key)?;
            let proto = if prototype.is_object() {
                ObjectId::from_raw(prototype.as_handle())
            } else if prototype.is_null() {
                ObjectId::NONE
            } else {
                let shown = self.describe(prototype);
                return self.throw_type_error(Message::PrototypeParentNotAnObject, &[&shown]);
            };
            (proto, parent)
        };

        let prototype = self.new_object(parent_prototype);
        let class = if constructor.is_object() {
            ObjectId::from_raw(constructor.as_handle())
        } else {
            // A supplied constructor keeps the class's text in a slot for `C.toString()`, and the
            // scope the class was made in, which it never reads, for an inspector's `[[Scopes]]`.
            let supplied = self.make_native("", 0, |_, this, _| Ok(this));
            if let ObjectData::Function { scope: held, .. } =
                self.objects.get_mut(supplied).data_mut()
            {
                *held = scope;
            }
            if constructor.is_string() {
                self.set_internal_slot(supplied, "sourceText", constructor);
            }
            supplied
        };
        self.set_unreached_prototype(class, parent_constructor);

        if let Some(state) = self.own_state(class) {
            let function = self.functions.get_mut(state);
            function.constructor = if heritage.is_empty() {
                ConstructorKind::ClassBase
            } else if constructor.is_object() {
                ConstructorKind::Derived
            } else {
                ConstructorKind::DefaultDerived
            };
            function.this_mode = ThisMode::Strict;
            if let FunctionKind::Js { home, .. } = &mut function.kind {
                *home = prototype;
            }
        }

        let prototype_key = self.realm.keys.prototype;
        let property = Property::data(Value::object(prototype.raw()), Attributes::NONE);
        self.define_own_property(class, prototype_key, property)?;
        let constructor_key = self.realm.keys.constructor;
        let property = Property::data(Value::object(class.raw()), Attributes::BUILTIN);
        self.define_own_property(prototype, constructor_key, property)?;

        Ok((Value::object(class.raw()), Value::object(prototype.raw())))
    }
}

/// Whether a literal's integer-only arrays share one run.
pub(crate) fn shares_literal(
    array: &crate::bytecode::ArrayConstant,
    next: Option<crate::bytecode::Instr>,
) -> bool {
    array.kind == crate::heap::object::kind::PACKED_SMI
        && array.capacity as usize == array.values.len()
        && !array.values.is_empty()
        && matches!(next, Some(crate::bytecode::Instr::InitProp { .. }))
        && crate::heap::object::cow_literals()
}

/// A delay in milliseconds as a monotonic span, clamped to `0..=2^31` as a browser does.
#[must_use]
pub(crate) fn after(millis: f64) -> std::time::Duration {
    let millis = if millis.is_finite() {
        millis.clamp(0.0, 2_147_483_648.0)
    } else {
        0.0
    };
    std::time::Duration::from_secs_f64(millis / 1000.0)
}

/// Milliseconds since the epoch.
pub(crate) fn now_millis() -> f64 {
    let nanos = crate::os::time::wall_nanos();
    if nanos < 0 { 0.0 } else { nanos as f64 / 1e6 }
}

#[cfg(test)]
mod lazy_prototype_tests {
    use crate::Engine;
    use crate::heap::object::ObjectId;
    use crate::heap::shape::Attributes;
    use crate::value::Value;

    #[test]
    fn unobserved_closure_prototype_survives_collection_without_an_object() {
        let mut engine = Engine::new();
        let function = engine
            .eval("globalThis.pending = function pending() { return 17; }; pending")
            .unwrap();
        let function = ObjectId::from_raw(function.as_handle());
        let key = engine.realm.keys.prototype;
        let shape = engine.objects.get(function).shape;
        let location = engine.shapes.lookup(shape, key).unwrap();
        assert!(location.attributes.contains(Attributes::LAZY_PROTOTYPE));
        assert_eq!(engine.shapes.get(shape).slot_count, 3);
        // Its three values in the record itself, and no run past them.
        let held = engine.objects.get(function);
        assert_eq!(held.slots().len(), usize::from(held.capacity().slots()));
        assert_eq!(engine.eval_to_string("pending()").unwrap(), "17");
        assert!(engine.ordinary_own_keys(function).contains(&key));
        engine.collect();
        assert_eq!(engine.objects.get(function).shape, shape);
        let objects = engine.objects.len();
        let property = engine.ordinary_own_property(function, key).unwrap();
        assert_eq!(engine.objects.len(), objects + 1);
        assert_eq!(property.attributes, Attributes::WRITABLE);
        assert!(property.value.is_object());
        assert_ne!(engine.objects.get(function).shape, shape);
        engine.collect();
        assert_eq!(
            engine.ordinary_own_property(function, key).unwrap(),
            property
        );
        let prototype = ObjectId::from_raw(property.value.as_handle());
        let constructor = engine.realm.keys.constructor;
        assert_eq!(
            engine.get(prototype, constructor).unwrap(),
            Value::object(function.raw())
        );
    }

    #[test]
    fn lazy_function_prototypes_preserve_descriptors_and_receivers() {
        let source = r"
            'use strict';
            function check() {
                const f = function f(x) { this.x = x; };
                if (Reflect.ownKeys(f).join() !== 'length,name,prototype') return false;
                f.extra = 17;
                delete f.name;
                Object.defineProperty(f, 'name', { value: 'changed', writable: true, enumerable: true, configurable: true });
                if (Reflect.ownKeys(f).join() !== 'length,prototype,extra,name') return false;
                const d = Object.getOwnPropertyDescriptor(f, 'prototype');
                const p = d.value;
                if (d.get !== undefined || d.set !== undefined || !d.writable
                    || d.enumerable || d.configurable || p.constructor !== f) return false;
                const backlink = Object.getOwnPropertyDescriptor(p, 'constructor');
                if (!backlink.writable || !backlink.configurable || backlink.enumerable) return false;
                const child = Object.create(f);
                if (child.prototype !== p || Reflect.get(f, 'prototype', null) !== p
                    || Reflect.get(child, 'prototype', {}) !== p
                    || Reflect.get(new Proxy(f, {}), 'prototype', {}) !== p) return false;
                if (Reflect.deleteProperty(f, 'prototype') || Object.keys(f).join() !== 'extra,name') return false;
                let strictDelete = false;
                try { delete f.prototype; } catch (error) { strictDelete = error instanceof TypeError; }
                if (!strictDelete || !('prototype' in f) || !Object.hasOwn(f, 'prototype')) return false;
                const unread = function () {};
                Object.setPrototypeOf(unread, null);
                const inherited = Object.create(unread);
                const original = Reflect.get(inherited, 'prototype', 1);
                if (original.constructor !== unread || Object.getPrototypeOf(original) !== Object.prototype) return false;
                const overwritten = function () {};
                const replacement = { tag: 9 };
                overwritten.prototype = replacement;
                if (overwritten.prototype !== replacement || Object.getPrototypeOf(new overwritten()) !== replacement) return false;
                const defined = function () {};
                Object.defineProperty(defined, 'prototype', { value: replacement, writable: false });
                if (defined.prototype !== replacement || Reflect.set(defined, 'prototype', {})) return false;
                const locked = function () {};
                Object.defineProperty(locked, 'prototype', { writable: false });
                if (locked.prototype.constructor !== locked || Reflect.set(locked, 'prototype', {})) return false;
                const frozen = Object.freeze(function () {});
                const fd = Reflect.getOwnPropertyDescriptor(frozen, 'prototype');
                if (fd.writable || fd.enumerable || fd.configurable || fd.value.constructor !== frozen
                    || !Object.isFrozen(frozen) || !Object.isExtensible(fd.value)) return false;
                const sealed = Object.seal(function () {});
                if (!Reflect.set(sealed, 'prototype', replacement) || sealed.prototype !== replacement) return false;
                const closed = Object.preventExtensions(function () {});
                if (closed.prototype.constructor !== closed || !Reflect.set(closed, 'prototype', replacement)) return false;
                const refused = function () {};
                if (Reflect.defineProperty(refused, 'prototype', { configurable: true })
                    || Reflect.defineProperty(refused, 'prototype', { enumerable: true })
                    || Reflect.defineProperty(refused, 'prototype', { get() { return 1; } })) return false;
                if (!Reflect.defineProperty(refused, 'prototype', {}) || refused.prototype.constructor !== refused) return false;
                const reshaped = function () {};
                Object.defineProperty(reshaped, 'name', { get() { return 'renamed'; } });
                delete reshaped.length;
                for (let field = 0; field < 40; field++) reshaped['field' + field] = field;
                delete reshaped.field7;
                Object.setPrototypeOf(reshaped, {});
                Object.preventExtensions(reshaped);
                const reshapedKeys = Reflect.ownKeys(reshaped).join();
                const reshapedPrototype = reshaped.prototype;
                if (reshapedPrototype.constructor !== reshaped || reshaped.name !== 'renamed'
                    || reshaped.field39 !== 39 || Object.hasOwn(reshaped, 'field7')
                    || Reflect.ownKeys(reshaped).join() !== reshapedKeys) return false;
                let ownKeysRejected = false;
                try { Reflect.ownKeys(new Proxy(function () {}, { ownKeys() { return ['length', 'name']; } })); }
                catch (error) { ownKeysRejected = error instanceof TypeError; }
                if (!ownKeysRejected) return false;
                const arrow = () => 1;
                const method = ({ m() {} }).m;
                const asyncFunction = async function () {};
                const generator = function* () {};
                const asyncGenerator = async function* () {};
                if (Object.hasOwn(arrow, 'prototype') || Object.hasOwn(method, 'prototype')
                    || Object.hasOwn(asyncFunction, 'prototype') || Object.hasOwn(f.bind(null), 'prototype')) return false;
                if (!Object.hasOwn(generator, 'prototype') || Object.hasOwn(generator.prototype, 'constructor')
                    || !Object.hasOwn(asyncGenerator, 'prototype')) return false;
                class Base { constructor() { this.base = 1; } }
                class Derived extends Base {}
                const instance = new Derived();
                return instance.base === 1 && instance instanceof Derived && instance instanceof Base
                    && Object.getOwnPropertyDescriptor(Base, 'prototype').writable === false
                    && (new Function('return 7')).prototype.constructor() === 7;
            }
            let correct = true;
            for (let i = 0; i < 32; i++) correct = check() && correct;
            correct
        ";
        for mode in 0..3 {
            let mut engine = Engine::new();
            engine.set_compiling(mode != 0);
            engine.stress_jit(1);
            if mode == 2 {
                engine.stress_gc(1);
            }
            assert_eq!(
                engine.eval_to_string(source).unwrap(),
                "true",
                "mode {mode}"
            );
        }
    }

    #[test]
    fn hot_prototype_reads_handle_fresh_closures_and_later_overwrites() {
        let source = r"
            function make(offset) { return function Point(x) { this.x = x + offset; }; }
            function read(object) { return object.prototype; }
            function put(object, value) { object.prototype = value; }
            function construct(C, value) { return new C(value); }
            let first = make(0);
            let old = read(first);
            for (let warm = 0; warm < 600; warm++) {
                if (read(first) !== old) throw new Error('warm prototype changed');
                if (construct(first, warm).x !== warm) throw new Error('warm constructor changed');
            }
            let correct = true;
            for (let i = 0; i < 800; i++) {
                const C = make(i);
                const inheritor = Object.create(C);
                const p = read(C);
                if (p === old || p.constructor !== C || read(inheritor) !== p) correct = false;
                const instance = construct(C, i);
                if (instance.x !== i + i || !(instance instanceof C) || Object.getPrototypeOf(instance) !== p) correct = false;
                const replacement = { iteration: i };
                put(C, replacement);
                if (read(C) !== replacement || read(inheritor) !== replacement || instance instanceof C) correct = false;
                const later = construct(C, 1);
                if (Object.getPrototypeOf(later) !== replacement || later.x !== i + 1 || !(later instanceof C)) correct = false;
                const untouched = make(i);
                put(untouched, replacement);
                if (read(untouched) !== replacement) correct = false;
                old = p;
            }
            correct
        ";
        for mode in 0..3 {
            let mut engine = Engine::new();
            engine.set_compiling(mode != 0);
            engine.stress_jit(1);
            if mode == 2 {
                engine.stress_gc(1);
            }
            assert_eq!(
                engine.eval_to_string(source).unwrap(),
                "true",
                "mode {mode}"
            );
            if mode != 0 {
                assert!(
                    engine.jit_counters().entered > 0,
                    "prototype checks never entered generated code"
                );
            }
        }
    }

    #[test]
    fn lazy_prototypes_use_the_creation_realm_before_and_after_gc() {
        for interpreted in [true, false] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            engine.stress_gc(1);
            let remote = engine.create_realm();
            let (function, frozen, prototype) = engine.in_realm(remote, |engine| {
                engine.eval("globalThis.remoteA = function RemoteA(x) { this.x = x; }; globalThis.remoteB = function RemoteB() {};").unwrap();
                let a = engine.eval("remoteA").unwrap();
                let b = engine.eval("remoteB").unwrap();
                (a, b, engine.realm.object_prototype)
            });
            let global = engine.realm.global;
            for (name, value) in [
                ("remoteA", function),
                ("remoteB", frozen),
                ("remoteObjectPrototype", Value::object(prototype.raw())),
            ] {
                let key = engine.key(name);
                engine.define_builtin(global, key, value);
            }
            engine.collect();
            assert_eq!(engine.eval_to_string(r"
                Object.setPrototypeOf(remoteA, null);
                Object.preventExtensions(remoteA);
                Object.freeze(remoteB);
                globalThis.keptPrototype = Reflect.get(remoteA, 'prototype', {});
                const frozenPrototype = Object.getOwnPropertyDescriptor(remoteB, 'prototype').value;
                Object.getPrototypeOf(keptPrototype) === remoteObjectPrototype
                    && Object.getPrototypeOf(frozenPrototype) === remoteObjectPrototype
                    && keptPrototype.constructor === remoteA && frozenPrototype.constructor === remoteB
                    && Object.getPrototypeOf(new remoteA(8)) === keptPrototype
                    && Object.getPrototypeOf(Reflect.construct(function () {}, [], remoteA)) === keptPrototype
            ").unwrap(), "true");
            engine.collect();
            assert_eq!(engine.eval_to_string("keptPrototype === remoteA.prototype && keptPrototype.constructor === remoteA && new remoteA(9).x === 9").unwrap(), "true");
        }
    }

    #[test]
    fn each_kind_of_closure_takes_its_layout_and_a_generators_prototype_is_made_on_demand() {
        for interpreted in [true, false] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            engine.stress_gc(1);
            let remote = engine.create_realm();
            let (function, generators) = engine.in_realm(remote, |engine| {
                engine
                    .eval("globalThis.remoteG = function* () { yield 1; };")
                    .unwrap();
                (
                    engine.eval("remoteG").unwrap(),
                    engine.realm.generator_prototype,
                )
            });
            let global = engine.realm.global;
            for (name, value) in [
                ("remoteG", function),
                ("remoteGenerators", Value::object(generators.raw())),
            ] {
                let key = engine.key(name);
                engine.define_builtin(global, key, value);
            }
            engine.collect();
            // Made by a body run often enough to be compiled, each kind under its own prototype,
            // and a generator's `prototype` read first after its first generator was made.
            assert_eq!(engine.eval_to_string(r"
                const GF = Object.getPrototypeOf(function* () {});
                const AGF = Object.getPrototypeOf(async function* () {});
                const AF = Object.getPrototypeOf(async function () {});
                const own = (object, key) => Object.prototype.hasOwnProperty.call(object, key);
                function make(i) {
                    return [function* () { yield i; }, async function* () { yield i; },
                        async function () { return i; }, async (x) => x, { *m() { yield i; } }.m,
                        function () {}, () => i, function* () {}.bind(null)];
                }
                let ok = GF[Symbol.toStringTag] === 'GeneratorFunction'
                    && AGF[Symbol.toStringTag] === 'AsyncGeneratorFunction'
                    && AF[Symbol.toStringTag] === 'AsyncFunction';
                for (let round = 0; round < 8; round++) {
                    const [g, ag, a, arrow, m, f, plain, bound] = make(round);
                    ok = ok && Object.getPrototypeOf(g) === GF && Object.getPrototypeOf(ag) === AGF
                        && Object.getPrototypeOf(a) === AF && Object.getPrototypeOf(arrow) === AF
                        && Object.getPrototypeOf(m) === GF && Object.getPrototypeOf(bound) === GF
                        && Object.getPrototypeOf(f) === Function.prototype
                        && Object.getPrototypeOf(plain) === Function.prototype
                        && Reflect.ownKeys(g).join() === 'length,name,prototype'
                        && Reflect.ownKeys(ag).join() === 'length,name,prototype'
                        && Reflect.ownKeys(m).join() === 'length,name,prototype'
                        && Reflect.ownKeys(a).join() === 'length,name';
                    const first = g();
                    const held = Object.getOwnPropertyDescriptor(g, 'prototype');
                    ok = ok && Object.getPrototypeOf(first) === g.prototype && first.next().value === round
                        && held.writable && !held.enumerable && !held.configurable
                        && Object.getPrototypeOf(g.prototype) === GF.prototype && !own(g.prototype, 'constructor')
                        && Object.getPrototypeOf(ag.prototype) === AGF.prototype && !own(ag.prototype, 'constructor')
                        && Object.getPrototypeOf(m()) === m.prototype;
                }
                ok && Object.getPrototypeOf(remoteG.prototype) === remoteGenerators
                    && Object.getPrototypeOf(remoteG()) === remoteG.prototype
            ").unwrap(), "true");
        }
    }
}

#[cfg(test)]
mod private_array_output_tests {
    use super::{ARRAY_OUTPUT_WRITES, ArraySpeciesResult};
    use crate::Engine;
    use crate::heap::object::{MAX_DENSE, ObjectId, PropertyKey};
    use crate::heap::shape::Attributes;
    use crate::value::Value;

    fn writes() -> (usize, usize) {
        ARRAY_OUTPUT_WRITES.with(std::cell::Cell::get)
    }

    fn since(before: (usize, usize)) -> (usize, usize) {
        let now = writes();
        (now.0 - before.0, now.1 - before.1)
    }

    fn collecting_engine(interpreted: bool, every: usize) -> Engine {
        let mut engine = Engine::new();
        engine.set_compiling(!interpreted);
        engine.stress_jit(1);
        engine.stress_gc(every);
        let global = engine.realm.global;
        engine.method(global, "gc", 0, |engine, _, _| {
            engine.collect();
            Ok(Value::UNDEFINED)
        });
        engine
    }

    fn result(engine: &mut Engine, expression: &str, length: u64) -> ArraySpeciesResult {
        let original = engine.eval(expression).unwrap();
        let original = ObjectId::from_raw(original.as_handle());
        engine.root_object(original);
        engine.array_species_result(original, length).unwrap()
    }

    #[test]
    fn an_arrow_made_in_a_constructor_returns_its_own_answer() {
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 0);
            engine.eval("globalThis.hot = 0").unwrap();
            let answer = engine
                .eval(
                    "class Holder { constructor() { this.n = 7; this.cb = () => this.n; } }
                     let bad = 0;
                     for (let i = 0; i < 200000; i++) {
                         const h = new Holder();
                         if (h.cb() !== 7) bad++;
                     }
                     bad",
                )
                .unwrap();
            assert_eq!(answer, Value::int(0), "interpreted={interpreted}");
        }
    }

    #[test]
    fn a_weak_map_held_by_another_weak_map_keeps_its_values() {
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 1);
            // The payload is reachable only through the inner map's entry.
            let answer = engine
                .eval(
                    "const outerKey = {}, innerKey = {};
                     const outer = new WeakMap();
                     (() => { const inner = new WeakMap();
                              inner.set(innerKey, { tag: 'kept' });
                              outer.set(outerKey, inner); })();
                     gc(); gc();
                     const back = outer.get(outerKey).get(innerKey);
                     back !== undefined && back.tag === 'kept'",
                )
                .unwrap();
            assert_eq!(answer, Value::bool(true), "interpreted={interpreted}");
        }
    }

    #[test]
    fn private_array_output_admission_is_allocation_provenance() {
        let cases = [
            ("[1]", true),
            ("({0: 1, length: 1})", true),
            ("Object.assign([1], {constructor: undefined})", true),
            (
                "Object.assign([1], {constructor: {[Symbol.species]: null}})",
                true,
            ),
            (
                "Object.assign([1], {constructor: {[Symbol.species]: Array}})",
                true,
            ),
            (
                "Object.assign([1], {constructor: {[Symbol.species]: function () { return []; }}})",
                false,
            ),
            (
                "Object.assign([1], {constructor: {[Symbol.species]: new Proxy(Array, {})}})",
                false,
            ),
            (
                "Object.assign([1], {constructor: {[Symbol.species]: Array.bind(null)}})",
                false,
            ),
        ];
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 1);
            for (source, private) in cases {
                engine
                    .in_root_scope(|engine| {
                        let out = result(engine, source, 1);
                        assert_eq!(out.private, private, "{source}");
                        engine.collect();
                        let before = writes();
                        out.create_data_property(engine, 0, Value::int(17))?;
                        assert_eq!(
                            since(before),
                            if private { (1, 0) } else { (0, 1) },
                            "{source}"
                        );
                        let property = engine
                            .ordinary_own_property(out.object(), PropertyKey::Index(0))
                            .unwrap();
                        assert_eq!(property.value, Value::int(17));
                        assert_eq!(property.attributes, Attributes::DEFAULT);
                        Ok(())
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn private_array_output_keeps_holes_input_mutation_and_own_data_writes() {
        let source = r"
            (function () {
                let events = '', setterHits = 0;
                const input = [1, , 3, 4];
                Object.defineProperty(input, '0', { configurable: true, get() { events += 'g;'; gc(); return 1; } });
                try {
                    const mapped = input.map(function (value, index, original) {
                        events += 'm' + index + ';';
                        if (original !== input) throw new Error('wrong callback source');
                        if (index === 0) {
                            delete original[2];
                            original[1] = 20;
                            original.length = 3;
                            original[3] = 90;
                            original[4] = 99;
                            Object.defineProperty(Array.prototype, '0', {
                                configurable: true, set(value) { setterHits++; }
                            });
                        }
                        gc();
                        return { n: value + index };
                    });
                    if (mapped.length !== 4 || mapped[0].n !== 1 || mapped[1].n !== 21
                        || Object.hasOwn(mapped, '2') || mapped[3].n !== 93) return false;
                    const filtered = mapped.filter(function (value, index, original) {
                        events += 'f' + index + ';';
                        if (original !== mapped) throw new Error('wrong filter source');
                        if (index === 0) {
                            delete original[3];
                            original[2] = { n: 30 };
                        }
                        gc();
                        return value.n >= 20;
                    });
                    gc();
                    const descriptor = Object.getOwnPropertyDescriptor(filtered, '0');
                    return events === 'g;m0;m1;m3;f0;f1;f2;'
                        && setterHits === 0 && filtered.length === 2
                        && filtered[0] === mapped[1] && filtered[1] === mapped[2]
                        && descriptor.value.n === 21 && descriptor.writable
                        && descriptor.enumerable && descriptor.configurable;
                } finally { delete Array.prototype[0]; }
            })()
        ";
        for interpreted in [true, false] {
            for every in [0, 1, 17] {
                let mut engine = collecting_engine(interpreted, every);
                let before = writes();
                assert_eq!(engine.eval_to_string(source).unwrap(), "true");
                assert_eq!(since(before), (5, 0));
            }
        }
    }

    #[test]
    fn private_array_output_custom_leaked_frozen_reused_and_proxy_results_stay_generic() {
        let source = r"
            (function () {
                let leaked, calls = 0, failed = false;
                const input = [4, 5];
                input.constructor = { [Symbol.species]: function (length) {
                    if (length !== 2) throw new Error('wrong species length');
                    leaked = ['old']; return leaked;
                }};
                try {
                    input.map(function (value, index) {
                        calls++;
                        if (index === 0 && leaked[0] !== 'old') throw new Error('early write');
                        if (index === 1) {
                            if (leaked[0] !== 40) throw new Error('missing first write');
                            Object.freeze(leaked);
                        }
                        gc();
                        return value * 10;
                    });
                } catch (error) { failed = error instanceof TypeError; }
                if (!failed || calls !== 2 || leaked.length !== 1 || leaked[0] !== 40) return false;
                const reused = [1, 2, 3];
                reused.constructor = { [Symbol.species]: function () { return reused; } };
                const same = reused.map(function (value, index, original) {
                    if (index === 0) original[2] = 9;
                    gc(); return value * 10;
                });
                if (same !== reused || same.join() !== '10,20,90') return false;
                let traps = '';
                const target = [];
                const proxy = new Proxy(target, { defineProperty(object, key, descriptor) {
                    traps += key + ':' + descriptor.value + ';';
                    if (!descriptor.writable || !descriptor.enumerable || !descriptor.configurable)
                        throw new Error('wrong descriptor');
                    gc(); return Reflect.defineProperty(object, key, descriptor);
                }});
                const proxied = [2, 3];
                proxied.constructor = { [Symbol.species]: function () { return proxy; } };
                if (proxied.map(function (value) { return value * 2; }) !== proxy
                    || target.join() !== '4,6' || traps !== '0:4;1:6;') return false;
                const frozen = Object.freeze([]);
                const filtering = [1, 2];
                filtering.constructor = { [Symbol.species]: function (length) {
                    if (length !== 0) throw new Error('wrong filter species length');
                    return frozen;
                }};
                calls = 0; failed = false;
                try { filtering.filter(function (value) { calls++; gc(); return value === 2; }); }
                catch (error) { failed = error instanceof TypeError; }
                return failed && calls === 2 && frozen.length === 0;
            })()
        ";
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 1);
            let before = writes();
            assert_eq!(engine.eval_to_string(source).unwrap(), "true");
            assert_eq!(since(before), (0, 8));
        }
    }

    #[test]
    fn private_array_output_preserves_species_getters_and_abrupt_completion_order() {
        let source = r"
            (function () {
                let events = '';
                const input = [2, 3];
                const holder = { get [Symbol.species]() { events += 's;'; gc(); return Array; } };
                Object.defineProperty(input, 'constructor', {
                    configurable: true, get() { events += 'c;'; gc(); return holder; }
                });
                const out = input.map(function (value, index) { events += 'm' + index + ';'; gc(); return value + 1; });
                if (events !== 'c;s;m0;m1;' || out.join() !== '3,4') return false;
                const marker = {};
                Object.defineProperty(input, 'constructor', { get() { events += 'throw;'; throw marker; } });
                try { input.filter(function () { events += 'unexpected;'; }); return false; }
                catch (error) { if (error !== marker) return false; }
                const pair = Proxy.revocable(Array, {});
                pair.revoke();
                const revoked = [1];
                revoked.constructor = { [Symbol.species]: pair.proxy };
                try { revoked.map(function () { events += 'unexpected;'; }); return false; }
                catch (error) { if (!(error instanceof TypeError)) return false; }
                return events === 'c;s;m0;m1;throw;';
            })()
        ";
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 1);
            let before = writes();
            assert_eq!(engine.eval_to_string(source).unwrap(), "true");
            assert_eq!(since(before), (2, 0));
        }
    }

    #[test]
    fn private_array_output_preserves_foreign_default_fallback_and_explicit_foreign_species() {
        for interpreted in [true, false] {
            let mut engine = collecting_engine(interpreted, 1);
            let remote = engine.create_realm();
            let (array, constructor, prototype) = engine.in_realm(remote, |engine| {
                let array = engine.eval(r"
                    globalThis.remoteInput = [3, , 5];
                    Object.defineProperty(Array, Symbol.species, {
                        configurable: true, get() { throw new Error('foreign species must not be read'); }
                    });
                    remoteInput
                ").unwrap();
                (array, engine.realm.array_constructor, engine.realm.array_prototype)
            });
            let global = engine.realm.global;
            for (name, value) in [
                ("remoteInput", array),
                ("RemoteArray", Value::object(constructor.raw())),
                ("remoteArrayPrototype", Value::object(prototype.raw())),
            ] {
                let key = engine.key(name);
                engine.define_builtin(global, key, value);
            }
            engine.collect();
            let before = writes();
            assert_eq!(engine.eval_to_string(r"
                (function () {
                    const local = Array.prototype.map.call(remoteInput, function (value) { gc(); return value + 1; });
                    if (Object.getPrototypeOf(local) !== Array.prototype || local.length !== 3
                        || local[0] !== 4 || Object.hasOwn(local, '1') || local[2] !== 6) return false;
                    const input = [7];
                    input.constructor = { [Symbol.species]: RemoteArray };
                    const foreign = input.map(function (value) { gc(); return value + 1; });
                    return Object.getPrototypeOf(foreign) === remoteArrayPrototype
                        && foreign.length === 1 && foreign[0] === 8;
                })()
            ").unwrap(), "true");
            assert_eq!(since(before), (2, 1));
        }
    }

    #[test]
    fn private_array_output_retains_sparse_limits_large_named_keys_and_budget_collection() {
        let mut engine = collecting_engine(true, 0);
        engine
            .in_root_scope(|engine| {
                let out = result(engine, "({})", u64::from(u32::MAX));
                assert!(out.private);
                let before = writes();
                out.create_data_property(engine, 0, Value::int(10))?;
                assert!(engine.objects.get(out.object()).elements.is_dense());
                let bytes = engine.uncounted_bytes;
                for (index, value) in [(1025, 20), (MAX_DENSE, 30), (PropertyKey::MAX_INDEX, 40)] {
                    out.create_data_property(engine, u64::from(index), Value::int(value))?;
                }
                assert!(engine.objects.get(out.object()).elements.is_sparse());
                assert!(
                    engine.uncounted_bytes > bytes,
                    "sparse insertions retain byte accounting"
                );
                out.create_data_property(
                    engine,
                    u64::from(PropertyKey::MAX_INDEX) + 1,
                    Value::int(50),
                )?;
                assert_eq!(
                    since(before),
                    (4, 1),
                    "2^32 - 1 is a named property, never an array index"
                );
                assert_eq!(engine.length_of(out.object())?, u64::from(u32::MAX));
                let key = engine.index_key(u64::from(PropertyKey::MAX_INDEX) + 1);
                assert_eq!(engine.get(out.object(), key)?, Value::int(50));
                assert!(!engine.has_property(out.object(), PropertyKey::Index(1))?);
                let held = engine.new_ordinary_object();
                let shape = engine.objects.get(held).shape;
                // Force the next sparse accounting check without allocating megabytes of elements.
                // The inserted value is reachable only through the rooted output when it collects.
                engine.uncounted_bytes = usize::MAX / 2;
                engine.heap_budget = 0;
                let failed = out.create_data_property(
                    engine,
                    u64::from(MAX_DENSE + 1),
                    Value::object(held.raw()),
                );
                engine.heap_budget = usize::MAX;
                assert!(
                    failed.is_err(),
                    "the private writer must preserve the heap-budget refusal"
                );
                assert_eq!(
                    engine.uncounted_bytes, 0,
                    "sparse accounting ran its collection/budget check"
                );
                assert_eq!(
                    engine.objects.get(held).shape,
                    shape,
                    "the stored object survived collection"
                );
                assert_eq!(since(before), (5, 1));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn private_array_output_writes_after_actual_compiled_callback_entries_and_collection() {
        let mut engine = collecting_engine(false, 0);
        engine
            .eval(
                r"
            function privateOutputMap(value) { return { n: value + 1 }; }
            for (let warm = 0; warm < 1500; warm++) [1].map(privateOutputMap);
        ",
            )
            .unwrap();
        assert!(
            engine.jit_counters().entered > 0,
            "warmup entered generated code"
        );
        engine
            .in_root_scope(|engine| {
                let callback = engine.eval("privateOutputMap")?;
                engine.root(callback);
                let map = engine.eval("Array.prototype.map")?;
                engine.root(map);
                let input = engine.new_array(vec![Value::int(40), Value::int(41)]);
                engine.root_object(input);
                engine.stress_gc(1);
                engine.collect();
                let compiled = engine.jit_counters().entered;
                let before = writes();
                // The callback has no other calls. These completions therefore belong to the two
                // actual callback activations, rather than an unrelated warmed outer function.
                let out = engine.call(map, Value::object(input.raw()), &[callback])?;
                assert!(
                    engine.jit_counters().entered >= compiled + 2,
                    "both callbacks completed through compiled entries"
                );
                assert_eq!(since(before), (2, 0));
                let out = ObjectId::from_raw(out.as_handle());
                engine.root_object(out);
                engine.collect();
                let key = engine.key("n");
                for (index, expected) in [(0, 41), (1, 42)] {
                    let value = engine.get(out, PropertyKey::Index(index))?;
                    assert_eq!(
                        engine.get(ObjectId::from_raw(value.as_handle()), key)?,
                        Value::int(expected)
                    );
                }
                Ok(())
            })
            .unwrap();
    }
}

#[cfg(test)]
mod job_realm_tests {
    use crate::Engine;

    #[test]
    fn a_job_runs_in_its_functions_realm() {
        let mut engine = Engine::new();
        let other = engine.create_realm();
        let handler = engine
            .in_realm(other, |engine| engine.eval("(function () { return 1; })"))
            .unwrap();
        let job = crate::engine::Job::Call(handler, Vec::new());
        assert_eq!(engine.realm_index, 0);
        assert_eq!(engine.job_realm(&job), u32::try_from(other).unwrap());
        let own = engine.eval("(function () { return 2; })").unwrap();
        assert_eq!(
            engine.job_realm(&crate::engine::Job::Call(own, Vec::new())),
            0
        );
    }

    #[test]
    fn draining_the_queue_leaves_the_realm_it_began_in() {
        let mut engine = Engine::new();
        let other = engine.create_realm();
        let handler = engine
            .in_realm(other, |engine| {
                engine.eval("(function () { globalThis.ran = true; })")
            })
            .unwrap();
        engine.push_job(crate::engine::Job::Call(handler, Vec::new()));
        let _ = engine.run_microtasks();
        assert_eq!(engine.realm_index, 0);
        let ran = engine
            .in_realm(other, |engine| engine.eval("globalThis.ran === true"))
            .unwrap();
        assert_eq!(ran, crate::value::Value::TRUE);
    }
}

#[cfg(test)]
mod shared_table_tests {
    use crate::engine::Engine;
    use crate::heap::object::ObjectId;

    #[test]
    fn a_read_up_the_chain_and_the_addition_after_it_are_both_kept() {
        // `o.type = o.type || t` on a fresh object. The read finds `type` on the prototype and the
        // write adds it to the object, both for the same layout and name. Neither pushes the
        // other out of the table.
        let mut engine = Engine::new();
        let made = engine
            .eval("const proto = { type: 'p' }; globalThis.o = Object.create(proto); o")
            .expect("it runs");
        let key = engine.key("type");
        let before = engine
            .objects
            .get(ObjectId::from_raw(made.as_handle()))
            .shape;
        engine.remember_read(made, key);
        engine.eval("o.type = 'own'").expect("it runs");
        assert!(
            engine.remember_write(made, key, before).is_some(),
            "the addition is learnable"
        );
        assert!(
            engine
                .remembered(before, key)
                .is_some_and(|(holder, _)| holder.is_some()),
            "the read up the chain is still kept"
        );
        assert!(
            engine.remembered_addition(before, key).is_some(),
            "and the addition beside it"
        );
    }
}
