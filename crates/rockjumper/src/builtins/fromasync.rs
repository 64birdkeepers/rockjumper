// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Array.fromAsync`.
//!
//! A native cannot wait, so the loop is turned inside out. Each step does what it can, arranges the
//! next as a reaction on what it awaits, and returns, its locals kept in slots on the object the
//! steps share. An iterable and an array-like share every step but the one fetching the next value.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::message::Message;
use crate::realm::WellKnown;
use crate::value::Value;

/// Installs `Array.fromAsync` on the `Array` constructor.
pub(super) fn install(engine: &mut Engine, constructor: ObjectId) {
    engine.method(constructor, "fromAsync", 1, |engine, this, args| {
        let promise = crate::builtins::new_promise_for_host(engine);
        let answer = Value::object(promise.raw());
        engine.root(answer);
        match begin(engine, this, args, promise) {
            Ok(()) => {}
            Err(error) => crate::builtins::reject_host_promise(engine, promise, error),
        }
        Ok(answer)
    });
}

/// `GetMethod` for `Symbol.asyncIterator` and `Symbol.iterator`.
///
/// A non-function is refused for `Array.fromAsync`.
fn method_of(engine: &mut Engine, items: Value, key: PropertyKey, refusal: Message) -> JsResult {
    let found = engine.get_on_value(items, key)?;
    if found.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !engine.is_callable(found) {
        return engine.throw_type_error(refusal, &["Array.fromAsync"]);
    }
    Ok(found)
}

/// Everything that happens before the first `await`.
fn begin(engine: &mut Engine, this: Value, args: &[Value], promise: ObjectId) -> JsResult<()> {
    let items = Engine::arg(args, 0);
    let mapfn = Engine::arg(args, 1);
    let context = Engine::arg(args, 2);
    if !mapfn.is_undefined() && !engine.is_callable(mapfn) {
        let shown = engine.describe(mapfn);
        return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
    }
    let state = engine.new_object(ObjectId::NONE);
    // Everything this walk needs hangs off `state`, and nothing else refers to it until a helper
    // function has been built and given it.
    engine.root_object(state);
    for (name, value) in [
        ("mapfn", mapfn),
        ("thisArg", context),
        ("promise", Value::object(promise.raw())),
    ] {
        engine.set_internal_slot(state, name, value);
    }
    engine.set_internal_slot(state, "k", Value::int(0));

    // An async iterator, a wrapped sync one, or an array-like, everything held from here, as every
    // line allocates and a Rust local is no root.
    let async_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::AsyncIterator));
    let using_async = method_of(
        engine,
        items,
        async_key,
        Message::FirstArgumentAsyncIteratorSymbolNonCallable,
    )?;
    engine.root(using_async);
    let using_sync = if using_async.is_undefined() {
        let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
        method_of(
            engine,
            items,
            key,
            Message::FirstArgumentIteratorSymbolNonCallable,
        )?
    } else {
        Value::UNDEFINED
    };
    engine.root(using_sync);

    if using_async.is_undefined() && using_sync.is_undefined() {
        let array_like = engine.to_object(items)?;
        engine.root_object(array_like);
        let length = engine.length_of(array_like)?;
        let made = build_result(engine, this, Some(length))?;
        engine.root(made);
        engine.set_internal_slot(state, "array", made);
        engine.set_internal_slot(state, "arrayLike", Value::object(array_like.raw()));
        engine.set_internal_slot(state, "length", Value::number(length as f64));
        return step(engine, state);
    }

    let made = build_result(engine, this, None)?;
    engine.root(made);
    engine.set_internal_slot(state, "array", made);
    let (iterator, next) = if using_async.is_undefined() {
        // `CreateAsyncFromSyncIterator`, which is what makes a plain array work here.
        let iterator = engine.call(using_sync, items, &[])?;
        if !iterator.is_object() {
            return engine.throw_type_error(Message::SymbolIteratorInvalid, &[]);
        }
        engine.root(iterator);
        let key = engine.key("next");
        let inner = engine.get_on_value(iterator, key)?;
        engine.root(inner);
        engine.wrap_sync_iterator(iterator, inner)?
    } else {
        let iterator = engine.call(using_async, items, &[])?;
        if !iterator.is_object() {
            return engine.throw_type_error(Message::SymbolAsyncIteratorInvalid, &[]);
        }
        engine.root(iterator);
        let key = engine.key("next");
        let next = engine.get_on_value(iterator, key)?;
        (iterator, next)
    };
    engine.root(iterator);
    engine.root(next);
    engine.set_internal_slot(state, "iterator", iterator);
    engine.set_internal_slot(state, "next", next);
    step(engine, state)
}

/// The array the result goes into, a constructing `this`, else an ordinary array.
fn build_result(engine: &mut Engine, this: Value, length: Option<u64>) -> JsResult {
    if engine.is_constructor(this) {
        let args: Vec<Value> = length.map_or_default(|len| vec![Value::from(len)]);
        return engine.construct(this, &args, this);
    }
    let array = match length {
        // `ArrayCreate` refuses a length an array cannot have, before anything is read.
        Some(len) if len > u64::from(u32::MAX) => {
            let error = engine.new_range_error(Message::InvalidArrayLength, &[]);
            return Err(error);
        }
        Some(len) => engine.new_array_of_length(len as u32),
        None => engine.new_array_of_length(0),
    };
    Ok(Value::object(array.raw()))
}

/// One turn, fetch the next value, or finish.
fn step(engine: &mut Engine, state: ObjectId) -> JsResult<()> {
    let held = Value::object(state.raw());
    let iterator = engine.slot_of_running_object(state, "iterator")?;
    if iterator.is_empty() || iterator.is_undefined() {
        return array_like_step(engine, state);
    }
    let next = engine.slot_of_running_object(state, "next")?;
    let result = engine.call(next, iterator, &[])?;
    // What `next` gave back is awaited before it is looked inside.
    wait_for(engine, result, held, Stage::Stepped)
}

/// The array-like source's version of a step, read the index, then wait for it.
fn array_like_step(engine: &mut Engine, state: ObjectId) -> JsResult<()> {
    let held = Value::object(state.raw());
    let at = engine
        .slot_of_running_object(state, "k")?
        .to_number()
        .unwrap_or(0.0) as u64;
    let length = engine
        .slot_of_running_object(state, "length")?
        .to_number()
        .unwrap_or(0.0) as u64;
    if at >= length {
        return finish(engine, state, length);
    }
    let array_like = engine.slot_of_running_object(state, "arrayLike")?;
    let key = engine.index_key(at);
    let value = engine.get_on_value(array_like, key)?;
    wait_for(engine, value, held, Stage::Read)
}

/// Where a value that is being waited for came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// An iterator's `{ value, done }`.
    Stepped,
    /// An array-like's element.
    Read,
    /// What the mapper gave back.
    Mapped,
}

impl Stage {
    const fn code(self) -> i32 {
        match self {
            Self::Stepped => 0,
            Self::Read => 1,
            Self::Mapped => 2,
        }
    }

    const fn of(code: i32) -> Self {
        match code {
            0 => Self::Stepped,
            1 => Self::Read,
            _ => Self::Mapped,
        }
    }
}

/// Waits for a value and comes back at the given stage.
fn wait_for(engine: &mut Engine, value: Value, state: Value, stage: Stage) -> JsResult<()> {
    let promise = crate::builtins::promise_resolve(engine, value)?;
    if !promise.is_object() {
        return Ok(());
    }
    engine.root(promise);
    let ok = engine.make_native("", 1, |engine, _, args| {
        let state = engine.slot_of_running("state")?;
        let stage = engine.slot_of_running("stage")?.to_number().unwrap_or(0.0) as i32;
        let object = ObjectId::from_raw(state.as_handle());
        let given = Engine::arg(args, 0);
        engine.root(given);
        if let Err(error) = resume(engine, object, Stage::of(stage), given) {
            fail(engine, object, error);
        }
        Ok(Value::UNDEFINED)
    });
    let err = engine.make_native("", 1, |engine, _, args| {
        let state = engine.slot_of_running("state")?;
        let stage = engine.slot_of_running("stage")?.to_number().unwrap_or(0.0) as i32;
        let object = ObjectId::from_raw(state.as_handle());
        // A rejecting mapper abandons the source, which is owed a `return()`, but a source whose
        // own `next` rejected has failed and is not closed again.
        if Stage::of(stage) == Stage::Mapped {
            fail(engine, object, Engine::arg(args, 0));
        } else {
            reject(engine, object, Engine::arg(args, 0));
        }
        Ok(Value::UNDEFINED)
    });
    for helper in [ok, err] {
        engine.root_object(helper);
        engine.set_internal_slot(helper, "state", state);
        engine.set_internal_slot(helper, "stage", Value::int(stage.code()));
    }
    let target = ObjectId::from_raw(promise.as_handle());
    let (on_ok, on_err) = (Value::object(ok.raw()), Value::object(err.raw()));
    crate::builtins::host_then(engine, target, on_ok, on_err);
    Ok(())
}

/// Carries on after a wait.
fn resume(engine: &mut Engine, state: ObjectId, stage: Stage, value: Value) -> JsResult<()> {
    match stage {
        Stage::Stepped => {
            if !value.is_object() {
                let shown = engine.describe(value);
                return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
            }
            let result = ObjectId::from_raw(value.as_handle());
            let done_key = engine.realm.keys.done;
            let done = engine.get(result, done_key)?;
            if engine.to_boolean(done) {
                let at = engine
                    .slot_of_running_object(state, "k")?
                    .to_number()
                    .unwrap_or(0.0) as u64;
                return finish(engine, state, at);
            }
            let value_key = engine.realm.keys.value;
            let held = engine.get(result, value_key)?;
            map_or_store(engine, state, held)
        }
        Stage::Read => map_or_store(engine, state, value),
        Stage::Mapped => store(engine, state, value),
    }
}

/// Either hands the value to the mapper, and waits for that too, or stores it.
fn map_or_store(engine: &mut Engine, state: ObjectId, value: Value) -> JsResult<()> {
    let mapfn = engine.slot_of_running_object(state, "mapfn")?;
    if mapfn.is_undefined() {
        return store(engine, state, value);
    }
    let context = engine.slot_of_running_object(state, "thisArg")?;
    let at = engine.slot_of_running_object(state, "k")?;
    let mapped = engine.call(mapfn, context, &[value, at])?;
    wait_for(engine, mapped, Value::object(state.raw()), Stage::Mapped)
}

/// Puts one value in place and goes round again.
fn store(engine: &mut Engine, state: ObjectId, value: Value) -> JsResult<()> {
    let at = engine
        .slot_of_running_object(state, "k")?
        .to_number()
        .unwrap_or(0.0) as u64;
    if at >= 2u64.pow(53) - 1 {
        return Err(engine.error_from(
            crate::realm::NativeError::Type,
            Message::InvalidArrayLength,
            &[],
        ));
    }
    let array = engine.slot_of_running_object(state, "array")?;
    let target = engine.to_object(array)?;
    let key = engine.index_key(at);
    engine.create_data_property_or_throw(target, key, value)?;
    engine.set_internal_slot(state, "k", Value::from(at + 1));
    step(engine, state)
}

/// The source ran out, set the length and hand the array over.
fn finish(engine: &mut Engine, state: ObjectId, length: u64) -> JsResult<()> {
    let array = engine.slot_of_running_object(state, "array")?;
    let target = engine.to_object(array)?;
    let key = engine.length_key();
    let value = Value::from(length);
    engine.set_or_throw(target, key, value)?;
    let promise = engine.slot_of_running_object(state, "promise")?;
    let capability = ObjectId::from_raw(promise.as_handle());
    crate::builtins::resolve_host_promise(engine, capability, array);
    Ok(())
}

/// Something went wrong after the iterator was opened, close it, then reject.
fn fail(engine: &mut Engine, state: ObjectId, error: Value) {
    // The error is held while closing the iterator runs JavaScript, so the rejection does not carry
    // a collected value.
    engine.root(error);
    let iterator = engine
        .slot_of_running_object(state, "iterator")
        .unwrap_or(Value::UNDEFINED);
    if iterator.is_object() {
        let key = engine.key("return");
        // Whatever closing says is dropped, the error that got us here outranks it.
        if let Ok(method) = engine.get_method(iterator, key)
            && !method.is_undefined()
        {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "closing drops what return() says, because the error that closed it outranks it"
            )]
            let _ = engine.call(method, iterator, &[]);
        }
    }
    reject(engine, state, error);
}

/// Hands the failure to whoever is waiting.
fn reject(engine: &mut Engine, state: ObjectId, error: Value) {
    engine.root(error);
    let Ok(promise) = engine.slot_of_running_object(state, "promise") else {
        return;
    };
    if !promise.is_object() {
        return;
    }
    let capability = ObjectId::from_raw(promise.as_handle());
    crate::builtins::reject_host_promise(engine, capability, error);
}
