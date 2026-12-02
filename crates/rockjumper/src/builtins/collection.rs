// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Map`, `Set`, `WeakMap`, `WeakSet`, `WeakRef`, `FinalizationRegistry`, and the iterators.
//!
//! The four weak things here hold nothing, their entries are decided by the collector after the
//! ordinary marking, in [`Engine::collect`]. A `WeakMap`'s value survives only while
//! its key does, which is why that pass is a loop rather than a sweep, marking one value may be
//! what keeps another entry's key alive.
//!
//! [`Engine::collect`]: crate::engine::Engine::collect

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::ordered::{IterKind, TableKind};
use crate::heap::table::{Cell, Internal, RegistryState};
use crate::message::Message;
use crate::realm::WellKnown;
use crate::value::Value;

/// Builds all four collections and their iterators.
pub(super) fn install(engine: &mut Engine) {
    map(engine);
    set(engine);
    weak(engine);
    weak_ref(engine);
    registry(engine);
}

// `WeakRef` and `FinalizationRegistry`

/// The internal state behind a `WeakRef`, if this object is one.
fn weak_ref_slot(engine: &mut Engine, this: Value, method: &str) -> JsResult<u32> {
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        if let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
            && matches!(
                engine.internals.get(index as usize),
                Some(Internal::WeakRef(_))
            )
        {
            return Ok(index);
        }
    }
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

fn weak_ref(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.weak_ref_prototype = prototype;
    let constructor = engine.make_constructor("WeakRef", 1, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, args| {
        let target = Engine::arg(args, 0);
        if !can_be_weak_key(engine, target) {
            return engine.throw_type_error(Message::InvalidWeakRefsWeakRefConstructorTarget, &[]);
        }
        let object = engine.this_object(this, "WeakRef")?;
        // A target's identity is what the reference answers (`crate::host::pristine`).
        if target.is_object() {
            engine.unpristine_identity(ObjectId::from_raw(target.as_handle()));
        }
        let index = engine.alloc_internal(Internal::WeakRef(target));
        engine.attach_internal(object, index);
        // `AddToKeptObjects`, a target is there for the rest of the job that made the reference to
        // it, as it is for the rest of one that read it.
        engine.keep_alive(target);
        Ok(Value::object(object.raw()))
    });
    engine.to_string_tag(prototype, "WeakRef");
    engine.free_method(prototype, "deref", 0, |engine, this, _| {
        let index = weak_ref_slot(engine, this, "WeakRef.prototype.deref")?;
        let Some(Internal::WeakRef(target)) = engine.internals.get(index as usize) else {
            return Ok(Value::UNDEFINED);
        };
        let target = *target;
        if target.is_empty() {
            return Ok(Value::UNDEFINED);
        }
        // Reading a target keeps it alive until the end of the turn, so that two reads in one job
        // cannot disagree about whether it is there.
        engine.keep_alive(target);
        Ok(target)
    });
    engine.global_property("WeakRef", Value::object(constructor.raw()));
}

/// The internal state behind a `FinalizationRegistry`, if this object is one.
fn registry_slot(engine: &mut Engine, this: Value, method: &str) -> JsResult<u32> {
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        if let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
            && matches!(
                engine.internals.get(index as usize),
                Some(Internal::Registry(_))
            )
        {
            return Ok(index);
        }
    }
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

fn registry(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.finalization_registry_prototype = prototype;
    let constructor =
        engine.make_constructor("FinalizationRegistry", 1, prototype, |engine, _, _| {
            engine.throw_requires_new()
        });
    engine.set_construct(constructor, |engine, this, args| {
        let cleanup = Engine::arg(args, 0);
        if !engine.is_callable(cleanup) {
            return engine.throw_type_error(Message::WeakRefsCleanupMustBeCallable, &[]);
        }
        let object = engine.this_object(this, "FinalizationRegistry")?;
        // A native runs in its own realm, so this is the constructor's.
        let state = RegistryState::new(cleanup, engine.realm_index);
        let index = engine.alloc_internal(Internal::Registry(Box::new(state)));
        engine.attach_internal(object, index);
        Ok(Value::object(object.raw()))
    });
    engine.to_string_tag(prototype, "FinalizationRegistry");
    engine.method(prototype, "register", 2, |engine, this, args| {
        let index = registry_slot(engine, this, "FinalizationRegistry.prototype.register")?;
        let target = Engine::arg(args, 0);
        let held = Engine::arg(args, 1);
        let token = Engine::arg(args, 2);
        if !can_be_weak_key(engine, target) {
            return engine.throw_type_error(Message::InvalidWeakRefsRegisterTarget, &[]);
        }
        if engine.same_value(target, held) {
            return engine
                .throw_type_error(Message::WeakRefsRegisterTargetAndHoldingsMustNotBeSame, &[]);
        }
        if !token.is_undefined() && !can_be_weak_key(engine, token) {
            let shown = engine.describe(token);
            return engine.throw_type_error(Message::InvalidWeakRefsUnregisterToken, &[&shown]);
        }
        let token = if token.is_undefined() {
            Value::EMPTY
        } else {
            token
        };
        for each in [target, token] {
            if each.is_object() {
                engine.unpristine_identity(ObjectId::from_raw(each.as_handle()));
            }
        }
        if let Some(Internal::Registry(state)) = engine.internal_mut(index) {
            state.register(Cell {
                target,
                held,
                token,
                dead: false,
            });
        }
        // A cell is given back only after a cleanup, a job no synchronous loop reaches, and only a
        // major collection's walk weighs it.
        engine.note_unswept_bytes(size_of::<Option<Cell>>() + 8, "registrations");
        Ok(Value::UNDEFINED)
    });
    engine.method(prototype, "unregister", 1, |engine, this, args| {
        let index = registry_slot(engine, this, "FinalizationRegistry.prototype.unregister")?;
        let token = Engine::arg(args, 0);
        if !can_be_weak_key(engine, token) {
            let shown = engine.describe(token);
            return engine.throw_type_error(Message::InvalidWeakRefsUnregisterToken, &[&shown]);
        }
        let removed = match engine.internal_mut(index) {
            Some(Internal::Registry(state)) => state.unregister(token),
            _ => false,
        };
        Ok(Value::bool(removed))
    });
    engine.method(prototype, "cleanupSome", 0, |engine, this, args| {
        let index = registry_slot(engine, this, "FinalizationRegistry.prototype.cleanupSome")?;
        let callback = Engine::arg(args, 0);
        if !callback.is_undefined() && !engine.is_callable(callback) {
            return engine.throw_type_error(Message::WeakRefsCleanupMustBeCallable, &[]);
        }
        engine.run_cleanup(index, callback)?;
        Ok(Value::UNDEFINED)
    });
    engine.global_property("FinalizationRegistry", Value::object(constructor.raw()));
}

fn map(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.map_prototype = prototype;

    let constructor = engine.make_constructor("Map", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, args| {
        build(engine, this, args, TableKind::Map)
    });
    engine.realm.map_constructor = constructor;
    species(engine, constructor);

    engine.free_method(constructor, "groupBy", 2, |engine, _, args| {
        let items = Engine::arg(args, 0);
        let callback = Engine::arg(args, 1);
        if items.is_nullish() {
            return engine.throw_type_error(Message::CalledOnNullOrUndefined, &["Map.groupBy"]);
        }
        if !engine.is_callable(callback) {
            let shown = engine.describe(callback);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        // Keys compare by `SameValueZero`, unlike `Object.groupBy`'s, and `Map.groupBy({}, f)` is a
        // `TypeError` since it takes `GetIterator`.
        let (iterator, next) = engine.open_iterator_rooted(items)?;
        // Which group a key is, by `SameValueZero`, a table of the engine's own, the key to its
        // group's number, never seen by the program.
        let index = engine.new_collection(engine.realm.map_prototype, TableKind::Map);
        engine.root_object(index);
        let mut keys: Vec<Value> = Vec::new();
        let mut lists: Vec<Vec<Value>> = Vec::new();
        let mut at = 0usize;
        while let Some(value) = engine.builtin_iterator_step(iterator, next)? {
            engine.root(value);
            let key = match engine.call(callback, Value::UNDEFINED, &[value, Value::from(at)]) {
                Ok(key) => key,
                Err(error) => {
                    engine.close_iterator_quietly(iterator);
                    return Err(error);
                }
            };
            let key = if key.is_number() && key.as_number() == 0.0 {
                Value::int(0)
            } else {
                key
            };
            engine.root(key);
            let group = engine.table_get(index, key);
            if let Some(group) = group.as_int() {
                lists[group as usize].push(value);
            } else {
                engine.table_set(index, key, Value::int(lists.len() as i32))?;
                keys.push(key);
                lists.push(vec![value]);
            }
            at += 1;
            engine.count_step()?;
            // As `Object.groupBy`'s, lists the collector does not see.
            engine.gathered(
                at.saturating_add(lists.len().saturating_mul(super::object::GROUP_WORDS)),
            )?;
        }
        let object = engine.new_collection(engine.realm.map_prototype, TableKind::Map);
        engine.root(Value::object(object.raw()));
        for (key, list) in keys.into_iter().zip(lists) {
            let array = engine.new_array(list);
            engine.table_set(object, key, Value::object(array.raw()))?;
        }
        Ok(Value::object(object.raw()))
    });

    engine.to_string_tag(prototype, "Map");
    // A leaf that allocates nothing and runs no JavaScript, so the stub calls it without the
    // ordinary native boundary.
    engine.realm.map_get = engine.leaf_method(prototype, "get", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.get")?;
        Ok(engine.table_get(table, Engine::arg(args, 0)))
    });
    engine.realm.map_set = engine.receiver_method(prototype, "set", 2, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.set")?;
        engine.table_set(table, Engine::arg(args, 0), Engine::arg(args, 1))?;
        Ok(this)
    });
    engine.realm.map_has = engine.leaf_method(prototype, "has", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.has")?;
        Ok(Value::bool(engine.table_has(table, Engine::arg(args, 0))))
    });
    // `getOrInsert` is `get` and `set` in one lookup, which is what makes it worth having, the key
    // is hashed once instead of twice, and nothing can change the map in between.
    engine.receiver_method(prototype, "getOrInsert", 2, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.getOrInsert")?;
        let key = Engine::arg(args, 0);
        if engine.table_has(table, key) {
            return Ok(engine.table_get(table, key));
        }
        let value = Engine::arg(args, 1);
        engine.table_set(table, key, value)?;
        Ok(value)
    });
    engine.receiver_method(prototype, "getOrInsertComputed", 2, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.getOrInsertComputed")?;
        // `CanonicalizeKeyedCollectionKey` first, `-0` is stored and handed to the callback as `0`,
        // which is the key the map would have found.
        let key = match Engine::arg(args, 0) {
            key if key.is_number() && key.as_number() == 0.0 => Value::int(0),
            key => key,
        };
        let callback = Engine::arg(args, 1);
        if !engine.is_callable(callback) {
            return Err(super::array::callback_not_callable(engine, callback));
        }
        if engine.table_has(table, key) {
            return Ok(engine.table_get(table, key));
        }
        // The callback is JavaScript and can do anything to the map, including adding this very
        // key, so the answer is written afterwards, over whatever is there by then.
        let value = engine.call(callback, Value::UNDEFINED, &[key])?;
        engine.table_set(table, key, value)?;
        Ok(value)
    });
    engine.realm.map_delete =
        engine.receiver_method(prototype, "delete", 1, |engine, this, args| {
            let table = engine.this_table(this, TableKind::Map, "Map.prototype.delete")?;
            Ok(Value::bool(
                engine.table_delete(table, Engine::arg(args, 0)),
            ))
        });
    engine.receiver_method(prototype, "clear", 0, |engine, this, _| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.clear")?;
        engine.table_clear(table);
        Ok(Value::UNDEFINED)
    });
    engine.realm.map_size = engine.getter(prototype, "size", |engine, this, _| {
        let table = engine.this_table(this, TableKind::Map, "get Map.prototype.size")?;
        Ok(Value::from(engine.table_size(table)))
    });
    engine.free_method(prototype, "forEach", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Map, "Map.prototype.forEach")?;
        for_each(engine, table, this, args)
    });

    let iterator_prototype = table_iterator_prototype(engine, "Map Iterator", false);
    engine.realm.map_iterator_prototype = iterator_prototype;

    let entries = engine.free_method(prototype, "entries", 0, |engine, this, _| {
        make_iterator(
            engine,
            this,
            TableKind::Map,
            IterKind::Entry,
            "Map.prototype.entries",
        )
    });
    engine.realm.map_keys = engine.free_method(prototype, "keys", 0, |engine, this, _| {
        make_iterator(
            engine,
            this,
            TableKind::Map,
            IterKind::Key,
            "Map.prototype.keys",
        )
    });
    engine.realm.map_values = engine.free_method(prototype, "values", 0, |engine, this, _| {
        make_iterator(
            engine,
            this,
            TableKind::Map,
            IterKind::Value,
            "Map.prototype.values",
        )
    });
    // `Map.prototype[Symbol.iterator]` is the very same function object as `entries`, which a
    // program can check.
    let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
    engine.define_builtin(prototype, key, Value::object(entries.raw()));
    engine.realm.map_entries = entries;
}

fn set(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.set_prototype = prototype;

    let constructor = engine.make_constructor("Set", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, args| {
        build(engine, this, args, TableKind::Set)
    });
    engine.realm.set_constructor = constructor;
    species(engine, constructor);

    engine.to_string_tag(prototype, "Set");
    engine.realm.set_add = engine.receiver_method(prototype, "add", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.add")?;
        let value = Engine::arg(args, 0);
        engine.table_set(table, value, value)?;
        Ok(this)
    });
    engine.realm.set_has = engine.leaf_method(prototype, "has", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.has")?;
        Ok(Value::bool(engine.table_has(table, Engine::arg(args, 0))))
    });
    engine.realm.set_delete =
        engine.receiver_method(prototype, "delete", 1, |engine, this, args| {
            let table = engine.this_table(this, TableKind::Set, "Set.prototype.delete")?;
            Ok(Value::bool(
                engine.table_delete(table, Engine::arg(args, 0)),
            ))
        });
    engine.receiver_method(prototype, "clear", 0, |engine, this, _| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.clear")?;
        engine.table_clear(table);
        Ok(Value::UNDEFINED)
    });
    engine.realm.set_size = engine.getter(prototype, "size", |engine, this, _| {
        let table = engine.this_table(this, TableKind::Set, "get Set.prototype.size")?;
        Ok(Value::from(engine.table_size(table)))
    });
    engine.free_method(prototype, "forEach", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.forEach")?;
        for_each(engine, table, this, args)
    });

    set_operations(engine, prototype);

    let iterator_prototype = table_iterator_prototype(engine, "Set Iterator", true);
    engine.realm.set_iterator_prototype = iterator_prototype;

    engine.realm.set_entries = engine.free_method(prototype, "entries", 0, |engine, this, _| {
        make_iterator(
            engine,
            this,
            TableKind::Set,
            IterKind::Entry,
            "Set.prototype.entries",
        )
    });
    let values = engine.free_method(prototype, "values", 0, |engine, this, _| {
        make_iterator(
            engine,
            this,
            TableKind::Set,
            IterKind::Value,
            "Set.prototype.values",
        )
    });
    // A set's `keys` *is* its `values`, and both are its `[Symbol.iterator]`, one function object
    // under three names.
    let value = Value::object(values.raw());
    let keys_key = engine.key("keys");
    engine.define_builtin(prototype, keys_key, value);
    let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
    engine.define_builtin(prototype, key, value);
    engine.realm.set_values = values;
}

/// The seven operations that treat a set as a set rather than as a collection.
///
/// Each takes a set-like, with a numeric `size`, a callable `has` and a callable `keys`. A plain
/// array is not one, and neither is a `Map`.
fn set_operations(engine: &mut Engine, prototype: ObjectId) {
    // The answer is built in a set of its own, so membership is one lookup rather than a search of
    // everything gathered.
    engine.free_method(prototype, "union", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.union")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        // `keys()` before this set is copied, as `GetIteratorFromMethod` comes before the copy, a
        // `keys` that changes this set changes what the union starts from.
        let keys = other.open(engine)?;
        let result = copy_set(engine, table)?;
        keys.each(engine, |engine, value| {
            engine.table_set(result, value, value)?;
            Ok(true)
        })?;
        Ok(Value::object(result.raw()))
    });
    engine.free_method(prototype, "intersection", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.intersection")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        let result = engine.new_collection(engine.realm.set_prototype, TableKind::Set);
        engine.root_object(result);
        // Whichever side is smaller is the one that is walked, and that decides whether `has` is
        // called at all, which a set-like object can see.
        if f64::from(engine.table_size(table)) <= other.size {
            // This set as it stands rather than a copy, `has` is a program, and an element it
            // deletes and adds again is met again at the end, as the specification's note says.
            let walk = walker(engine, table);
            while let Some((key, _)) = engine.table_iterator_step(walk) {
                engine.count_step()?;
                // Held across `has`, which may take it out of the set it was the only holder in.
                engine.root(key);
                if other.has(engine, key)? {
                    engine.table_set(result, key, key)?;
                }
            }
        } else {
            // Ordered as the side that was walked, which here is `other`.
            other.open(engine)?.each(engine, |engine, value| {
                if engine.table_has(table, value) {
                    engine.table_set(result, value, value)?;
                }
                Ok(true)
            })?;
        }
        Ok(Value::object(result.raw()))
    });
    engine.free_method(prototype, "difference", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.difference")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        // Here the copy comes first, and only then is the smaller side walked.
        let result = copy_set(engine, table)?;
        if f64::from(engine.table_size(table)) <= other.size {
            let mine: Vec<Value> = engine
                .table_entries(table)
                .into_iter()
                .map(|(key, _)| key)
                .collect();
            engine.root_all(&mine);
            for key in mine {
                engine.count_step()?;
                if other.has(engine, key)? {
                    engine.table_delete(result, key);
                }
            }
        } else {
            other.open(engine)?.each(engine, |engine, value| {
                engine.table_delete(result, value);
                Ok(true)
            })?;
        }
        Ok(Value::object(result.raw()))
    });
    engine.free_method(prototype, "symmetricDifference", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.symmetricDifference")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        // Always the other side's iterator, whatever the sizes, `has` is never called. Opened
        // before this set is copied, as `union`'s is.
        let keys = other.open(engine)?;
        let result = copy_set(engine, table)?;
        keys.each(engine, |engine, value| {
            // Whether this set has it is asked of the set as it is now, which the iterator's
            // program may have changed.
            if engine.table_has(table, value) {
                engine.table_delete(result, value);
            } else if !engine.table_has(result, value) {
                engine.table_set(result, value, value)?;
            }
            Ok(true)
        })?;
        Ok(Value::object(result.raw()))
    });
    engine.free_method(prototype, "isSubsetOf", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.isSubsetOf")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        if f64::from(engine.table_size(table)) > other.size {
            return Ok(Value::FALSE);
        }
        // Walked as it stands rather than over a copy, `has` is a program, and one that deletes an
        // element this walk has not reached yet must not be asked about it.
        let walk = walker(engine, table);
        while let Some((key, _)) = engine.table_iterator_step(walk) {
            engine.count_step()?;
            if !other.has(engine, key)? {
                return Ok(Value::FALSE);
            }
        }
        Ok(Value::TRUE)
    });
    engine.free_method(prototype, "isSupersetOf", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.isSupersetOf")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        if f64::from(engine.table_size(table)) < other.size {
            return Ok(Value::FALSE);
        }
        let mut answer = true;
        other.walk(engine, |engine, value| {
            if !engine.table_has(table, value) {
                answer = false;
                // Stopping early owes the iterator a `return()`, which is what `walk` does with a
                // `false`.
                return Ok(false);
            }
            Ok(true)
        })?;
        Ok(Value::bool(answer))
    });
    engine.free_method(prototype, "isDisjointFrom", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::Set, "Set.prototype.isDisjointFrom")?;
        let other = set_like(engine, Engine::arg(args, 0))?;
        // Walk whichever side is smaller, the answer is the same and the work is not.
        if f64::from(engine.table_size(table)) <= other.size {
            let walk = walker(engine, table);
            while let Some((key, _)) = engine.table_iterator_step(walk) {
                engine.count_step()?;
                if other.has(engine, key)? {
                    return Ok(Value::FALSE);
                }
            }
            return Ok(Value::TRUE);
        }
        let mut answer = true;
        other.walk(engine, |engine, value| {
            if engine.table_has(table, value) {
                answer = false;
                return Ok(false);
            }
            Ok(true)
        })?;
        Ok(Value::bool(answer))
    });
}

/// A fresh `Set` holding `table`'s values in order, held by the native.
fn copy_set(engine: &mut Engine, table: ObjectId) -> JsResult<ObjectId> {
    let object = engine.new_collection(engine.realm.set_prototype, TableKind::Set);
    engine.root_object(object);
    for (key, _) in engine.table_entries(table) {
        engine.table_set(object, key, key)?;
    }
    Ok(object)
}

/// The three things a set operation needs from its argument.
struct SetLike {
    /// How many elements it says it has.
    size: f64,
    has: Value,
    keys: Value,
    /// The argument itself, which the two methods are called on.
    receiver: Value,
}

impl SetLike {
    /// Whether it contains a value, asked rather than searched for.
    fn has(&self, engine: &mut Engine, value: Value) -> JsResult<bool> {
        let answer = engine.call(self.has, self.receiver, &[value])?;
        Ok(engine.to_boolean(answer))
    }

    /// Walks its `keys()` one at a time, stopping when the callback says to.
    fn walk(
        &self,
        engine: &mut Engine,
        each: impl FnMut(&mut Engine, Value) -> JsResult<bool>,
    ) -> JsResult<()> {
        self.open(engine)?.each(engine, each)
    }

    /// Calls its `keys()` and reads the iterator's `next`, `GetIteratorFromMethod`.
    ///
    /// Some operations do this first, some after copying the receiver.
    fn open(&self, engine: &mut Engine) -> JsResult<Keys> {
        let iterator = engine.call(self.keys, self.receiver, &[])?;
        if !iterator.is_object() {
            return engine.throw_type_error(Message::KeysMethodInvalid, &[]);
        }
        engine.root(iterator);
        let object = ObjectId::from_raw(iterator.as_handle());
        let next_key = engine.realm.keys.next;
        let next = engine.get(object, next_key)?;
        engine.root(next);
        // The property is named rather than its value, `string "next" is not a function`.
        if !engine.is_callable(next) {
            return Err(not_a_method(engine, "next"));
        }
        Ok(Keys { iterator, next })
    }
}

/// A set-like's `keys()` iterator and its `next`, both held for the rest of the native.
struct Keys {
    iterator: Value,
    next: Value,
}

impl Keys {
    /// Steps the iterator one value at a time, stopping when the callback says to.
    ///
    /// Not drained first, since the callback can throw and a set-like's iterator may be infinite.
    fn each(
        &self,
        engine: &mut Engine,
        mut each: impl FnMut(&mut Engine, Value) -> JsResult<bool>,
    ) -> JsResult<()> {
        let (iterator, next) = (self.iterator, self.next);
        // The step's result, read twice more through getters the program wrote, one slot, taken
        // over by each step, so a long walk holds one result and not all of them.
        let result_held = engine.root(Value::UNDEFINED);
        loop {
            engine.count_step()?;
            let result = engine.call(next, iterator, &[])?;
            engine.replace_root(result_held, result);
            if !result.is_object() {
                let shown = engine.describe(result);
                return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
            }
            let record = ObjectId::from_raw(result.as_handle());
            let done_key = engine.realm.keys.done;
            let done = engine.get(record, done_key)?;
            if engine.to_boolean(done) {
                return Ok(());
            }
            let value_key = engine.realm.keys.value;
            let mut value = engine.get(record, value_key)?;
            if value.is_number() && value.as_number() == 0.0 {
                value = Value::int(0);
            }
            match each(engine, value) {
                Ok(true) => {}
                Ok(false) => {
                    engine.close_iterator(iterator)?;
                    return Ok(());
                }
                Err(error) => {
                    engine.root(error);
                    engine.close_iterator_quietly(iterator);
                    return Err(error);
                }
            }
        }
    }
}

/// A set-like's method that is no function, refused.
///
/// By the property's name, as `string "has" is not a function`.
fn not_a_method(engine: &mut Engine, name: &str) -> Value {
    let name = engine.string_value(name);
    super::array::callback_not_callable(engine, name)
}

/// `GetSetRecord`, reads the three properties, in order, and checks each one.
///
/// # Errors
/// A `TypeError` for anything that is not set-like, naming the method running, and a `RangeError`
/// for a `NaN` size.
fn set_like(engine: &mut Engine, value: Value) -> JsResult<SetLike> {
    if !value.is_object() {
        let method = format!(
            "Set.prototype.{}",
            engine.name_of_function(engine.running_native)
        );
        return engine.throw_type_error(Message::ArgumentIsNonObject, &[&method]);
    }
    let object = ObjectId::from_raw(value.as_handle());
    // The order and kind of each complaint are observable, `size` read first, `NaN` a `TypeError`
    // and a negative one a `RangeError`.
    let size_key = engine.key("size");
    let raw_size = engine.get(object, size_key)?;
    engine.root(raw_size);
    let size = engine.to_number(raw_size)?;
    if size.is_nan() {
        return engine.throw_type_error(Message::SizeIsNaN, &[]);
    }
    let size = size.trunc();
    if size < 0.0 {
        let shown = crate::numeric::to_string(size);
        return engine.throw_range_error(Message::InvalidSizeValue, &[&shown]);
    }
    // `has` and `keys` were read off the argument, and the argument is free to drop them the
    // moment it is asked for the first element. Held here, they last as long as the operation.
    let has_key = engine.key("has");
    let has = engine.get(object, has_key)?;
    engine.root(has);
    if !engine.is_callable(has) {
        return Err(not_a_method(engine, "has"));
    }
    let keys_key = engine.key("keys");
    let keys = engine.get(object, keys_key)?;
    engine.root(keys);
    if !engine.is_callable(keys) {
        return Err(not_a_method(engine, "keys"));
    }
    Ok(SetLike {
        size,
        has,
        keys,
        receiver: value,
    })
}

fn weak(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.weak_map_prototype = prototype;
    let constructor = engine.make_constructor("WeakMap", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, args| {
        build(engine, this, args, TableKind::WeakMap)
    });
    engine.realm.weak_map_constructor = constructor;
    engine.to_string_tag(prototype, "WeakMap");
    engine.realm.weak_map_get = engine.leaf_method(prototype, "get", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakMap, "WeakMap.prototype.get")?;
        let key = Engine::arg(args, 0);
        if !can_be_weak_key(engine, key) {
            return Ok(Value::UNDEFINED);
        }
        Ok(engine.table_get(table, key))
    });
    engine.receiver_method(prototype, "getOrInsert", 2, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakMap, "WeakMap.prototype.getOrInsert")?;
        let key = Engine::arg(args, 0);
        if !can_be_weak_key(engine, key) {
            return engine.throw_type_error(Message::InvalidWeakMapKey, &[]);
        }
        if engine.table_has(table, key) {
            return Ok(engine.table_get(table, key));
        }
        let value = Engine::arg(args, 1);
        engine.table_set(table, key, value)?;
        Ok(value)
    });
    engine.receiver_method(prototype, "getOrInsertComputed", 2, |engine, this, args| {
        let table = engine.this_table(
            this,
            TableKind::WeakMap,
            "WeakMap.prototype.getOrInsertComputed",
        )?;
        let key = Engine::arg(args, 0);
        let callback = Engine::arg(args, 1);
        if !can_be_weak_key(engine, key) {
            return engine.throw_type_error(Message::InvalidWeakMapKey, &[]);
        }
        if !engine.is_callable(callback) {
            return Err(super::array::callback_not_callable(engine, callback));
        }
        if engine.table_has(table, key) {
            return Ok(engine.table_get(table, key));
        }
        let value = engine.call(callback, Value::UNDEFINED, &[key])?;
        engine.table_set(table, key, value)?;
        Ok(value)
    });
    engine.realm.weak_map_set =
        engine.receiver_method(prototype, "set", 2, |engine, this, args| {
            let table = engine.this_table(this, TableKind::WeakMap, "WeakMap.prototype.set")?;
            let key = Engine::arg(args, 0);
            if !can_be_weak_key(engine, key) {
                return engine.throw_type_error(Message::InvalidWeakMapKey, &[]);
            }
            engine.table_set(table, key, Engine::arg(args, 1))?;
            Ok(this)
        });
    engine.realm.weak_map_has = engine.leaf_method(prototype, "has", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakMap, "WeakMap.prototype.has")?;
        let key = Engine::arg(args, 0);
        Ok(Value::bool(
            can_be_weak_key(engine, key) && engine.table_has(table, key),
        ))
    });
    engine.receiver_method(prototype, "delete", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakMap, "WeakMap.prototype.delete")?;
        let key = Engine::arg(args, 0);
        Ok(Value::bool(
            can_be_weak_key(engine, key) && engine.table_delete(table, key),
        ))
    });

    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.weak_set_prototype = prototype;
    let constructor = engine.make_constructor("WeakSet", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, args| {
        build(engine, this, args, TableKind::WeakSet)
    });
    engine.realm.weak_set_constructor = constructor;
    engine.to_string_tag(prototype, "WeakSet");
    engine.realm.weak_set_add =
        engine.receiver_method(prototype, "add", 1, |engine, this, args| {
            let table = engine.this_table(this, TableKind::WeakSet, "WeakSet.prototype.add")?;
            let key = Engine::arg(args, 0);
            if !can_be_weak_key(engine, key) {
                return engine.throw_type_error(Message::InvalidWeakSetValue, &[]);
            }
            engine.table_set(table, key, key)?;
            Ok(this)
        });
    engine.realm.weak_set_has = engine.leaf_method(prototype, "has", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakSet, "WeakSet.prototype.has")?;
        let key = Engine::arg(args, 0);
        Ok(Value::bool(
            can_be_weak_key(engine, key) && engine.table_has(table, key),
        ))
    });
    engine.receiver_method(prototype, "delete", 1, |engine, this, args| {
        let table = engine.this_table(this, TableKind::WeakSet, "WeakSet.prototype.delete")?;
        let key = Engine::arg(args, 0);
        Ok(Value::bool(
            can_be_weak_key(engine, key) && engine.table_delete(table, key),
        ))
    });
}

/// What may be held weakly, an object, or a symbol not in the registry.
///
/// A registered symbol lives forever, so a weak reference to one could never be collected.
pub(crate) fn can_be_weak_key(engine: &Engine, value: Value) -> bool {
    if value.is_object() {
        return true;
    }
    if value.is_symbol() {
        let id = crate::heap::object::SymbolId::from_raw(value.as_handle());
        return !engine.symbols.get(id).registered;
    }
    false
}

// The parts all four share

/// The body of every collection constructor, build the table, then drain the iterable.
pub(crate) fn build(engine: &mut Engine, this: Value, args: &[Value], kind: TableKind) -> JsResult {
    let object = engine.this_object(this, "a collection constructor")?;
    engine.make_collection(object, kind);

    let iterable = Engine::arg(args, 0);
    if iterable.is_nullish() {
        return Ok(this);
    }
    // The `add`/`set` that is called is the one on the object, which a subclass may have replaced,
    // and it is looked up once, before the walk, exactly as the specification says.
    let pairs = matches!(kind, TableKind::Map | TableKind::WeakMap);
    let adder_key = if pairs {
        engine.realm.keys.set
    } else {
        engine.realm.keys.add
    };
    let adder = engine.get(object, adder_key)?;
    // The value, the method's name and the collection.
    if !engine.is_callable(adder) {
        let (shown, name, holder) = (
            engine.describe(adder),
            if pairs { "set" } else { "add" },
            engine.describe(this),
        );
        return engine.throw_type_error(Message::PropertyNotFunction, &[&shown, name, &holder]);
    }
    // Where the adder is the realm's own, the table is written directly, a collection's `add` and
    // `set` run no program, so calling it as a function is the whole native path for a write.
    let intrinsic = if pairs {
        engine.realm.map_set
    } else {
        engine.realm.set_add
    };
    let table = (adder.is_object() && intrinsic.is_some() && adder.as_handle() == intrinsic.raw())
        .then(|| {
            engine
                .this_table(this, kind, "a collection constructor")
                .ok()
        })
        .flatten();
    // A plain array whose iteration is the realm's is walked as it stands, since the writes run no
    // program to change it.
    if let Some(table) = table
        && iterable.is_object()
        && let Some(written) = add_array(
            engine,
            table,
            ObjectId::from_raw(iterable.as_handle()),
            pairs,
        )
    {
        return written.map(|()| this);
    }
    // One item at a time, so an entry whose `0` throws stops there with the iterator closed and
    // everything before it added.
    let (iterator, next) = engine.open_iterator_rooted(iterable)?;
    // The iterator is new, `next` and `adder` were read off objects, and all three are used on
    // every turn of a loop that is nothing but calls into JavaScript.
    engine.root(iterator);
    engine.root(next);
    engine.root(adder);
    // One slot for the step's result, taken over by each step, `new Set(iterable)` over a million
    // items held a million result objects until the constructor returned.
    let result_held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        let item = if let Some(step) = engine.step_realm_iterator(iterator, next) {
            // An iterator the realm made, stepped by the realm's `next`, no `{value, done}`.
            let Some(item) = step? else { return Ok(this) };
            engine.replace_root(result_held, item);
            item
        } else {
            let result = engine.call(next, iterator, &[])?;
            engine.replace_root(result_held, result);
            if !result.is_object() {
                let shown = engine.describe(result);
                return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
            }
            let record = ObjectId::from_raw(result.as_handle());
            let done_key = engine.realm.keys.done;
            let done = engine.get(record, done_key)?;
            if engine.to_boolean(done) {
                return Ok(this);
            }
            let value_key = engine.realm.keys.value;
            engine.get(record, value_key)?
        };

        let outcome = add_one(engine, this, adder, table, item, pairs);
        if let Err(error) = outcome {
            // From here the iterator is closed for every error, its own dropped, and the error is
            // held while a program's `return` runs.
            engine.root(error);
            engine.close_iterator_quietly(iterator);
            return Err(error);
        }
    }
}

/// A plain array iterated the realm's way, written to `table`.
///
/// Each element as key and value for a set, each entry's first two for a map. `None`, writing
/// nothing, for anything else.
fn add_array(
    engine: &mut Engine,
    table: ObjectId,
    array: ObjectId,
    pairs: bool,
) -> Option<JsResult<()>> {
    let length = engine.iterated_run(array)?.count();
    // A hole reads as `undefined`, as `iterated_run` says it does where holes are allowed at all.
    let item = |engine: &Engine, index: usize| {
        let element = engine
            .dense_element(array, index as u64)
            .unwrap_or(Value::UNDEFINED);
        if !pairs {
            return Some((element, element));
        }
        let entry = element.as_object()?;
        Some((
            engine.dense_element(entry, 0)?,
            engine.dense_element(entry, 1)?,
        ))
    };
    if pairs && !(0..length).all(|index| item(engine, index).is_some()) {
        return None;
    }
    for index in 0..length {
        // Checked above. And were it not, the general walk writing the same entries again is no
        // change.
        let (key, value) = item(engine, index)?;
        if let Err(error) = engine.table_set(table, key, value) {
            return Some(Err(error));
        }
    }
    Some(Ok(()))
}

/// One entry of an iterable turned into a collection, through `adder`.
///
/// Or written straight to `table` where the adder is the realm's.
fn add_one(
    engine: &mut Engine,
    this: Value,
    adder: Value,
    table: Option<ObjectId>,
    item: Value,
    pairs: bool,
) -> JsResult<()> {
    if !pairs {
        return match table {
            Some(table) => engine.table_set(table, item, item),
            None => engine.call(adder, this, &[item]).map(drop),
        };
    }
    if !item.is_object() {
        let shown = engine.describe(item);
        return engine.throw_type_error(Message::IteratorValueNotAnObject, &[&shown]);
    }
    let entry = ObjectId::from_raw(item.as_handle());
    // The entry, a getter's answer, and its key are held by nothing else while the value's getter
    // runs, which may collect.
    let guard = engine.root(item);
    let added = (|engine: &mut Engine| {
        let key = engine.get(entry, crate::heap::object::PropertyKey::Index(0))?;
        engine.root(key);
        let value = engine.get(entry, crate::heap::object::PropertyKey::Index(1))?;
        engine.root(value);
        match table {
            Some(table) => engine.table_set(table, key, value),
            None => engine.call(adder, this, &[key, value]).map(drop),
        }
    })(engine);
    engine.unroot(guard);
    added
}

/// `forEach`, walking the table as it stands at every step.
///
/// So an entry added during the walk is still visited.
fn for_each(engine: &mut Engine, table: ObjectId, this: Value, args: &[Value]) -> JsResult {
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        return Err(super::array::callback_not_callable(engine, callback));
    }
    // Nothing to call, so nothing that could add an entry while the walk runs.
    if engine.table_size(table) == 0 {
        return Ok(Value::UNDEFINED);
    }
    let this_arg = Engine::arg(args, 1);
    let walk = walker(engine, table);
    let callback = engine.prepare_callback(callback);
    while let Some((key, value)) = engine.table_iterator_step(walk) {
        engine.count_step()?;
        engine.call_prepared_callback(&callback, this_arg, &[value, key, this])?;
    }
    Ok(Value::UNDEFINED)
}

/// A walk over a collection that calls out between steps, by the engine's own iterator.
///
/// `forEach` and the set operations, the iterator held while the native runs.
fn walker(engine: &mut Engine, collection: ObjectId) -> ObjectId {
    let prototype = engine.realm.object_prototype;
    let walk = engine.new_table_iterator(prototype, collection, IterKind::Entry);
    engine.root(Value::object(walk.raw()));
    walk
}

/// `Symbol.species`, which every collection constructor answers with itself.
fn species(engine: &mut Engine, constructor: ObjectId) {
    engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
}

/// The prototype a table iterator inherits, a map's or, with `set`, a set's.
fn table_iterator_prototype(engine: &mut Engine, tag: &str, set: bool) -> ObjectId {
    let prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.to_string_tag(prototype, tag);
    let next = if set {
        |engine: &mut Engine, this: Value, _: &[Value]| step(engine, this, true)
    } else {
        |engine: &mut Engine, this: Value, _: &[Value]| step(engine, this, false)
    };
    let next = engine.receiver_method(prototype, "next", 0, next);
    if set {
        engine.realm.set_iterator_next = next;
    } else {
        engine.realm.map_iterator_next = next;
    }
    prototype
}

/// `%MapIteratorPrototype%.next` and `%SetIteratorPrototype%.next`.
fn step(engine: &mut Engine, this: Value, set: bool) -> JsResult {
    let (iterator, kind) = engine.this_iterator(this, set, "next")?;
    match engine.table_iterator_item(iterator, kind) {
        Some(item) => Ok(engine.iter_result(item, false)),
        None => Ok(engine.iter_result(Value::UNDEFINED, true)),
    }
}

/// Builds an iterator over the receiver's table.
pub(crate) fn make_iterator(
    engine: &mut Engine,
    this: Value,
    of: TableKind,
    kind: IterKind,
    what: &str,
) -> JsResult {
    let table = engine.this_table(this, of, what)?;
    let prototype = match of {
        TableKind::Set => engine.realm.set_iterator_prototype,
        _ => engine.realm.map_iterator_prototype,
    };
    let iterator = engine.new_table_iterator(prototype, table, kind);
    Ok(Value::object(iterator.raw()))
}
