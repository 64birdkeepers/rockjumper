// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Object` and `Object.prototype`.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ElementsRef, ObjectData, ObjectId, PropertyKey, kind};
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::property::{Descriptor, Property};
use crate::realm::WellKnown;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.realm.object_prototype;

    let has_own = engine.free_method(prototype, "hasOwnProperty", 1, |engine, this, args| {
        let key = engine.to_property_key(Engine::arg(args, 0))?;
        let object = engine.to_object(this)?;
        Ok(Value::bool(engine.get_own_property(object, key)?.is_some()))
    });
    engine.realm.object_has_own_property = has_own;
    engine.free_method(prototype, "isPrototypeOf", 1, |engine, this, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(Value::FALSE);
        }
        // A wrapper made here is compared with what the traps below answer, and held for it.
        let target = engine.to_object_rooted(this)?;
        let mut hops = 0;
        let mut at = engine.prototype_step(ObjectId::from_raw(value.as_handle()), &mut hops)?;
        while at.is_some() {
            if at == target {
                return Ok(Value::TRUE);
            }
            at = engine.prototype_step(at, &mut hops)?;
        }
        Ok(Value::FALSE)
    });
    engine.free_method(
        prototype,
        "propertyIsEnumerable",
        1,
        |engine, this, args| {
            let key = engine.to_property_key(Engine::arg(args, 0))?;
            let object = engine.to_object(this)?;
            // A name waiting to be made says so itself, unmade.
            let enumerable = match engine.waiting_enumerable(object, key) {
                Some(enumerable) => enumerable,
                None => engine
                    .get_own_property(object, key)?
                    .is_some_and(|p| p.attributes.is_enumerable()),
            };
            Ok(Value::bool(enumerable))
        },
    );
    engine.realm.object_to_string = engine.free_method(prototype, "toString", 0, object_to_string);
    engine.free_method(prototype, "toLocaleString", 0, |engine, this, _| {
        if this.is_nullish() {
            return engine.throw_type_error(
                Message::CalledOnNullOrUndefined,
                &["Object.prototype.toLocaleString"],
            );
        }
        // `Invoke(O, "toString")` on the value itself, so a `toString` getter reached through a
        // primitive sees the primitive in strict code.
        let key = engine.key("toString");
        let method = engine.get_on_value(this, key)?;
        engine.call(method, this, &[])
    });
    let value_of = engine.free_method(prototype, "valueOf", 0, |engine, this, _| {
        let object = engine.to_object(this)?;
        Ok(Value::object(object.raw()))
    });
    engine.realm.object_value_of = value_of;

    // `__proto__` is an accessor on `Object.prototype`, which is why `({}).__proto__` works and
    // `Object.create(null).__proto__` is an ordinary property.
    let getter = engine.make_free_native("get __proto__", 0, |engine, this, _| {
        let object = engine.to_object(this)?;
        let proto = engine.get_prototype_of(object)?;
        Ok(if proto.is_some() {
            Value::object(proto.raw())
        } else {
            Value::NULL
        })
    });
    let setter = engine.make_native("set __proto__", 1, |engine, this, args| {
        // `RequireObjectCoercible` first, `null.__proto__ = {}` is a `TypeError` about the
        // receiver, before anything is said about the value.
        if this.is_nullish() {
            return engine.throw_type_error(
                Message::CalledOnNullOrUndefined,
                &["set Object.prototype.__proto__"],
            );
        }
        let value = Engine::arg(args, 0);
        if !value.is_object() && !value.is_null() {
            return Ok(Value::UNDEFINED);
        }
        if !this.is_object() {
            return Ok(Value::UNDEFINED);
        }
        let object = ObjectId::from_raw(this.as_handle());
        let proto = if value.is_object() {
            ObjectId::from_raw(value.as_handle())
        } else {
            ObjectId::NONE
        };
        // A refusal is a `TypeError` rather than silence, a cycle, or an object that has been made
        // non-extensible, would otherwise look as though the assignment had worked.
        if !engine.set_prototype_of(object, proto)? {
            return engine.refuse_set_prototype(object);
        }
        Ok(Value::UNDEFINED)
    });
    let key = engine.key("__proto__");
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, key, property);

    // Annex B's accessor methods, each `defineProperty` or `getOwnPropertyDescriptor` with the
    // arguments reordered and coerced in a particular order.
    engine.receiver_method(prototype, "__defineGetter__", 2, |engine, this, args| {
        define_accessor(engine, this, args, true)
    });
    engine.receiver_method(prototype, "__defineSetter__", 2, |engine, this, args| {
        define_accessor(engine, this, args, false)
    });
    engine.free_method(prototype, "__lookupGetter__", 1, |engine, this, args| {
        lookup_accessor(engine, this, Engine::arg(args, 0), true)
    });
    engine.free_method(prototype, "__lookupSetter__", 1, |engine, this, args| {
        lookup_accessor(engine, this, Engine::arg(args, 0), false)
    });

    let constructor = engine.make_constructor("Object", 1, prototype, |engine, _, args| {
        // `new O(x)` where `O` extends `Object` builds a fresh object with `O.prototype` and
        // ignores `x` altogether, only `Object(x)` itself is a conversion.
        let subclassed = engine.native_new_target.is_object()
            && engine.native_new_target != Value::object(engine.realm.object_constructor.raw());
        let value = Engine::arg(args, 0);
        if subclassed || value.is_nullish() {
            let object = engine.new_ordinary_object();
            engine.retarget(object)?;
            return Ok(Value::object(object.raw()));
        }
        let object = engine.to_object(value)?;
        Ok(Value::object(object.raw()))
    });
    engine.mark_self_building(constructor);

    engine.realm.object_keys = engine.free_method(constructor, "keys", 1, |engine, _, args| {
        keys(engine, Engine::arg(args, 0))
    });
    engine.free_method(constructor, "values", 1, |engine, _, args| {
        let object = engine.to_object(Engine::arg(args, 0))?;
        if let Some(run) = engine.plain_source(object) {
            // Every property is data, no getter to run, so each value is one read of its slot.
            let held = engine.objects.get(object);
            let values = run
                .iter()
                .filter(|property| {
                    property.enumerable && matches!(property.key, PropertyKey::Name(_))
                })
                .map(|property| held.slot(property.slot))
                .collect();
            let array = engine.new_array(values);
            return Ok(Value::object(array.raw()));
        }
        let mut out = Vec::new();
        let keys = engine.own_keys(object)?;
        engine.root_keys(&keys);
        for key in keys {
            if key.is_symbol() {
                continue;
            }
            // A waiting name that is not enumerable is passed over unmade.
            if engine.waiting_enumerable(object, key) == Some(false) {
                continue;
            }
            let Some(property) = engine.get_own_property(object, key)? else {
                continue;
            };
            if !property.attributes.is_enumerable() {
                continue;
            }
            let value = engine.get(object, key)?;
            engine.push_rooted(&mut out, value);
        }
        let array = engine.new_array(out);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(constructor, "entries", 1, |engine, _, args| {
        let object = engine.to_object(Engine::arg(args, 0))?;
        if let Some(run) = engine.plain_source(object) {
            // Nothing here runs a program, so the layout holds to the end and an allocation
            // may collect without the object, which the caller's argument roots, changing.
            let mut out = Vec::with_capacity(run.len());
            for property in run.iter() {
                let PropertyKey::Name(name) = property.key else {
                    continue;
                };
                if !property.enumerable {
                    continue;
                }
                let value = engine.objects.get(object).slot(property.slot);
                let pair = engine.new_array_of_values([Value::string(name.raw()), value]);
                engine.push_rooted(&mut out, Value::object(pair.raw()));
            }
            let array = engine.new_array(out);
            return Ok(Value::object(array.raw()));
        }
        let mut out = Vec::new();
        let keys = engine.own_keys(object)?;
        engine.gathered(keys.len().saturating_mul(ENTRY_WORDS))?;
        engine.root_keys(&keys);
        for key in keys {
            if key.is_symbol() {
                continue;
            }
            // A waiting name that is not enumerable is passed over unmade.
            if engine.waiting_enumerable(object, key) == Some(false) {
                continue;
            }
            let Some(property) = engine.get_own_property(object, key)? else {
                continue;
            };
            if !property.attributes.is_enumerable() {
                continue;
            }
            let name = engine.key_to_string(key);
            engine.root(name);
            let value = engine.get(object, key)?;
            let pair = engine.new_array_of_values([name, value]);
            engine.push_rooted(&mut out, Value::object(pair.raw()));
        }
        let array = engine.new_array(out);
        Ok(Value::object(array.raw()))
    });
    engine.method(constructor, "assign", 2, |engine, _, args| {
        let target = engine.to_object(Engine::arg(args, 0))?;
        for &source in args.iter().skip(1) {
            engine.copy_own_enumerable(source, target, &[], true)?;
        }
        Ok(Value::object(target.raw()))
    });
    // Made under its prototype's ordinary root, the layout compiled code makes one under itself
    // (`Builder::object_create`).
    engine.realm.object_create = engine.free_method(constructor, "create", 2, |engine, _, args| {
        let object = engine.object_created(Engine::arg(args, 0))?;
        let descriptors = Engine::arg(args, 1);
        if !descriptors.is_undefined() {
            define_properties(engine, object, descriptors)?;
        }
        Ok(Value::object(object.raw()))
    });
    // Known by identity to compiled code, which answers it for an object of known layouts
    // (`Builder::prototype_of_known`).
    engine.realm.get_prototype_of[0] =
        engine.free_method(constructor, "getPrototypeOf", 1, |engine, _, args| {
            let object = engine.to_object(Engine::arg(args, 0))?;
            let proto = engine.get_prototype_of(object)?;
            Ok(if proto.is_some() {
                Value::object(proto.raw())
            } else {
                Value::NULL
            })
        });
    engine.method(constructor, "setPrototypeOf", 2, |engine, _, args| {
        let value = Engine::arg(args, 0);
        let proto = Engine::arg(args, 1);
        // `RequireObjectCoercible` first, `null` and `undefined` are a `TypeError`, and anything
        // else that is not an object is handed straight back.
        if value.is_nullish() {
            return engine
                .throw_type_error(Message::CalledOnNullOrUndefined, &["Object.setPrototypeOf"]);
        }
        if !proto.is_object() && !proto.is_null() {
            let shown = engine.describe(proto);
            return engine.throw_type_error(Message::ProtoObjectOrNull, &[&shown]);
        }
        if !value.is_object() {
            return Ok(value);
        }
        let object = ObjectId::from_raw(value.as_handle());
        let wanted = if proto.is_object() {
            ObjectId::from_raw(proto.as_handle())
        } else {
            ObjectId::NONE
        };
        if !engine.set_prototype_of(object, wanted)? {
            return engine.refuse_set_prototype(object);
        }
        Ok(value)
    });
    engine.method(constructor, "defineProperty", 3, |engine, _, args| {
        let target = target_object(engine, Engine::arg(args, 0), "Object.defineProperty")?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        engine.root_key(key);
        let descriptor = engine.to_descriptor(Engine::arg(args, 2))?;
        if !engine.define_property_from_descriptor(target, key, &descriptor)? {
            return engine.refuse_define(target, key);
        }
        Ok(Value::object(target.raw()))
    });
    engine.method(constructor, "defineProperties", 2, |engine, _, args| {
        let target = target_object(engine, Engine::arg(args, 0), "Object.defineProperties")?;
        define_properties(engine, target, Engine::arg(args, 1))?;
        Ok(Value::object(target.raw()))
    });
    engine.free_method(
        constructor,
        "getOwnPropertySymbols",
        1,
        |engine, _, args| {
            // An ordinary object whose layout lists every own key as an enumerable name has none, a
            // deep comparison asks every object it walks.
            if layout_all_names(engine, Engine::arg(args, 0)).is_some() {
                let array = engine.new_array(Vec::new());
                return Ok(Value::object(array.raw()));
            }
            let object = engine.to_object(Engine::arg(args, 0))?;
            // Private names are not among them, `own_keys` never reports one, which is the whole
            // reason they are their own kind of key rather than a symbol with a flag.
            let out: Vec<Value> = engine
                .own_keys(object)?
                .into_iter()
                .filter_map(|key| match key {
                    PropertyKey::Symbol(id) => Some(Value::symbol(id.raw())),
                    _ => None,
                })
                .collect();
            let array = engine.new_array(out);
            Ok(Value::object(array.raw()))
        },
    );
    engine.free_method(constructor, "getOwnPropertyNames", 1, |engine, _, args| {
        if let Some(names) = layout_all_names(engine, Engine::arg(args, 0)) {
            return Ok(names_array(engine, &names));
        }
        let object = engine.to_object(Engine::arg(args, 0))?;
        let mut out = Vec::new();
        let keys = engine.listed_keys(object)?;
        engine.root_keys(&keys);
        for key in keys {
            if key.is_symbol() {
                continue;
            }
            out.push(engine.key_to_string(key));
        }
        let array = engine.new_array(out);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(
        constructor,
        "getOwnPropertyDescriptor",
        2,
        |engine, _, args| {
            let object = engine.to_object_rooted(Engine::arg(args, 0))?;
            let key = engine.to_property_key(Engine::arg(args, 1))?;
            let Some(property) = engine.get_own_property(object, key)? else {
                return Ok(Value::UNDEFINED);
            };
            Ok(engine.descriptor_object(property))
        },
    );
    engine.free_method(
        constructor,
        "getOwnPropertyDescriptors",
        1,
        |engine, _, args| {
            let object = engine.to_object(Engine::arg(args, 0))?;
            let out = engine.new_object(engine.realm.object_prototype);
            // Every step of this loop can be a proxy trap, while the answer and its keys are held
            // only by Rust locals.
            engine.root_object(out);
            let keys = engine.own_keys(object)?;
            engine.gathered(keys.len().saturating_mul(DESCRIPTOR_WORDS))?;
            for &key in &keys {
                engine.root_key(key);
            }
            for key in keys {
                let Some(property) = engine.get_own_property(object, key)? else {
                    continue;
                };
                let descriptor = engine.descriptor_object(property);
                engine.create_data_property_or_throw(out, key, descriptor)?;
            }
            Ok(Value::object(out.raw()))
        },
    );
    engine.free_method(constructor, "groupBy", 2, |engine, _, args| {
        let groups = group_by(engine, Engine::arg(args, 0), Engine::arg(args, 1))?;
        // A null prototype, so that a key called `toString` is a group and not a method.
        let out = engine.new_object(ObjectId::NONE);
        // Held by Rust locals alone, and a define under an index may collect
        // (`Engine::note_bytes`).
        engine.root_object(out);
        for (key, values) in groups {
            let array = engine.new_array(values);
            engine.root_object(array);
            engine.create_data_property_or_throw(out, key, Value::object(array.raw()))?;
        }
        Ok(Value::object(out.raw()))
    });
    engine.method(constructor, "freeze", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(value);
        }
        let object = ObjectId::from_raw(value.as_handle());
        if !engine.set_integrity_level(object, true)? {
            return engine.refuse_prevent_extensions(object, Message::CannotFreeze);
        }
        Ok(value)
    });
    engine.method(constructor, "seal", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(value);
        }
        let object = ObjectId::from_raw(value.as_handle());
        if !engine.set_integrity_level(object, false)? {
            return engine.refuse_prevent_extensions(object, Message::CannotSeal);
        }
        Ok(value)
    });
    engine.free_method(constructor, "isFrozen", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(Value::TRUE);
        }
        let object = ObjectId::from_raw(value.as_handle());
        let answer = engine.test_integrity_level(object, true)?;
        Ok(Value::bool(answer))
    });
    engine.free_method(constructor, "isSealed", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(Value::TRUE);
        }
        let object = ObjectId::from_raw(value.as_handle());
        let answer = engine.test_integrity_level(object, false)?;
        Ok(Value::bool(answer))
    });
    engine.method(constructor, "preventExtensions", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if value.is_object() {
            let object = ObjectId::from_raw(value.as_handle());
            if !engine.prevent_extensions(object)? {
                return engine.refuse_prevent_extensions(object, Message::CannotPreventExt);
            }
        }
        Ok(value)
    });
    engine.free_method(constructor, "isExtensible", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        if !value.is_object() {
            return Ok(Value::FALSE);
        }
        let answer = engine.is_extensible(ObjectId::from_raw(value.as_handle()))?;
        Ok(Value::bool(answer))
    });
    let has_own_of = engine.free_method(constructor, "hasOwn", 2, |engine, _, args| {
        // `Object.prototype.hasOwnProperty` in a form that works on an object whose prototype is
        // `null`, and on one that has shadowed the method, which is why it exists.
        let object = engine.to_object_rooted(Engine::arg(args, 0))?;
        let key = engine.to_property_key(Engine::arg(args, 1))?;
        let found = engine.get_own_property(object, key)?.is_some();
        Ok(Value::bool(found))
    });
    // Compiled code answers it for an object as it answers `hasOwnProperty` (`Native::HasOwnOf`).
    engine.realm.object_has_own = has_own_of;
    // Written out in compiled code as one comparison (`Arithmetic::OBJECT_IS`), rather than a call
    // through the engine.
    let is = engine.free_method(constructor, "is", 2, |engine, _, args| {
        let same = engine.same_value(Engine::arg(args, 0), Engine::arg(args, 1));
        Ok(Value::bool(same))
    });
    engine.set_arithmetic(
        is,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::OBJECT_IS,
            unary: None,
        },
    );
    engine.free_method(constructor, "fromEntries", 1, |engine, _, args| {
        let iterable = Engine::arg(args, 0);
        // A refusal naming nothing, `undefined is not iterable`, for `null` too.
        if iterable.is_nullish() {
            return engine.throw_type_error(Message::NotIterable, &[]);
        }
        let object = engine.new_ordinary_object();
        let guard = engine.root(Value::object(object.raw()));
        let result = from_entries(engine, object, iterable);
        engine.unroot(guard);
        result?;
        Ok(Value::object(object.raw()))
    });

    engine.realm.object_constructor = constructor;
}

/// `AddEntriesFromIterable`, one entry at a time, closing the iterator on any refusal.
///
/// Each entry is read and defined before the next is asked for, which a program can see.
fn from_entries(engine: &mut Engine, object: ObjectId, iterable: Value) -> JsResult<()> {
    let (iterator, next) = engine.open_iterator_rooted(iterable)?;
    let done_key = engine.key("done");
    let value_key = engine.key("value");
    // What one step holds across the program's getters and conversion, in four slots each step
    // takes over.
    let held = [(); 4].map(|()| engine.root(Value::UNDEFINED));
    loop {
        engine.count_step()?;
        let entry = if let Some(step) = engine.step_realm_iterator(iterator, next) {
            // An iterator the realm made, stepped by the realm's `next`, no `{value, done}`.
            let Some(entry) = step? else { return Ok(()) };
            entry
        } else {
            let result = engine.call(next, iterator, &[])?;
            engine.replace_root(held[0], result);
            if !result.is_object() {
                let shown = engine.describe(result);
                return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
            }
            let step = ObjectId::from_raw(result.as_handle());
            let done = engine.get(step, done_key)?;
            if engine.to_boolean(done) {
                return Ok(());
            }
            engine.get(step, value_key)?
        };
        engine.replace_root(held[1], entry);
        if !entry.is_object() {
            engine.close_iterator_quietly(iterator);
            let shown = engine.describe(entry);
            return engine.throw_type_error(Message::IteratorValueNotAnObject, &[&shown]);
        }
        let placed = (|engine: &mut Engine| {
            let key_value = engine.get_on_value(entry, PropertyKey::Index(0))?;
            engine.replace_root(held[2], key_value);
            let value = engine.get_on_value(entry, PropertyKey::Index(1))?;
            engine.replace_root(held[3], value);
            let key = engine.to_property_key(key_value)?;
            engine.create_data_property_or_throw(object, key, value)
        })(engine);
        if let Err(error) = placed {
            // Held while the iterator's own `return` runs, which is the program's code.
            engine.root(error);
            engine.close_iterator_quietly(iterator);
            return Err(error);
        }
    }
}

/// The own enumerable string keys of a value, as strings.
///
/// From the layout's list for an ordinary object without elements ([`Shapes::enumerable_names`]).
///
/// [`Shapes::enumerable_names`]: crate::heap::shape::Shapes::enumerable_names
fn layout_names(
    engine: &mut Engine,
    value: Value,
) -> Option<std::rc::Rc<[crate::heap::string::StringId]>> {
    if !value.is_object() {
        return None;
    }
    let object = engine.objects.get(ObjectId::from_raw(value.as_handle()));
    // An object with names declared lazily lists them where declared, waiting or made, which its
    // layout does not say.
    if !matches!(*object.data(), ObjectData::Ordinary { .. })
        || !object.elements.is_empty()
        || object.lazy()
    {
        return None;
    }
    let (shape, watched) = (object.shape, object.watched());
    engine.shapes.enumerable_names(shape, watched)
}

/// [`layout_names`] where they are every own key, the layout holding no symbol and nothing that is
/// not enumerable, so they are what `Object.getOwnPropertyNames` lists too.
fn layout_all_names(
    engine: &mut Engine,
    value: Value,
) -> Option<std::rc::Rc<[crate::heap::string::StringId]>> {
    let names = layout_names(engine, value)?;
    let shape = engine
        .objects
        .get(ObjectId::from_raw(value.as_handle()))
        .shape;
    let held = engine.shapes.get(shape);
    (!held.dictionary() && held.count as usize == names.len()).then_some(names)
}

/// An array of names, as a run of values. An empty one starts as every empty array does.
fn names_array(engine: &mut Engine, names: &[crate::heap::string::StringId]) -> Value {
    let of = if names.is_empty() {
        kind::PACKED_SMI
    } else {
        kind::PACKED
    };
    let array = engine.new_array_from(names.iter().map(|&name| Value::string(name.raw())), of);
    Value::object(array.raw())
}

/// Words a key listed by `Object.keys` holds while the list is made, its string, its slot in the
/// answer, its root and its place in the list of keys.
const KEY_WORDS: usize = 6;

/// Words an entry of `Object.entries` holds, the key's and the array of two it is put in.
const ENTRY_WORDS: usize = 8;

/// Words an `Object.getOwnPropertyDescriptors` key holds, the key's and its descriptor's object
/// of up to four properties under the answer's.
const DESCRIPTOR_WORDS: usize = 16;

/// `Object.keys(value)`, the layout's names where an ordinary object has them ([`layout_names`]).
///
/// Else the walk of its own keys. Compiled code calls it directly (`RuntimeCall::ObjectKeys`).
pub(crate) fn keys(engine: &mut Engine, value: Value) -> JsResult {
    if let Some(names) = layout_names(engine, value) {
        return Ok(names_array(engine, &names));
    }
    if let Some(names) = dense_names(engine, value)? {
        let array = engine.new_array_of_names(names);
        return Ok(Value::object(array.raw()));
    }
    let names = own_enumerable_names(engine, value)?;
    let array = engine.new_array_of_names(names);
    Ok(Value::object(array.raw()))
}

/// The names of an ordinary object or array whose elements are one dense run.
///
/// An element of a dense run is an enumerable data property, as a different one is kept sparse, so
/// the run's indices come first in order and then the layout's names, none asked about one by one.
fn dense_names(engine: &mut Engine, value: Value) -> JsResult<Option<Vec<Value>>> {
    if !value.is_object() {
        return Ok(None);
    }
    let object = engine.objects.get(ObjectId::from_raw(value.as_handle()));
    if !matches!(
        *object.data(),
        ObjectData::Ordinary { .. } | ObjectData::Array { .. }
    ) || object.lazy()
    {
        return Ok(None);
    }
    let present: Vec<u32> = match object.elements.view() {
        ElementsRef::Dense(values) => (0..values.len() as u32)
            .filter(|&at| !values[at as usize].is_empty())
            .collect(),
        ElementsRef::Doubles(words) => (0..words.len() as u32)
            .filter(|&at| words[at as usize] != crate::heap::object::HOLE_NAN)
            .collect(),
        ElementsRef::None | ElementsRef::Sparse(_) => return Ok(None),
    };
    let (shape, watched) = (object.shape, object.watched());
    // `None` for a layout with an index among its names, which the walk orders.
    let Some(names) = engine.shapes.enumerable_names(shape, watched) else {
        return Ok(None);
    };
    engine.gathered(present.len().saturating_mul(KEY_WORDS))?;
    let mut out = Vec::with_capacity(present.len() + names.len());
    for index in present {
        // A large index is a new string, held while the next is made.
        let name = engine.key_to_string(PropertyKey::Index(index));
        engine.push_rooted(&mut out, name);
    }
    out.extend(names.iter().map(|&name| Value::string(name.raw())));
    Ok(Some(out))
}

fn own_enumerable_names(engine: &mut Engine, value: Value) -> JsResult<Vec<Value>> {
    let object = engine.to_object(value)?;
    let mut out = Vec::new();
    let keys = engine.own_keys(object)?;
    engine.gathered(keys.len().saturating_mul(KEY_WORDS))?;
    engine.root_keys(&keys);
    for key in keys {
        if key.is_symbol() {
            continue;
        }
        // A name waiting to be made is listed or passed over as it was declared, unmade.
        let enumerable = match engine.waiting_enumerable(object, key) {
            Some(enumerable) => enumerable,
            None => engine
                .get_own_property(object, key)?
                .is_some_and(|property| property.attributes.is_enumerable()),
        };
        if !enumerable {
            continue;
        }
        let name = engine.key_to_string(key);
        engine.push_rooted(&mut out, name);
    }
    Ok(out)
}

/// `Object.defineProperties`, shared with `Object.create`.
fn define_properties(engine: &mut Engine, target: ObjectId, descriptors: Value) -> JsResult<()> {
    let source = engine.to_object(descriptors)?;
    // The target is the caller's, the source may be a wrapper made a line ago, and the keys are a
    // `Vec` of heap entries. All three have to last through a loop of getters.
    engine.root_object(target);
    engine.root_object(source);
    let keys = engine.own_keys(source)?;
    engine.root_keys(&keys);
    let mut properties = Vec::new();
    for key in keys {
        let Some(property) = engine.get_own_property(source, key)? else {
            continue;
        };
        if !property.attributes.is_enumerable() {
            continue;
        }
        let descriptor = engine.get(source, key)?;
        let descriptor = engine.to_descriptor(descriptor)?;
        properties.push((key, descriptor));
    }
    // Conversion of every descriptor precedes the first definition. A later getter or invalid
    // descriptor must observe the unchanged target, and to_descriptor holds the gathered values.
    for (key, descriptor) in properties {
        if !engine.define_property_from_descriptor(target, key, &descriptor)? {
            return engine.refuse_define(target, key);
        }
    }
    Ok(())
}

impl Engine {
    /// `Object.create`'s object of `prototype`, an object or `null`, else its `TypeError`.
    ///
    /// Made under the prototype's ordinary root, the layout compiled code makes one under itself
    /// for a constant prototype (`Builder::object_create`).
    pub(crate) fn object_created(&mut self, prototype: Value) -> JsResult<ObjectId> {
        let parent = if prototype.is_object() {
            ObjectId::from_raw(prototype.as_handle())
        } else if prototype.is_null() {
            ObjectId::NONE
        } else {
            let shown = self.describe(prototype);
            return self.throw_type_error(Message::ProtoObjectOrNull, &[&shown]);
        };
        Ok(self.new_object(parent))
    }

    /// `Object.prototype.hasOwnProperty` of `this` and `key`, by the built-in's steps.
    ///
    /// The key first, then the receiver made an object, the layout's answer written into the shared
    /// table, only for a key the probe finds by its own word.
    pub(crate) fn has_own_remembered(&mut self, this: Value, key: Value) -> JsResult<bool> {
        let found = Self::key_as_found(key);
        let key = self.to_property_key(key)?;
        let object = self.to_object(this)?;
        let own = self.get_own_property(object, key)?.is_some();
        if found == Some(key) {
            self.remember_read(Value::object(object.raw()), key);
        }
        Ok(own)
    }

    /// A property key as the string a program would see.
    pub(crate) fn key_to_string(&mut self, key: PropertyKey) -> Value {
        match key {
            // The string kept for a small one ([`Engine::printed`]), a proxy's trap is handed every
            // index of an array a reactive wrapper reads, and each was a string made anew.
            PropertyKey::Index(index) if (index as usize) < crate::engine::PRINTED_INTEGERS => {
                Value::string(self.printed(index as usize).raw())
            }
            PropertyKey::Index(index) => {
                let text = index.to_string();
                self.string_value(&text)
            }
            PropertyKey::Name(id) => Value::string(id.raw()),
            PropertyKey::Symbol(id) | PropertyKey::Private(id) => Value::symbol(id.raw()),
        }
    }
}

impl Engine {
    /// `SetIntegrityLevel`, sealing an object, and freezing it when asked.
    ///
    /// Sealing makes every own property non-configurable, freezing also data properties
    /// non-writable. Both report `false` rather than throwing when the object refuses.
    ///
    /// # Errors
    /// From a proxy's traps.
    pub(crate) fn set_integrity_level(&mut self, object: ObjectId, frozen: bool) -> JsResult<bool> {
        if !self.prevent_extensions(object)? {
            return Ok(false);
        }
        if self.integrity_in_one(object, frozen) {
            return Ok(true);
        }
        let keys = self.own_keys(object)?;
        self.root_keys(&keys);
        for key in keys {
            let descriptor = if frozen {
                // A getter has nothing to freeze, `writable` is not one of its fields, and
                // restating it would be the one change a non-configurable accessor refuses.
                let Some(existing) = self.get_own_property(object, key)? else {
                    continue;
                };
                if existing.is_accessor() {
                    Descriptor {
                        configurable: Some(false),
                        ..Descriptor::default()
                    }
                } else {
                    Descriptor {
                        writable: Some(false),
                        configurable: Some(false),
                        ..Descriptor::default()
                    }
                }
            } else {
                Descriptor {
                    configurable: Some(false),
                    ..Descriptor::default()
                }
            };
            // `DefinePropertyOrThrow`, so a property refusing to freeze is a `TypeError`.
            if !self.define_property_from_descriptor(object, key, &descriptor)? {
                if matches!(key, PropertyKey::Index(_)) && self.typed_array_of(object).is_some() {
                    let message = if frozen {
                        Message::CannotFreezeArrayBufferView
                    } else {
                        Message::CannotSealArrayBufferView
                    };
                    return self.throw_type_error(message, &[]);
                }
                return self.refuse_define(object, key);
            }
        }
        Ok(true)
    }

    /// A plain object sealed or frozen in one step, changing its layout once.
    ///
    /// For an object of only named properties in a shared layout, with no elements or waiting
    /// names.
    fn integrity_in_one(&mut self, object: ObjectId, frozen: bool) -> bool {
        let held = self.objects.get(object);
        let shape = held.shape;
        // No host's object, a compact record keeps its spilled run in the data word, so the class
        // decides.
        let plain = matches!(*held.data(), ObjectData::Ordinary { class, .. } if class == crate::host::HostClass::NONE)
            && held.elements.is_empty()
            && !held.lazy();
        // A layout of the object's own is changed the walk's way, a watched object's, and so every
        // prototype's.
        if !plain
            || self.sandbox_of(object).is_some()
            || self.host_exotic(object).is_some()
            || self.shapes.get(shape).unique()
        {
            return false;
        }
        let Some(target) = self.shapes.with_integrity(shape, frozen) else {
            return false;
        };
        self.shapes.leave(shape);
        self.objects.get_mut(object).shape = target;
        true
    }

    /// `TestIntegrityLevel`, whether it is sealed, or frozen.
    ///
    /// # Errors
    /// From a proxy's traps.
    pub(crate) fn test_integrity_level(
        &mut self,
        object: ObjectId,
        frozen: bool,
    ) -> JsResult<bool> {
        if self.is_extensible(object)? {
            return Ok(false);
        }
        let keys = self.own_keys(object)?;
        self.root_keys(&keys);
        for key in keys {
            let Some(property) = self.get_own_property(object, key)? else {
                continue;
            };
            if property.attributes.is_configurable() {
                return Ok(false);
            }
            if frozen && !property.is_accessor() && property.attributes.is_writable() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The object `Object.defineProperty` and `Object.defineProperties` define on.
fn target_object(engine: &mut Engine, value: Value, function: &str) -> JsResult<ObjectId> {
    if !value.is_object() {
        return engine.throw_type_error(Message::CalledOnNonObject, &[function]);
    }
    Ok(ObjectId::from_raw(value.as_handle()))
}

/// `__defineGetter__` and `__defineSetter__`.
///
/// The descriptor names only the half it was given, so a getter defined on a property with a
/// setter keeps the setter.
fn define_accessor(engine: &mut Engine, this: Value, args: &[Value], getter: bool) -> JsResult {
    let object = engine.to_object_rooted(this)?;
    let function = Engine::arg(args, 1);
    if !engine.is_callable(function) {
        let message = if getter {
            Message::ObjectGetterExpectingFunction
        } else {
            Message::ObjectSetterExpectingFunction
        };
        return engine.throw_type_error(message, &[]);
    }
    let key = engine.to_property_key(Engine::arg(args, 0))?;
    let descriptor = Descriptor {
        get: getter.then_some(function),
        set: (!getter).then_some(function),
        enumerable: Some(true),
        configurable: Some(true),
        ..Descriptor::default()
    };
    engine.define_property_or_throw(object, key, &descriptor)?;
    Ok(Value::UNDEFINED)
}

/// `__lookupGetter__` and `__lookupSetter__`, which walk the prototype chain by hand.
///
/// The walk stops at the first object that *has* the property, accessor or not, a data property
/// shadowing an inherited getter means there is no getter to find.
fn lookup_accessor(engine: &mut Engine, this: Value, name: Value, getter: bool) -> JsResult {
    let mut object = engine.to_object_rooted(this)?;
    let key = engine.to_property_key(name)?;
    loop {
        if let Some(property) = engine.get_own_property(object, key)? {
            if !property.is_accessor() {
                return Ok(Value::UNDEFINED);
            }
            let half = if getter {
                property.value
            } else {
                property.setter
            };
            return Ok(if half.is_empty() {
                Value::UNDEFINED
            } else {
                half
            });
        }
        object = engine.get_prototype_of(object)?;
        if object.is_none() {
            return Ok(Value::UNDEFINED);
        }
    }
}

/// Words a group holds outside the heap beside its values, its key and list, the list's own
/// allocation and its entry in the table of keys, with the room their doubling leaves.
pub(super) const GROUP_WORDS: usize = 16;

/// `GroupBy`, which `Object.groupBy` and `Map.groupBy` share.
///
/// The groups keep the order their keys were first seen in, so this is a list of pairs rather
/// than a map.
pub(super) fn group_by(
    engine: &mut Engine,
    items: Value,
    callback: Value,
) -> JsResult<Vec<(PropertyKey, Vec<Value>)>> {
    if items.is_nullish() {
        return engine.throw_type_error(Message::CalledOnNullOrUndefined, &["Object.groupBy"]);
    }
    if !engine.is_callable(callback) {
        let shown = engine.describe(callback);
        return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
    }
    // `GetIterator`, not an array-like walk, stepped one value at a time with the callback between,
    // as `GroupBy` does.
    let (iterator, next) = engine.open_iterator_rooted(items)?;
    let mut groups: Vec<(PropertyKey, Vec<Value>)> = Vec::new();
    let mut found: rustc_hash::FxHashMap<PropertyKey, usize> = rustc_hash::FxHashMap::default();
    let mut index = 0usize;
    while let Some(value) = engine.builtin_iterator_step(iterator, next)? {
        // Held in a Rust vector while the callback runs for the ones after it.
        engine.root(value);
        let key = engine
            .call(callback, Value::UNDEFINED, &[value, Value::from(index)])
            .and_then(|key| engine.to_property_key(key));
        let key = match key {
            Ok(key) => key,
            Err(error) => {
                engine.close_iterator_quietly(iterator);
                return Err(error);
            }
        };
        engine.root_key(key);
        match found.entry(key) {
            std::collections::hash_map::Entry::Occupied(at) => groups[*at.get()].1.push(value),
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(groups.len());
                groups.push((key, vec![value]));
            }
        }
        index += 1;
        engine.count_step()?;
        // The groups are lists the collector does not see, the budget refuses an endless source.
        engine.gathered(index.saturating_add(groups.len().saturating_mul(GROUP_WORDS)))?;
    }
    Ok(groups)
}

/// `Object.prototype.toString`, named so a message tells it apart from other `toString`s.
///
/// An object still carrying it shows as `#<Constructor>` (`Engine::describe`).
pub(crate) fn object_to_string(engine: &mut Engine, this: Value, _: &[Value]) -> JsResult {
    object_tag(engine, this)
}

/// `Object.prototype.toString`, the fallback of `Array.prototype.toString` without `join`.
///
/// # Errors
/// Whatever reading `Symbol.toStringTag` throws.
pub(crate) fn object_tag(engine: &mut Engine, this: Value) -> JsResult {
    // `Object.prototype.toString.call(x)` is how older programs ask what `x` is, and the exact
    // strings are still relied on.
    if this.is_undefined() {
        return Ok(tag_text(engine, 0));
    }
    if this.is_null() {
        return Ok(tag_text(engine, 1));
    }
    let tag_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::ToStringTag));
    // A primitive, or an object whose chain holds no code-running tag, is answered without
    // `ToObject`, by the realm's builtin tag string.
    let object = this
        .is_object()
        .then(|| ObjectId::from_raw(this.as_handle()));
    if object.is_none_or(|object| !engine.answers_itself(object)) {
        let from = object.unwrap_or_else(|| engine.primitive_prototype(this));
        // A layout whose chain was walked and held no tag, under the prototypes' generation,
        // answered without walking again.
        let way = engine.objects.get(from).shape.raw() as usize % crate::engine::UNTAGGED;
        if engine.untagged[way] == (engine.objects.get(from).shape, engine.protos) {
            let builtin = builtin_tag(engine, this);
            return Ok(tag_text(engine, builtin));
        }
        if let Some(found) = tag_on_chain(engine, from, tag_key) {
            if let Some(tag) = found.filter(|tag| tag.is_string()) {
                return tagged(engine, tag);
            }
            // Only where no tag was found at all, one that is no string may still be written.
            if found.is_none() && engine.learnable(engine.objects.get(from).shape) {
                let shape = engine.objects.get(from).shape;
                engine.untagged[shape.raw() as usize % crate::engine::UNTAGGED] =
                    (shape, engine.protos);
            }
            let builtin = builtin_tag(engine, this);
            return Ok(tag_text(engine, builtin));
        }
    }
    let object = engine.to_object(this)?;
    // `IsArray` is asked first, and a revoked proxy's answer to it is a `TypeError` that comes out
    // before anything reads `Symbol.toStringTag`.
    let is_array = engine.is_array_for(Value::object(object.raw()), "Object.prototype.toString")?;
    let tag = engine.get(object, tag_key)?;
    if tag.is_string() {
        return tagged(engine, tag);
    }
    // `IsArray` and `[[Call]]` both see through a proxy, so a proxy for an array says `Array` and
    // one for a function says `Function`, while a proxy for anything else says `Object`.
    if is_array {
        return Ok(tag_text(engine, 2));
    }
    let builtin = builtin_tag(engine, Value::object(object.raw()));
    Ok(tag_text(engine, builtin))
}

/// How many answers [`object_tag`] keeps in the realm.
///
/// `undefined`'s, `null`'s and the builtin tags', in [`TAG_TEXTS`]' order.
pub(crate) const OBJECT_TAGS: usize = 12;

/// What `Object.prototype.toString` answers where no `Symbol.toStringTag` says otherwise.
const TAG_TEXTS: [&str; OBJECT_TAGS] = [
    "[object Undefined]",
    "[object Null]",
    "[object Array]",
    "[object Arguments]",
    "[object Function]",
    "[object Error]",
    "[object Boolean]",
    "[object Number]",
    "[object String]",
    "[object Date]",
    "[object RegExp]",
    "[object Object]",
];

/// Answer `which` of [`TAG_TEXTS`], the realm's string, made the first time it is asked for.
fn tag_text(engine: &mut Engine, which: usize) -> Value {
    let mut held = engine.realm.object_tags[which];
    if held.is_none() {
        held = engine.strings.intern_str(TAG_TEXTS[which]);
        engine.realm.object_tags[which] = held;
    }
    Value::string(held.raw())
}

/// The builtin tag of a value that is no proxy, its index in [`TAG_TEXTS`].
///
/// A primitive's is its wrapper's, a symbol's and a bigint's `Object`.
fn builtin_tag(engine: &Engine, value: Value) -> usize {
    if value.is_string() {
        return 8;
    }
    if value.is_number() {
        return 7;
    }
    if value.is_bool() {
        return 6;
    }
    if !value.is_object() {
        return 11;
    }
    let object = ObjectId::from_raw(value.as_handle());
    match engine.objects.get(object).data() {
        ObjectData::Array { .. } => 2,
        ObjectData::Arguments { .. } => 3,
        ObjectData::Error => 5,
        ObjectData::Primitive(value) if value.is_string() => 8,
        ObjectData::Primitive(value) if value.is_number() => 7,
        ObjectData::Primitive(value) if value.is_bool() => 6,
        ObjectData::Date(_) => 9,
        _ if super::regexp::data_of(engine, value).is_some() => 10,
        _ if engine.is_callable(value) => 4,
        _ => 11,
    }
}

/// `Symbol.toStringTag` along a chain without running anything.
///
/// The data value found, `Some(None)` where no link has the key, and `None` where reading could run
/// code or a trap.
fn tag_on_chain(engine: &mut Engine, from: ObjectId, key: PropertyKey) -> Option<Option<Value>> {
    let mut at = from;
    for _ in 0..crate::runtime::PROTOTYPE_WALK {
        if at.is_none() {
            return Some(None);
        }
        if engine.answers_itself(at) {
            return None;
        }
        if let Some(property) = engine.ordinary_own_property(at, key) {
            return (!property.is_accessor()).then_some(Some(property.value));
        }
        at = engine.ordinary_prototype_of(at);
    }
    None
}

/// `[object ` and a string tag and `]`, every unit of the tag kept.
fn tagged(engine: &mut Engine, tag: Value) -> JsResult {
    use crate::engine::Piece;
    let tag = crate::heap::string::StringId::from_raw(tag.as_handle());
    engine.concat_texts(&[
        Piece::Text("[object "),
        Piece::String(tag),
        Piece::Text("]"),
    ])
}
