// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `Proxy` constructor and `Proxy.revocable`.
//!
//! `Proxy` has no `prototype` property, as a proxy's prototype is whatever its target's is.

use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::shape::Attributes;
use crate::ops::property::Property;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let constructor =
        engine.make_free_native("Proxy", 2, |engine, _, _| engine.throw_requires_new());
    if let ObjectData::Function { state, .. } = *engine.objects.get(constructor).data() {
        let function = engine.functions.get_mut(state);
        // `ProxyCreate` makes its object without `new.target`'s `prototype`, no `this` is made for
        // it, and the read of a `prototype` it has not got was most of a `new Proxy`.
        function.constructor = crate::function::ConstructorKind::SelfBuilding;
        if let crate::function::FunctionKind::Native { construct, .. } = &mut function.kind {
            *construct = Some(|engine, _, args| {
                let proxy = engine.new_proxy(Engine::arg(args, 0), Engine::arg(args, 1))?;
                Ok(Value::object(proxy.raw()))
            });
        }
    }

    engine.free_method(constructor, "revocable", 2, |engine, _, args| {
        let proxy = engine.new_proxy(Engine::arg(args, 0), Engine::arg(args, 1))?;
        // Held, making the revoker allocates, and until the slot below is written the proxy is in a
        // Rust local and nowhere else.
        engine.root_object(proxy);
        // The revoker holds the proxy in an internal slot, a native function is a bare pointer and
        // closes over nothing, so what it needs to remember has to live on the object.
        let revoke = engine.make_native("", 0, |engine, _, _| {
            let held = engine.slot_of_running("proxy")?;
            if held.is_object() {
                engine.revoke_proxy(ObjectId::from_raw(held.as_handle()));
            }
            Ok(Value::UNDEFINED)
        });
        engine.set_internal_slot(revoke, "proxy", Value::object(proxy.raw()));
        engine.root_object(revoke);
        let bound = Value::object(revoke.raw());

        let result = engine.new_ordinary_object();
        let proxy_key = engine.key("proxy");
        let revoke_key = engine.key("revoke");
        engine.define_known(
            result,
            proxy_key,
            Property::data(Value::object(proxy.raw()), Attributes::DEFAULT),
        );
        engine.define_known(
            result,
            revoke_key,
            Property::data(bound, Attributes::DEFAULT),
        );
        Ok(Value::object(result.raw()))
    });

    engine.realm.proxy_constructor = constructor;
    engine.global_property("Proxy", Value::object(constructor.raw()));
}
