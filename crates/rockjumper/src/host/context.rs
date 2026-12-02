// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Realms whose global is the host's to answer for, as `vm.createContext` asks.
//!
//! Code runs with a sandbox object's properties as its globals, live both ways. A `Proxy` cannot be
//! such a global, since a top-level `var` makes a property its invariants forbid, so the global is
//! an exotic object whose writes go to the sandbox. The ordinary case pays one `bool` per realm.

use crate::JsResult;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::table::Internal;
use crate::ops::property::Property;
use crate::value::Value;

/// Sandbox realms.
impl crate::Engine {
    /// A realm whose globals are the properties of `sandbox`.
    ///
    /// Answers the realm for [`Engine::in_realm`]. Writes on either side are seen on the
    /// other.
    ///
    /// [`Engine::in_realm`]: crate::Engine::in_realm
    pub fn create_sandbox_realm(&mut self, sandbox: ObjectId) -> usize {
        self.door_object(sandbox);
        let index = self.create_realm();
        self.contextify_realm(index, sandbox);
        index
    }

    /// [`Engine::create_sandbox_realm`], the realm dying once nothing reaches it, with the host's
    /// handle to it, which holds it while the host links it.
    ///
    /// It lives while a function, module or frame of it does, or its global, and is no root for
    /// having run code, so a program making contexts in a loop that never idles keeps none it
    /// lets go. node keeps a context as long as its sandbox lives, which a `WeakMap` from the
    /// sandbox to the global does, the global's own reference to the sandbox keeping neither
    /// alive.
    ///
    /// # Panics
    /// When the engine already holds four billion realms.
    ///
    /// [`Engine::create_sandbox_realm`]: crate::Engine::create_sandbox_realm
    pub fn create_dying_sandbox_realm(&mut self, sandbox: ObjectId) -> crate::host::RealmHandle {
        self.door_object(sandbox);
        let index = self.create_collectable_realm();
        let handle = self.hold_realm(index);
        self.realm_lives
            .hold_by_reach(u32::try_from(index).expect("a realm index"));
        self.contextify_realm(index, sandbox);
        handle
    }

    /// A realm of its own dying once nothing reaches it, with the host's handle to it, which
    /// holds it while the host links it.
    ///
    /// [`Engine::create_dying_sandbox_realm`] without a sandbox, the realm's own global holding
    /// its globals, as node's `vm.constants.DONT_CONTEXTIFY` asks. It lives while a function,
    /// module or frame of it does, or its global, and is no root for having run code.
    ///
    /// # Panics
    /// When the engine already holds four billion realms.
    ///
    /// [`Engine::create_dying_sandbox_realm`]: crate::Engine::create_dying_sandbox_realm
    pub fn create_dying_realm(&mut self) -> crate::host::RealmHandle {
        let index = self.create_collectable_realm();
        let handle = self.hold_realm(index);
        self.realm_lives
            .hold_by_reach(u32::try_from(index).expect("a realm index"));
        handle
    }

    /// Makes realm `index` answer its globals out of `sandbox`, held while it does.
    fn contextify_realm(&mut self, index: usize, sandbox: ObjectId) {
        let held = self.root_object(sandbox);
        self.in_realm(index, |engine| engine.contextify(sandbox));
        self.unroot(held);
    }

    /// Makes the running realm's global answer out of `sandbox`.
    fn contextify(&mut self, sandbox: ObjectId) {
        let global = self.realm.global;
        // The global keeps its slots and intrinsics and gains the one field changing how it is
        // looked at, its data and layout being separate.
        let index = self.alloc_internal(Internal::Sandbox(sandbox));
        self.attach_internal(global, index);
        self.realm.exotic_global = true;
        // `globalThis` is the global, which is now the exotic one, so `globalThis.x = 1` and
        // `x = 1` are the same write, as they are in any other realm.
        self.realm.global_this = Value::object(global.raw());
    }

    /// The sandbox an object answers out of, if it is a contextified global.
    ///
    /// The counterpart of [`Engine::proxy_of`], and used in the same places.
    ///
    /// [`Engine::proxy_of`]: crate::Engine::proxy_of
    #[must_use]
    pub(crate) fn sandbox_of(&self, object: ObjectId) -> Option<ObjectId> {
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(Internal::Sandbox(sandbox)) => Some(*sandbox),
            _ => None,
        }
    }

    /// `[[GetOwnProperty]]` for a contextified global, the sandbox's, then the intrinsic's.
    ///
    /// # Errors
    /// Whatever a proxy the host put in the sandbox's place throws.
    pub(crate) fn sandbox_own_property(
        &mut self,
        global: ObjectId,
        sandbox: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Property>> {
        if let Some(property) = self.get_own_property(sandbox, key)? {
            return Ok(Some(property));
        }
        Ok(self.ordinary_own_property(global, key))
    }

    /// A name read off the realm's global object, `None` where the global has no such property.
    ///
    /// A contextified global answers out of its sandbox's chain first, as V8 asks the
    /// interceptor's getter for a global name, though `in` asks only what the global holds.
    ///
    /// # Errors
    /// Whatever a getter, a proxy or the sandbox throws.
    pub(crate) fn global_name(&mut self, key: PropertyKey) -> JsResult<Option<Value>> {
        let global = self.realm.global;
        if self.realm.exotic_global
            && let Some(sandbox) = self.sandbox_of(global)
            && let Some(value) = self.sandbox_get(global, sandbox, key)?
        {
            return Ok(Some(value));
        }
        if !self.has_property(global, key)? {
            return Ok(None);
        }
        self.get(global, key).map(Some)
    }

    /// `[[Get]]` of a contextified global out of its sandbox, `None` where neither the sandbox
    /// nor its chain has the property.
    ///
    /// As node's interceptor reads it with `GetRealNamedProperty`, the sandbox's chain is walked,
    /// though it is no part of the global's, and a getter found there gets the sandbox as `this`.
    ///
    /// # Errors
    /// Whatever a getter or a proxy on the sandbox's chain throws.
    pub(crate) fn sandbox_get(
        &mut self,
        global: ObjectId,
        sandbox: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<Value>> {
        let mut holder = sandbox;
        loop {
            if let Some(property) = self.get_own_property(holder, key)? {
                let value = if !property.is_accessor() {
                    property.value
                } else if property.value.is_empty() || property.value.is_undefined() {
                    Value::UNDEFINED
                } else {
                    self.call_getter(property.value, Value::object(sandbox.raw()))?
                };
                return Ok(Some(in_place_of_sandbox(global, sandbox, value)));
            }
            holder = self.get_prototype_of(holder)?;
            if holder.is_none() {
                return Ok(None);
            }
        }
    }

    /// `[[OwnPropertyKeys]]`, the intrinsics first, then whatever the sandbox adds.
    ///
    /// The intrinsics first, as a real global has them.
    ///
    /// # Errors
    /// Whatever asking the sandbox throws.
    pub(crate) fn sandbox_keys(
        &mut self,
        global: ObjectId,
        sandbox: ObjectId,
    ) -> JsResult<Vec<PropertyKey>> {
        let mut out = self.ordinary_own_keys(global);
        self.root_keys(&out);
        for key in self.own_keys(sandbox)? {
            if !out.contains(&key) {
                out.push(key);
            }
        }
        self.root_keys(&out);
        Ok(out)
    }

    /// `[[DefineOwnProperty]]`, always on the sandbox.
    ///
    /// So a context is live, `var x = 1` inside defining `sandbox.x` with a real global's
    /// attributes.
    ///
    /// # Errors
    /// Whatever defining on the sandbox throws.
    pub(crate) fn sandbox_define(
        &mut self,
        sandbox: ObjectId,
        key: PropertyKey,
        property: Property,
    ) -> JsResult<bool> {
        self.define_own_property(sandbox, key, property)
    }

    /// `[[Delete]]`, from the sandbox if it is there, and otherwise from the intrinsics.
    ///
    /// # Errors
    /// Whatever deleting from the sandbox throws.
    pub(crate) fn sandbox_delete(
        &mut self,
        global: ObjectId,
        sandbox: ObjectId,
        key: PropertyKey,
    ) -> JsResult<bool> {
        if self.get_own_property(sandbox, key)?.is_some() {
            return self.delete_property(sandbox, key);
        }
        Ok(self.ordinary_delete_property(global, key))
    }
}

/// The global where a read found the sandbox itself, so the context's code sees one object for
/// both, as node's interceptor answers its global proxy for the sandbox.
pub(crate) fn in_place_of_sandbox(global: ObjectId, sandbox: ObjectId, value: Value) -> Value {
    if value.is_object() && ObjectId::from_raw(value.as_handle()) == sandbox {
        return Value::object(global.raw());
    }
    value
}
