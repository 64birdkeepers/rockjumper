// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Proxy`, an object whose every internal method may be a function call.
//!
//! Each internal method calls the handler's trap if there is one, so infallible operations can
//! throw. Every result is checked against the target's non-configurable properties and
//! extensibility, a lie being a `TypeError`. A revoked proxy throws everywhere but keeps whether it
//! is callable, so `typeof` does not throw.

use crate::engine::{Engine, JsResult};
use crate::heap::object::{ObjectData, ObjectId, PropertyKey, SymbolId};
use crate::heap::string::StringId;
use crate::heap::table::Proxy;
use crate::message::Message;
use crate::ops::property::{Descriptor, Property};
use crate::value::Value;

/// The name of each trap, as it is looked up on the handler.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Trap {
    GetPrototypeOf,
    SetPrototypeOf,
    IsExtensible,
    PreventExtensions,
    GetOwnPropertyDescriptor,
    DefineProperty,
    Has,
    Get,
    Set,
    DeleteProperty,
    OwnKeys,
    Apply,
    Construct,
}

impl Trap {
    /// How many there are.
    pub(crate) const COUNT: usize = 13;
    /// Every one, in the order of their numbers.
    const ALL: [Self; Self::COUNT] = [
        Self::GetPrototypeOf,
        Self::SetPrototypeOf,
        Self::IsExtensible,
        Self::PreventExtensions,
        Self::GetOwnPropertyDescriptor,
        Self::DefineProperty,
        Self::Has,
        Self::Get,
        Self::Set,
        Self::DeleteProperty,
        Self::OwnKeys,
        Self::Apply,
        Self::Construct,
    ];

    /// The property name it is looked up under.
    const fn name(self) -> &'static str {
        match self {
            Self::GetPrototypeOf => "getPrototypeOf",
            Self::SetPrototypeOf => "setPrototypeOf",
            Self::IsExtensible => "isExtensible",
            Self::PreventExtensions => "preventExtensions",
            Self::GetOwnPropertyDescriptor => "getOwnPropertyDescriptor",
            Self::DefineProperty => "defineProperty",
            Self::Has => "has",
            Self::Get => "get",
            Self::Set => "set",
            Self::DeleteProperty => "deleteProperty",
            Self::OwnKeys => "ownKeys",
            Self::Apply => "apply",
            Self::Construct => "construct",
        }
    }
}

impl Engine {
    /// The unchecked half of [`Api::new_proxy`](crate::Api::new_proxy).
    ///
    /// For the engine's own callers.
    pub(crate) fn new_proxy(&mut self, target: Value, handler: Value) -> JsResult<ObjectId> {
        if !target.is_object() || !handler.is_object() {
            return self.throw_type_error(Message::ProxyNonObject, &[]);
        }
        let target_id = ObjectId::from_raw(target.as_handle());
        let handler_id = ObjectId::from_raw(handler.as_handle());
        let proxy = Proxy {
            target: target_id,
            handler: handler_id,
            callable: self.is_callable(target),
            constructor: self.is_constructor(target),
        };
        // A proxy's `[[GetPrototypeOf]]` goes to the target or trap, so its shape must not inherit
        // `Object.prototype`, see [`crate::realm::Realm::proxy_shape`].
        if self.realm.proxy_shape.is_none() {
            self.realm.proxy_shape = self
                .shapes
                .fresh_root(ObjectId::NONE, crate::heap::object::capacity::exactly(0));
        }
        let flags = (u32::from(proxy.callable) * ObjectData::PROXY_CALLABLE)
            | (u32::from(proxy.constructor) * ObjectData::PROXY_CONSTRUCTOR);
        let object = self.alloc_object(
            self.realm.proxy_shape,
            ObjectData::Proxy {
                target: proxy.target,
                handler: proxy.handler,
                flags,
            },
        );
        if proxy.callable {
            self.objects.get_mut(object).set_callable_exotic();
        }
        Ok(object)
    }

    /// The proxy behind an object, if it is one.
    #[inline]
    #[must_use]
    pub(crate) fn proxy_of(&self, object: ObjectId) -> Option<Proxy> {
        let ObjectData::Proxy {
            target,
            handler,
            flags,
        } = *self.objects.get(object).data()
        else {
            return None;
        };
        Some(Proxy {
            target,
            handler,
            callable: flags & ObjectData::PROXY_CALLABLE != 0,
            constructor: flags & ObjectData::PROXY_CONSTRUCTOR != 0,
        })
    }

    /// Drops both halves, which is what the second half of `Proxy.revocable` does.
    pub(crate) fn revoke_proxy(&mut self, object: ObjectId) {
        let ObjectData::Proxy { flags, .. } = *self.objects.get(object).data() else {
            return;
        };
        self.objects.get_mut(object).set_data(ObjectData::Proxy {
            target: ObjectId::NONE,
            handler: ObjectId::NONE,
            flags,
        });
    }

    /// The trap function, or `None` to fall through to the target.
    ///
    /// Reading the trap may run a program, a getter or a handler that is a proxy itself, so each
    /// caller holds the key and the values it was handed from before it asks.
    ///
    /// # Errors
    /// A `TypeError` if the proxy has been revoked or the trap is not callable.
    pub(crate) fn trap(&mut self, proxy: Proxy, which: Trap) -> JsResult<Option<Value>> {
        // Every internal method of a proxy comes through here, so a trapless cycle such as
        // `p.__proto__ = p` is stopped here.
        if !self.stack_left() {
            let error = self.stack_overflow();
            return Err(error);
        }
        if proxy.revoked() {
            return self.throw_type_error(Message::ProxyRevoked, &[which.name()]);
        }
        let key = self.trap_key(which);
        // A handler's own data property is read off its layout, since frameworks' handlers are
        // ordinary objects with traps on them.
        let own = match *self.objects.get(proxy.handler).data() {
            ObjectData::Ordinary { .. } => {
                let held = self.objects.get(proxy.handler);
                self.shapes
                    .lookup(held.shape, key)
                    .filter(|location| location.attributes.is_direct_data())
                    .map(|location| self.objects.get(proxy.handler).slot(location.slot))
            }
            _ => None,
        };
        let found = if let Some(found) = own {
            // A trap that revokes the proxy leaves the target to nothing but the checks after it.
            if found.is_object() {
                self.root_object(proxy.target);
            }
            found
        } else {
            // The program the read runs sees the handler, and the target may be held by nothing
            // but the proxy, which may be held by nothing but its caller's operands.
            self.root_object(proxy.target);
            self.root_object(proxy.handler);
            self.get(proxy.handler, key)?
        };
        if found.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable(found) {
            // The `apply` and `construct` traps are called without asking, and the refusal is the
            // call's, of the expression the program wrote, `p is not a function`.
            if matches!(which, Trap::Apply | Trap::Construct) {
                return Err(self.called_non_callable(found));
            }
            // `GetMethod`'s refusal, which names what was found and where.
            let (shown, handler) = (
                self.describe(found),
                self.describe(Value::object(proxy.handler.raw())),
            );
            return self.throw_type_error(
                Message::PropertyNotFunction,
                &[&shown, which.name(), &handler],
            );
        }
        // Read off the handler, which is free to drop it before it is called, and every caller
        // spells the key out or checks an invariant in between.
        self.root(found);
        Ok(Some(found))
    }

    /// The name a trap is looked up under, interned at the first ask and kept.
    ///
    /// See [`Engine::trap_names`].
    fn trap_key(&mut self, which: Trap) -> PropertyKey {
        if let Some(names) = &self.trap_names {
            return PropertyKey::Name(names[which as usize]);
        }
        let mut names = Box::new([StringId::NONE; Trap::COUNT]);
        for (at, trap) in Trap::ALL.into_iter().enumerate() {
            names[at] = self.name(trap.name());
        }
        let name = names[which as usize];
        self.trap_names = Some(names);
        PropertyKey::Name(name)
    }

    /// Calls a trap with the target in front, which every one of them takes first.
    fn call_trap(&mut self, proxy: Proxy, trap: Value, rest: &[Value]) -> JsResult {
        let handler = Value::object(proxy.handler.raw());
        // On the machine stack, a trap call allocated its arguments on every proxy read.
        let mut args: smallvec::SmallVec<[Value; 4]> =
            smallvec::SmallVec::with_capacity(rest.len() + 1);
        args.push(Value::object(proxy.target.raw()));
        args.extend_from_slice(rest);
        self.call(trap, handler, &args)
    }

    /// `[[GetPrototypeOf]]`.
    pub(crate) fn proxy_get_prototype_of(&mut self, proxy: Proxy) -> JsResult<ObjectId> {
        let Some(trap) = self.trap(proxy, Trap::GetPrototypeOf)? else {
            return self.get_prototype_of(proxy.target);
        };
        let result = self.call_trap(proxy, trap, &[])?;
        if !result.is_object() && !result.is_null() {
            return self.throw_type_error(Message::ProxyGetPrototypeOfInvalid, &[]);
        }
        // Asking the target below may be a trap of its own, and the answer is held by nothing else.
        self.root(result);
        let reported = if result.is_null() {
            ObjectId::NONE
        } else {
            ObjectId::from_raw(result.as_handle())
        };
        // A target that can no longer gain properties can no longer change its prototype either,
        // so the answer has to be the true one.
        if self.is_extensible(proxy.target)? {
            return Ok(reported);
        }
        let actual = self.get_prototype_of(proxy.target)?;
        if reported != actual {
            return self.throw_type_error(Message::ProxyGetPrototypeOfNonExtensible, &[]);
        }
        Ok(reported)
    }

    /// `[[SetPrototypeOf]]`.
    pub(crate) fn proxy_set_prototype_of(
        &mut self,
        proxy: Proxy,
        proto: ObjectId,
    ) -> JsResult<bool> {
        let Some(trap) = self.trap(proxy, Trap::SetPrototypeOf)? else {
            return self.set_prototype_of(proxy.target, proto);
        };
        let argument = if proto.is_none() {
            Value::NULL
        } else {
            Value::object(proto.raw())
        };
        let result = self.call_trap(proxy, trap, &[argument])?;
        if !self.to_boolean(result) {
            return Ok(false);
        }
        if self.is_extensible(proxy.target)? {
            return Ok(true);
        }
        let actual = self.get_prototype_of(proxy.target)?;
        if proto != actual {
            return self.throw_type_error(Message::ProxySetPrototypeOfNonExtensible, &[]);
        }
        Ok(true)
    }

    /// `[[IsExtensible]]`.
    pub(crate) fn proxy_is_extensible(&mut self, proxy: Proxy) -> JsResult<bool> {
        let Some(trap) = self.trap(proxy, Trap::IsExtensible)? else {
            return self.is_extensible(proxy.target);
        };
        let result = self.call_trap(proxy, trap, &[])?;
        let reported = self.to_boolean(result);
        // Extensibility is not something a proxy may disagree about at all, unlike a property, it
        // is what the other invariants are checked *against*.
        let actual = self.is_extensible(proxy.target)?;
        if reported != actual {
            return self.throw_type_error(
                Message::ProxyIsExtensibleInconsistent,
                &[if actual { "true" } else { "false" }],
            );
        }
        Ok(reported)
    }

    /// `[[PreventExtensions]]`.
    pub(crate) fn proxy_prevent_extensions(&mut self, proxy: Proxy) -> JsResult<bool> {
        let Some(trap) = self.trap(proxy, Trap::PreventExtensions)? else {
            return self.prevent_extensions(proxy.target);
        };
        let result = self.call_trap(proxy, trap, &[])?;
        if !self.to_boolean(result) {
            return Ok(false);
        }
        if self.is_extensible(proxy.target)? {
            return self.throw_type_error(Message::ProxyPreventExtensionsExtensible, &[]);
        }
        Ok(true)
    }

    /// `[[GetOwnProperty]]`.
    pub(crate) fn proxy_get_own_property(
        &mut self,
        proxy: Proxy,
        key: PropertyKey,
    ) -> JsResult<Option<Property>> {
        // No trap is asked of a private symbol, which a proxy never holds (`hidden_symbol`).
        if self.hidden_symbol(key) {
            return Ok(None);
        }
        self.root_key(key);
        let Some(trap) = self.trap(proxy, Trap::GetOwnPropertyDescriptor)? else {
            return self.get_own_property(proxy.target, key);
        };
        let name = self.key_to_string(key);
        let result = self.call_trap(proxy, trap, &[name])?;
        if !result.is_object() && !result.is_undefined() {
            let shown = self.describe_key(key);
            return self.throw_type_error(Message::ProxyGetOwnPropertyDescriptorInvalid, &[&shown]);
        }
        // The descriptor the trap answered with is read *after* the target is asked the same
        // question, which is another trap and another program.
        self.root(result);
        let target_property = self.get_own_property(proxy.target, key)?;

        if result.is_undefined() {
            // Reporting a property as absent is a promise the target has to be able to keep.
            match target_property {
                None => return Ok(None),
                Some(existing) => {
                    if !existing.attributes.is_configurable() {
                        let shown = self.describe_key(key);
                        return self.throw_type_error(
                            Message::ProxyGetOwnPropertyDescriptorUndefined,
                            &[&shown],
                        );
                    }
                    if !self.is_extensible(proxy.target)? {
                        let shown = self.describe_key(key);
                        return self.throw_type_error(
                            Message::ProxyGetOwnPropertyDescriptorNonExtensible,
                            &[&shown],
                        );
                    }
                    return Ok(None);
                }
            }
        }

        let extensible = self.is_extensible(proxy.target)?;
        let descriptor = self.to_descriptor(result)?;
        // `CompletePropertyDescriptor`, what the trap left unsaid takes the absent defaults, which
        // for a descriptor a program has just built means `false` everywhere it did not say.
        let property = descriptor.to_property();
        // A property the target does not have, reported of a target that cannot gain one, is as
        // incompatible as any (`IsCompatiblePropertyDescriptor`). Of the completed descriptor, an
        // `enumerable` the trap left out is `false`, which a non-configurable enumerable property
        // of the target refuses.
        let completed = Descriptor::from_property(&property);
        if (target_property.is_none() && !extensible)
            || !self.descriptor_compatible(&completed, target_property, extensible)
        {
            let shown = self.describe_key(key);
            return self.throw_type_error(
                Message::ProxyGetOwnPropertyDescriptorIncompatible,
                &[&shown],
            );
        }
        if !property.attributes.is_configurable() {
            match target_property {
                Some(existing) if !existing.attributes.is_configurable() => {
                    // A frozen data property is the strongest promise there is, and the trap may
                    // not weaken it into a writable one.
                    if !property.is_accessor()
                        && !property.attributes.is_writable()
                        && existing.attributes.is_writable()
                    {
                        let shown = self.describe_key(key);
                        return self.throw_type_error(
                            Message::ProxyGetOwnPropertyDescriptorNonConfigurableWritable,
                            &[&shown],
                        );
                    }
                }
                _ => {
                    let shown = self.describe_key(key);
                    return self.throw_type_error(
                        Message::ProxyGetOwnPropertyDescriptorNonConfigurable,
                        &[&shown],
                    );
                }
            }
        }
        Ok(Some(property))
    }

    /// `[[DefineOwnProperty]]`.
    pub(crate) fn proxy_define_own_property(
        &mut self,
        proxy: Proxy,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<bool> {
        if self.hidden_symbol(key) {
            return Ok(false);
        }
        self.root_key(key);
        for value in [descriptor.value, descriptor.get, descriptor.set]
            .into_iter()
            .flatten()
        {
            self.root(value);
        }
        let Some(trap) = self.trap(proxy, Trap::DefineProperty)? else {
            return self.define_property_from_descriptor(proxy.target, key, descriptor);
        };
        let name = self.key_to_string(key);
        let stated = self.partial_descriptor_object(descriptor);
        let result = self.call_trap(proxy, trap, &[name, stated])?;
        if !self.to_boolean(result) {
            return Ok(false);
        }
        let target_property = self.get_own_property(proxy.target, key)?;
        let extensible = self.is_extensible(proxy.target)?;
        let settled = descriptor.configurable == Some(false);
        let refusal = match target_property {
            None if !extensible => Some(Message::ProxyDefinePropertyNonExtensible),
            None if settled => Some(Message::ProxyDefinePropertyNonConfigurable),
            None => None,
            Some(existing)
                if !self.descriptor_compatible(descriptor, Some(existing), extensible) =>
            {
                Some(Message::ProxyDefinePropertyIncompatible)
            }
            Some(existing) if settled && existing.attributes.is_configurable() => {
                Some(Message::ProxyDefinePropertyNonConfigurable)
            }
            Some(existing)
                if !existing.is_accessor()
                    && !existing.attributes.is_configurable()
                    && existing.attributes.is_writable()
                    && descriptor.writable == Some(false) =>
            {
                Some(Message::ProxyDefinePropertyNonConfigurableWritable)
            }
            Some(_) => None,
        };
        if let Some(message) = refusal {
            let shown = self.describe_key(key);
            return self.throw_type_error(message, &[&shown]);
        }
        Ok(true)
    }

    /// `[[HasProperty]]`.
    pub(crate) fn proxy_has(&mut self, proxy: Proxy, key: PropertyKey) -> JsResult<bool> {
        if self.hidden_symbol(key) {
            return Ok(false);
        }
        self.root_key(key);
        let Some(trap) = self.trap(proxy, Trap::Has)? else {
            // Not a tail call, so a `p.__proto__ = p` cycle grows the stack the barrier counts and
            // ends in a `RangeError`.
            let found = self.has_property(proxy.target, key);
            return std::hint::black_box(found);
        };
        let name = self.key_to_string(key);
        let result = self.call_trap(proxy, trap, &[name])?;
        if self.to_boolean(result) {
            return Ok(true);
        }
        // Saying "no" is the direction that can lie about something the target cannot take back.
        if let Some(existing) = self.get_own_property(proxy.target, key)? {
            if !existing.attributes.is_configurable() {
                let shown = self.describe_key(key);
                return self.throw_type_error(Message::ProxyHasNonConfigurable, &[&shown]);
            }
            if !self.is_extensible(proxy.target)? {
                let shown = self.describe_key(key);
                return self.throw_type_error(Message::ProxyHasNonExtensible, &[&shown]);
            }
        }
        Ok(false)
    }

    /// `[[Get]]`.
    pub(crate) fn proxy_get(
        &mut self,
        proxy: Proxy,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult {
        if self.hidden_symbol(key) {
            return Ok(Value::UNDEFINED);
        }
        self.root_key(key);
        let Some(trap) = self.trap(proxy, Trap::Get)? else {
            return self.get_property(proxy.target, key, receiver);
        };
        let name = self.key_to_string(key);
        let result = self.call_trap(proxy, trap, &[name, receiver])?;
        // Checking what the target says about the same key is a further trap.
        self.root(result);
        self.check_invariant_read(proxy.target, key, result)?;
        Ok(result)
    }

    /// What a dispatch-chain `get` trap answered, vouched for by its target.
    ///
    /// The last steps of [`Engine::proxy_get`], left where the read's answer goes. Below lie the
    /// values [`Engine::call_get_trap`] laid, the target and the key ([`Engine::word_of_key`]).
    ///
    /// # Errors
    /// The `TypeError` of an answer the target's own property contradicts, and whatever asking a
    /// proxy target throws.
    pub(crate) fn trap_vouched(&mut self, value: Value) -> JsResult<()> {
        let landing = self.stack_top - 3;
        let (target, key, then) = (
            self.stack[landing],
            self.stack[landing + 1],
            self.stack[landing + 2],
        );
        // On the stack while the target is asked, which may be a trap of its own.
        self.push(value);
        self.check_invariant_read(
            ObjectId::from_raw(target.as_handle()),
            Self::key_of_word(key),
            value,
        )?;
        self.stack[landing] = value;
        self.stack_top = landing + 1;
        if !then.is_empty() {
            self.push(then);
        }
        Ok(())
    }

    /// A property key as one stack value, a name, a symbol or an index number.
    pub(crate) fn word_of_key(key: PropertyKey) -> Value {
        match key {
            PropertyKey::Index(index) => Value::number(f64::from(index)),
            PropertyKey::Name(id) => Value::string(id.raw()),
            PropertyKey::Symbol(id) | PropertyKey::Private(id) => Value::symbol(id.raw()),
        }
    }

    /// The key [`Engine::word_of_key`] made the value of.
    pub(crate) fn key_of_word(word: Value) -> PropertyKey {
        if word.is_string() {
            PropertyKey::Name(StringId::from_raw(word.as_handle()))
        } else if word.is_symbol() {
            PropertyKey::Symbol(SymbolId::from_raw(word.as_handle()))
        } else {
            PropertyKey::Index(word.as_number() as u32)
        }
    }

    /// `[[Set]]`.
    pub(crate) fn proxy_set(
        &mut self,
        proxy: Proxy,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<bool> {
        if self.hidden_symbol(key) {
            return Ok(false);
        }
        self.root_key(key);
        self.root(value);
        self.root(receiver);
        let Some(trap) = self.trap(proxy, Trap::Set)? else {
            return self.set_property(proxy.target, key, value, receiver);
        };
        let name = self.key_to_string(key);
        let result = self.call_trap(proxy, trap, &[name, value, receiver])?;
        if !self.to_boolean(result) {
            return Ok(false);
        }
        // Claiming a write succeeded is claiming a later read will see it, which a frozen property
        // makes impossible.
        let Some(existing) = self.get_own_property(proxy.target, key)? else {
            return Ok(true);
        };
        if existing.attributes.is_configurable() {
            return Ok(true);
        }
        if existing.is_accessor() {
            if existing.setter.is_empty() || existing.setter.is_undefined() {
                let shown = self.describe_key(key);
                return self.throw_type_error(Message::ProxySetFrozenAccessor, &[&shown]);
            }
        } else if !existing.attributes.is_writable() && !self.same_value(value, existing.value) {
            let shown = self.describe_key(key);
            return self.throw_type_error(Message::ProxySetFrozenData, &[&shown]);
        }
        Ok(true)
    }

    /// `[[Delete]]`.
    pub(crate) fn proxy_delete(&mut self, proxy: Proxy, key: PropertyKey) -> JsResult<bool> {
        // Nothing of a private symbol is on a proxy, so deleting it succeeds, as in V8.
        if self.hidden_symbol(key) {
            return Ok(true);
        }
        self.root_key(key);
        let Some(trap) = self.trap(proxy, Trap::DeleteProperty)? else {
            return self.delete_property(proxy.target, key);
        };
        let name = self.key_to_string(key);
        let result = self.call_trap(proxy, trap, &[name])?;
        if !self.to_boolean(result) {
            return Ok(false);
        }
        let Some(existing) = self.get_own_property(proxy.target, key)? else {
            return Ok(true);
        };
        if !existing.attributes.is_configurable() {
            let shown = self.describe_key(key);
            return self.throw_type_error(Message::ProxyDeletePropertyNonConfigurable, &[&shown]);
        }
        if !self.is_extensible(proxy.target)? {
            let shown = self.describe_key(key);
            return self.throw_type_error(Message::ProxyDeletePropertyNonExtensible, &[&shown]);
        }
        Ok(true)
    }

    /// `[[OwnPropertyKeys]]`.
    pub(crate) fn proxy_own_keys(&mut self, proxy: Proxy) -> JsResult<Vec<PropertyKey>> {
        let Some(trap) = self.trap(proxy, Trap::OwnKeys)? else {
            return self.own_keys(proxy.target);
        };
        let result = self.call_trap(proxy, trap, &[])?;
        let values = self.create_key_list_from_array_like(result)?;
        let mut keys = Vec::with_capacity(values.len());
        for value in values {
            let key = self.to_property_key(value)?;
            // Held, every check below this line is a program, `getOwnPropertyDescriptor` on the
            // target, `isExtensible`, and the list is the answer they are checking.
            self.root_key(key);
            keys.push(key);
        }
        // Duplicates would let a trap satisfy the checks below twice over with one key.
        let mut seen = std::collections::HashSet::with_capacity(keys.len());
        for &key in &keys {
            if !seen.insert(key) {
                return self.throw_type_error(Message::ProxyOwnKeysDuplicateEntries, &[]);
            }
        }

        let extensible = self.is_extensible(proxy.target)?;
        let target_keys = self.own_keys(proxy.target)?;
        self.root_keys(&target_keys);
        let mut required = Vec::new();
        let mut configurable = Vec::new();
        for key in target_keys {
            match self.get_own_property(proxy.target, key)? {
                Some(property) if !property.attributes.is_configurable() => required.push(key),
                _ => configurable.push(key),
            }
        }
        // Every key the target cannot lose has to be listed, whatever else the trap says.
        for key in required {
            if !seen.contains(&key) {
                let shown = self.describe_key(key);
                return self.throw_type_error(Message::ProxyOwnKeysMissing, &[&shown]);
            }
            seen.remove(&key);
        }
        if extensible {
            return Ok(keys);
        }
        // A target that cannot gain properties has exactly the keys it has, no more, no fewer.
        for key in configurable {
            if !seen.contains(&key) {
                let shown = self.describe_key(key);
                return self.throw_type_error(Message::ProxyOwnKeysMissing, &[&shown]);
            }
            seen.remove(&key);
        }
        if !seen.is_empty() {
            return self.throw_type_error(Message::ProxyOwnKeysNonExtensible, &[]);
        }
        Ok(keys)
    }

    /// `[[Call]]`.
    ///
    /// # Errors
    /// Whatever the trap or the target throws.
    pub(crate) fn proxy_call(&mut self, proxy: Proxy, this: Value, args: &[Value]) -> JsResult {
        let Some(trap) = self.trap(proxy, Trap::Apply)? else {
            return self.call(Value::object(proxy.target.raw()), this, args);
        };
        let list = self.new_array(args.to_vec());
        self.call_trap(proxy, trap, &[this, Value::object(list.raw())])
    }

    /// `[[Construct]]`.
    ///
    /// # Errors
    /// Whatever the trap or the target throws, and a `TypeError` if the trap returns a primitive.
    pub(crate) fn proxy_construct(
        &mut self,
        proxy: Proxy,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        let Some(trap) = self.trap(proxy, Trap::Construct)? else {
            return self.construct(Value::object(proxy.target.raw()), args, new_target);
        };
        let list = self.new_array(args.to_vec());
        let result = self.call_trap(proxy, trap, &[Value::object(list.raw()), new_target])?;
        if !result.is_object() {
            let shown = self.describe(result);
            return self.throw_type_error(Message::ProxyConstructNonObject, &[&shown]);
        }
        Ok(result)
    }

    /// The `[[Get]]` invariant, which `Reflect.get` through a proxy needs as well.
    pub(crate) fn check_invariant_read(
        &mut self,
        target: ObjectId,
        key: PropertyKey,
        result: Value,
    ) -> JsResult<()> {
        if self.no_invariant_on(target, key) {
            return Ok(());
        }
        let Some(existing) = self.get_own_property(target, key)? else {
            return Ok(());
        };
        if existing.attributes.is_configurable() {
            return Ok(());
        }
        if existing.is_accessor() {
            // A getter-less frozen accessor reads as `undefined` and cannot read as anything else.
            let absent = existing.value.is_empty() || existing.value.is_undefined();
            if absent && !result.is_undefined() {
                let (shown, got) = (self.describe_key(key), self.describe(result));
                return self
                    .throw_type_error(Message::ProxyGetNonConfigurableAccessor, &[&shown, &got]);
            }
            return Ok(());
        }
        if !existing.attributes.is_writable() && !self.same_value(result, existing.value) {
            let (shown, expected, got) = (
                self.describe_key(key),
                self.describe(existing.value),
                self.describe(result),
            );
            return self.throw_type_error(
                Message::ProxyGetNonConfigurableData,
                &[&shown, &expected, &got],
            );
        }
        Ok(())
    }

    /// Whether the target's own property `key` constrains no trap answer, read off its layout.
    ///
    /// For an ordinary object or an array without waiting names, lacking the property or holding a
    /// configurable one or a writable data one, as `[[GetOwnProperty]]` checks. An element of a run
    /// is a writable, configurable data property, one that is not is kept sparse. An array's
    /// `length`, writable unless it was frozen, is asked the long way.
    pub(crate) fn no_invariant_on(&self, target: ObjectId, key: PropertyKey) -> bool {
        let held = self.objects.get(target);
        let array = matches!(*held.data(), ObjectData::Array { .. });
        if !(array || matches!(*held.data(), ObjectData::Ordinary { .. })) || held.lazy() {
            return false;
        }
        if let PropertyKey::Index(_) = key {
            return !held.elements.is_sparse();
        }
        // An array's `length` binds an answer only once something made it not writable.
        if array && key == self.realm.keys.length {
            return self.array_length_attributes(target).is_writable();
        }
        self.shapes.lookup(held.shape, key).is_none_or(|location| {
            location.attributes.is_configurable()
                || location.attributes.is_writable() && location.attributes.is_direct_data()
        })
    }

    /// `IsCompatiblePropertyDescriptor`, whether a redefinition would have been allowed.
    fn descriptor_compatible(
        &mut self,
        descriptor: &Descriptor,
        current: Option<Property>,
        extensible: bool,
    ) -> bool {
        let Some(current) = current else {
            return extensible;
        };
        if descriptor.is_generic()
            && descriptor.enumerable.is_none()
            && descriptor.configurable.is_none()
        {
            return true;
        }
        if current.attributes.is_configurable() {
            return true;
        }
        if descriptor.configurable == Some(true) {
            return false;
        }
        if let Some(enumerable) = descriptor.enumerable
            && enumerable != current.attributes.is_enumerable()
        {
            return false;
        }
        if !descriptor.is_generic() && descriptor.is_accessor() != current.is_accessor() {
            return false;
        }
        if current.is_accessor() {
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
                        return false;
                    }
                }
            }
            return true;
        }
        if current.attributes.is_writable() {
            return true;
        }
        if descriptor.writable == Some(true) {
            return false;
        }
        match descriptor.value {
            Some(value) => self.same_value(value, current.value),
            None => true,
        }
    }
}
