// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Reflect`, the internal methods, as functions.
//!
//! Each answers what the internal method answers, so `Reflect.defineProperty` returns whether it
//! worked where `Object.defineProperty` throws. A proxy trap that wants the ordinary behavior
//! calls the matching function here. It is a plain namespace, with no constructor.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::message::Message;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let reflect = engine.new_ordinary_object();
    engine.realm.reflect = reflect;

    engine.realm.reflect_get = engine.free_method(reflect, "get", 2, |engine, _, args| {
        let target = target_of(engine, args, "get")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        // The receiver defaults to the target, and is what a getter's `this` becomes.
        let receiver = args
            .get(2)
            .copied()
            .unwrap_or_else(|| Value::object(target.raw()));
        engine.get_property(target, key, receiver)
    });
    engine.method(reflect, "set", 3, |engine, _, args| {
        let target = target_of(engine, args, "set")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        let value = Engine::arg(args, 2);
        let receiver = args
            .get(3)
            .copied()
            .unwrap_or_else(|| Value::object(target.raw()));
        let done = engine.set_property(target, key, value, receiver)?;
        Ok(Value::bool(done))
    });
    let has = engine.free_method(reflect, "has", 2, |engine, _, args| {
        let target = target_of(engine, args, "has")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        let found = engine.has_property(target, key)?;
        Ok(Value::bool(found))
    });
    engine.method(reflect, "deleteProperty", 2, |engine, _, args| {
        let target = target_of(engine, args, "deleteProperty")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        let gone = engine.delete_property(target, key)?;
        Ok(Value::bool(gone))
    });
    engine.method(reflect, "defineProperty", 3, |engine, _, args| {
        let target = target_of(engine, args, "defineProperty")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        engine.root_key(key);
        let descriptor = engine.to_descriptor(Engine::arg(args, 2))?;
        let done = engine.define_property_from_descriptor(target, key, &descriptor)?;
        Ok(Value::bool(done))
    });
    engine.free_method(reflect, "getOwnPropertyDescriptor", 2, |engine, _, args| {
        let target = target_of(engine, args, "getOwnPropertyDescriptor")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        let Some(property) = engine.get_own_property(target, key)? else {
            return Ok(Value::UNDEFINED);
        };
        Ok(engine.descriptor_object(property))
    });
    // Answered by compiled code as `Object.getPrototypeOf` is (`Builder::prototype_of_known`).
    engine.realm.get_prototype_of[1] =
        engine.free_method(reflect, "getPrototypeOf", 1, |engine, _, args| {
            let target = target_of(engine, args, "getPrototypeOf")?;
            let proto = engine.get_prototype_of(target)?;
            Ok(if proto.is_some() {
                Value::object(proto.raw())
            } else {
                Value::NULL
            })
        });
    engine.method(reflect, "setPrototypeOf", 2, |engine, _, args| {
        let target = target_of(engine, args, "setPrototypeOf")?;
        let proto = Engine::arg(args, 1);
        let wanted = if proto.is_object() {
            ObjectId::from_raw(proto.as_handle())
        } else if proto.is_null() {
            ObjectId::NONE
        } else {
            let shown = engine.describe(proto);
            return engine.throw_type_error(Message::ProtoObjectOrNull, &[&shown]);
        };
        let done = engine.set_prototype_of(target, wanted)?;
        Ok(Value::bool(done))
    });
    engine.free_method(reflect, "isExtensible", 1, |engine, _, args| {
        let target = target_of(engine, args, "isExtensible")?;
        let answer = engine.is_extensible(target)?;
        Ok(Value::bool(answer))
    });
    engine.method(reflect, "preventExtensions", 1, |engine, _, args| {
        let target = target_of(engine, args, "preventExtensions")?;
        let done = engine.prevent_extensions(target)?;
        Ok(Value::bool(done))
    });
    engine.free_method(reflect, "ownKeys", 1, |engine, _, args| {
        let target = target_of(engine, args, "ownKeys")?;
        let keys = engine.listed_keys(target)?;
        engine.root_keys(&keys);
        let out: Vec<Value> = keys
            .into_iter()
            .map(|key| engine.key_to_string(key))
            .collect();
        let array = engine.new_array(out);
        Ok(Value::object(array.raw()))
    });
    let apply = engine.free_method(reflect, "apply", 3, |engine, _, args| {
        // `Reflect.apply` is `Function.prototype.apply`'s array-like call, and says so.
        super::function::reflect_apply(
            engine,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            Engine::arg(args, 2),
        )
    });
    engine.realm.reflect_apply = apply;
    engine.realm.reflect_has = has;
    engine.free_method(reflect, "construct", 2, |engine, _, args| {
        let callee = Engine::arg(args, 0);
        if !engine.is_constructor(callee) {
            let shown = engine.describe(callee);
            return engine.throw_type_error(Message::NotConstructor, &[&shown]);
        }
        // `new.target` defaults to the constructor itself, which is what `new f()` does.
        let new_target = args.get(2).copied().unwrap_or(callee);
        if !engine.is_constructor(new_target) {
            let shown = engine.describe(new_target);
            return engine.throw_type_error(Message::NotConstructor, &[&shown]);
        }
        let list = engine.create_argument_list(Engine::arg(args, 1))?;
        engine.construct(callee, &list, new_target)
    });

    engine.to_string_tag(reflect, "Reflect");
    engine.global_property("Reflect", Value::object(reflect.raw()));
}

/// The first argument, which each of these requires to be an object.
fn target_of(engine: &mut Engine, args: &[Value], what: &str) -> JsResult<ObjectId> {
    let value = Engine::arg(args, 0);
    if !value.is_object() {
        return engine.throw_type_error(Message::CalledOnNonObject, &[&format!("Reflect.{what}")]);
    }
    Ok(ObjectId::from_raw(value.as_handle()))
}
