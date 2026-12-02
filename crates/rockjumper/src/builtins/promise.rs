// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Promise`.
//!
//! A handler never runs during the call that registers it or settles its promise, but from a queue
//! the host drains after the current turn. The `resolve` and `reject` an executor gets keep their
//! promise under a private key no program can see.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::scope::ScopeId;
use crate::heap::shape::Attributes;
use crate::heap::table::{Own, Settled};
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::WellKnown;
use crate::value::Value;

/// Builds `Promise` and its prototype.
pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.promise_prototype = prototype;

    let constructor = engine.make_constructor("Promise", 1, prototype, |engine, _, _| {
        engine.throw_type_error(Message::PromiseNewTargetUndefined, &[])
    });
    engine.set_self_building_construct(constructor, |engine, _, args| {
        // The executor is checked *before* anything is built, `new Promise(1)` is a `TypeError` for
        // the argument and never reads `new.target.prototype`, which a getter there can tell.
        let executor = Engine::arg(args, 0);
        if !engine.is_callable(executor) {
            let shown = engine.describe(executor);
            return engine.throw_type_error(Message::ResolverNotAFunction, &[&shown]);
        }
        let object = engine.new_object(engine.realm.promise_prototype);
        engine.retarget(object)?;
        make_promise(engine, object);
        let (resolve, reject) = resolvers_for(engine, object);
        // The executor is about to run, and everything here was made a line ago and lives in a
        // Rust local. Rooted until this built-in returns, which is what the call boundary does.
        engine.root_object(object);
        engine.root(resolve);
        engine.root(reject);
        // The executor runs now, a throw rejecting through `reject`, a no-op once settled.
        if let Err(error) = engine.call_rejecting(executor, Value::UNDEFINED, &[resolve, reject]) {
            engine.call(reject, Value::UNDEFINED, &[error])?;
        }
        Ok(Value::object(object.raw()))
    });
    engine.realm.promise_constructor = constructor;
    engine.realm.promise_resolving = [
        engine.make_native("", 1, resolving_resolve),
        engine.make_native("", 1, resolving_reject),
    ];
    engine.realm.promise_elements = [
        engine.make_native("", 1, |engine, _, args| combine_step(engine, args, false)),
        engine.make_native("", 1, |engine, _, args| combine_step(engine, args, true)),
    ];
    let species = engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.realm.promise_species = species;
    engine.to_string_tag(prototype, "Promise");

    engine.realm.promise_then = engine.method(prototype, "then", 2, |engine, this, args| {
        let object = require_promise(engine, this, "Promise.prototype.then")?;
        then(engine, object, Engine::arg(args, 0), Engine::arg(args, 1))
    });
    engine.realm.promise_catch = engine.method(prototype, "catch", 1, |engine, this, args| {
        // `this.then(undefined, onRejected)`, taken directly while `then` is the realm's own.
        if this.is_object() && is_promise(engine, this) {
            let object = ObjectId::from_raw(this.as_handle());
            if engine.plain_promise_then(object) {
                return then(engine, object, Value::UNDEFINED, Engine::arg(args, 0));
            }
        }
        // Deliberately through `then` on the object, which a subclass may have replaced.
        let key = engine.realm.keys.then;
        // Reading `then` off `null` is refused naming it.
        if this.is_nullish() {
            let error = engine.load_from_nullish(this, Engine::key_to_value(key));
            return Err(error);
        }
        let object = engine.to_object(this)?;
        let hook = engine.get(object, key)?;
        engine.call(hook, this, &[Value::UNDEFINED, Engine::arg(args, 0)])
    });
    engine.method(prototype, "finally", 1, |engine, this, args| {
        if !this.is_object() {
            return engine
                .throw_type_error(Message::CalledOnNonObject, &["Promise.prototype.finally"]);
        }
        let object = ObjectId::from_raw(this.as_handle());
        let handler = Engine::arg(args, 0);
        // The species is read first and resolves the handler's own result.
        let species = species_of(engine, object)?;
        // It may be a constructor a getter made for this call, and reading `then` runs another.
        engine.root(species);
        let key = engine.realm.keys.then;
        let hook = engine.get(object, key)?;
        if !engine.is_callable(handler) {
            return engine.call(hook, this, &[handler, handler]);
        }
        // Both arms run the handler and wait for its answer before passing the outcome on.
        let on_ok = engine.make_native("", 1, |engine, _, args| finally_step(engine, args, false));
        let on_err = engine.make_native("", 1, |engine, _, args| finally_step(engine, args, true));
        for helper in [on_ok, on_err] {
            engine.set_internal_slot(helper, "handler", handler);
            engine.set_internal_slot(helper, "species", species);
        }
        let (ok, err) = (Value::object(on_ok.raw()), Value::object(on_err.raw()));
        engine.call(hook, this, &[ok, err])
    });

    engine.realm.promise_resolve =
        engine.method(constructor, "resolve", 1, |engine, this, args| {
            if !this.is_object() {
                return engine.throw_type_error(Message::CalledOnNonObject, &["PromiseResolve"]);
            }
            promise_resolve(engine, this, Engine::arg(args, 0))
        });
    engine.method(constructor, "reject", 1, |engine, this, args| {
        // Built by `this`, like every other static here, `P.reject(e)` on a subclass is a `P`.
        let (promise, _, reject) = new_capability(engine, this)?;
        let reason = Engine::arg(args, 0);
        if engine.debug.is_some() && promise.is_object() {
            engine.debug_rejected(ObjectId::from_raw(promise.as_handle()), reason);
        }
        engine.call(reject, Value::UNDEFINED, &[reason])?;
        Ok(promise)
    });
    engine.method(constructor, "try", 1, |engine, this, args| {
        // Whatever the callback does comes back as a promise.
        if !this.is_object() {
            return engine.throw_type_error(Message::CalledOnNonObject, &["Promise.try"]);
        }
        let callback = Engine::arg(args, 0);
        let rest: Vec<Value> = args.iter().skip(1).copied().collect();
        match engine.call_rejecting(callback, Value::UNDEFINED, &rest) {
            Ok(value) => promise_resolve(engine, this, value),
            Err(error) => {
                let (promise, _, reject) = new_capability(engine, this)?;
                engine.call(reject, Value::UNDEFINED, &[error])?;
                Ok(promise)
            }
        }
    });
    engine.method(constructor, "withResolvers", 0, |engine, this, _| {
        let (promise, resolve, reject) = new_capability(engine, this)?;
        let result = engine.new_ordinary_object();
        for (name, value) in [
            ("promise", promise),
            ("resolve", resolve),
            ("reject", reject),
        ] {
            let key = engine.key(name);
            engine.define_own_property(result, key, Property::data(value, Attributes::DEFAULT))?;
        }
        Ok(Value::object(result.raw()))
    });

    combinator(engine, constructor, "all", COMBINE_ALL);
    combinator(engine, constructor, "allSettled", COMBINE_ALL_SETTLED);
    combinator(engine, constructor, "any", COMBINE_ANY);
    combinator(engine, constructor, "race", COMBINE_RACE);
}

/// One arm of `Promise.prototype.finally`, waiting for the handler before passing on.
fn finally_step(engine: &mut Engine, args: &[Value], rejected: bool) -> JsResult {
    let handler = engine.slot_of_running("handler")?;
    let species = engine.slot_of_running("species")?;
    let outcome = Engine::arg(args, 0);
    let result = engine.call(handler, Value::UNDEFINED, &[])?;
    let waited = promise_resolve(engine, species, result)?;
    // A thunk that ignores what it is given and hands back what `finally` was told, either as a
    // value or as a throw.
    let thunk = engine.make_native("", 0, move |engine, _, _| {
        let outcome = engine.slot_of_running("outcome")?;
        if engine.slot_of_running("rejected")? == Value::TRUE {
            Err(outcome)
        } else {
            Ok(outcome)
        }
    });
    // Held while reading `then` runs a getter, which may collect.
    engine.root_object(thunk);
    engine.set_internal_slot(thunk, "outcome", outcome);
    engine.set_internal_slot(thunk, "rejected", Value::bool(rejected));
    let object = engine.to_object(waited)?;
    let key = engine.realm.keys.then;
    let hook = engine.get(object, key)?;
    engine.call(hook, waited, &[Value::object(thunk.raw())])
}

/// Gives an object a promise's state.
fn make_promise(engine: &mut Engine, object: ObjectId) {
    set_words(engine, object, 0, 0);
    // The moment a host records what context is current, so it can put it back when this promise's
    // reactions run. See `crate::host::promise`.
    if engine.on_promise.is_some() {
        engine.promise_event(crate::host::PromiseEvent::Init(object, ObjectId::NONE));
    }
}

// What a promise is, two words in its object (`ObjectData::Promise`)

/// The status in a promise's flags, zero while pending, then one of these.
const STATUS: u32 = 0b11;
const FULFILLED: u32 = 1;
const _: () = assert!(
    FULFILLED == rockjumper_jit::layout::PROMISE_FULFILLED
        && HANDLED == rockjumper_jit::layout::PROMISE_HANDLED,
    "compiled code relies on the contract's `PROMISE_FULFILLED`, `PROMISE_HANDLED`"
);
const REJECTED: u32 = 2;
/// Whether anything has ever asked about it, a `then`, for an unhandled-rejection report.
const HANDLED: u32 = 1 << 2;

/// Values in one `then`'s record in a promise's reaction run, the last its context.
const RECORD: usize = rockjumper_jit::abi::PROMISE_RECORD;

/// Whether a promise with these flags is still pending, its word its reaction run.
#[inline]
#[must_use]
pub(crate) fn pending(flags: u32) -> bool {
    flags & STATUS == 0
}

fn status_of(flags: u32) -> Settled {
    match flags & STATUS {
        FULFILLED => Settled::Fulfilled,
        REJECTED => Settled::Rejected,
        _ => Settled::Pending,
    }
}

/// A promise's flags and `reactions_or_result`, where the object is one.
#[inline]
fn words(engine: &Engine, object: ObjectId) -> Option<(u32, u64)> {
    match *engine.objects.get(object).data() {
        ObjectData::Promise { flags, word } => Some((flags, word)),
        _ => None,
    }
}

/// Writes them through the funnel that remembers an old promise as written.
#[inline]
fn set_words(engine: &mut Engine, object: ObjectId, flags: u32, word: u64) {
    *engine.objects.get_mut(object).data_mut() = ObjectData::Promise { flags, word };
}

/// The values written in a run of reactions, from the first value's address.
///
/// # Safety
/// `word` is the first value of a live run, a pending promise's word that is not zero, read while
/// the promise is reachable.
#[must_use]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) unsafe fn run_values<'a>(word: u64) -> &'a [Value] {
    let first = word as *const Value;
    // SAFETY: the caller's. A run's header, its length in the low half, is the word before it.
    unsafe {
        let header = *first.cast::<u64>().sub(1);
        std::slice::from_raw_parts(first, header as u32 as usize)
    }
}

/// Appends a `then`'s record to a pending promise's run, growing it as arrays grow.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn push_record(
    engine: &mut Engine,
    object: ObjectId,
    flags: u32,
    word: u64,
    record: [Value; RECORD],
) {
    let (length, room) = if word == 0 {
        (0, 0)
    } else {
        // SAFETY: as `records`.
        let header = unsafe { *(word as *const u64).sub(1) };
        (header as u32 as usize, (header >> 32) as usize)
    };
    let first = if length + RECORD <= room {
        word as *mut Value
    } else {
        let room = (room * 2).max(RECORD);
        let fresh = engine
            .runs
            .with(|runs| runs.alloc(length as u64 | (room as u64) << 32))
            .as_ptr();
        // A promise's first reaction has no old run to copy, and a call of the platform's `memcpy`
        // for no bytes was a tenth of what it cost.
        if length != 0 {
            // SAFETY: the old run holds `length` values and the fresh one has room for more.
            // Neither is anything else's.
            unsafe { std::ptr::copy_nonoverlapping(word as *const Value, fresh, length) };
        }
        fresh
    };
    // SAFETY: the run has room for a record past its length, and it belongs to this promise alone.
    // Nothing reads past the length until the header says so.
    unsafe {
        std::ptr::copy_nonoverlapping(record.as_ptr(), first.add(length), RECORD);
        let header = first.cast::<u64>().sub(1);
        *header = (*header & !u64::from(u32::MAX)) | (length + RECORD) as u64;
    }
    set_words(engine, object, flags, first as u64);
}

/// Puts one record's reaction to `outcome` on the queue.
fn queue_record(engine: &mut Engine, record: &[Value; RECORD], value: Value, outcome: Settled) {
    let rejecting = outcome == Settled::Rejected;
    let kinds = record[2].as_int().unwrap_or(0) as u32;
    let (handler, own) = if rejecting {
        (record[1], Own::from_byte((kinds >> 8) as u8))
    } else {
        (record[0], Own::from_byte(kinds as u8))
    };
    let target = if record[5].is_object() {
        ObjectId::from_raw(record[5].as_handle())
    } else {
        ObjectId::NONE
    };
    // What the job needs is five values, and the queue holds them, so no function object is made to
    // carry them as properties and read them back out when it runs. It runs in the context its
    // `then` was made in, as V8 keeps the embedder's data on a reaction.
    engine.push_job_in(
        crate::engine::Job::Reaction {
            handler,
            own,
            resolve: record[3],
            reject: record[4],
            target,
            value,
            rejecting,
        },
        record[6],
    );
}

/// A fresh pending promise, made with its state, which takes no record (`capacity::exactly(0)`).
pub(crate) fn new_promise(engine: &mut Engine) -> ObjectId {
    new_promise_from(engine, ObjectId::NONE)
}

/// [`new_promise`] made by `parent`'s `then`, or by an `await` in the async function of `parent`.
pub(crate) fn new_promise_from(engine: &mut Engine, parent: ObjectId) -> ObjectId {
    let shape = engine.promise_shape();
    let object = engine.alloc_object_with(
        shape,
        rockjumper_jit::layout::Capacity::full(0),
        ObjectData::Promise { flags: 0, word: 0 },
        0,
    );
    // The moment a host records what context is current, see [`make_promise`].
    if engine.on_promise.is_some() {
        engine.promise_event(crate::host::PromiseEvent::Init(object, parent));
    }
    object
}

/// A fresh promise fulfilled with a value, or chained to a thenable.
pub(crate) fn resolved_with(engine: &mut Engine, value: Value) -> Value {
    // A non-object value is made fulfilled in one allocation.
    if !value.is_object() && engine.on_promise.is_none() {
        let shape = engine.promise_shape();
        let made = engine.alloc_object_with(
            shape,
            rockjumper_jit::layout::Capacity::full(0),
            ObjectData::Promise {
                flags: FULFILLED,
                word: value.bits(),
            },
            0,
        );
        return Value::object(made.raw());
    }
    let object = new_promise(engine);
    // Resolving reads `then` off the value, which may be a getter, which may collect.
    engine.root_object(object);
    resolve_promise(engine, object, value);
    Value::object(object.raw())
}

/// `PromiseResolve(C, x)`, `x` itself where it is already one of `C`'s promises.
///
/// It reads `constructor`, which is observable.
///
/// # Errors
/// Whatever reading `constructor` or building a new promise throws.
pub(super) fn promise_resolve(engine: &mut Engine, constructor: Value, value: Value) -> JsResult {
    // The value and promise are rooted, since each step may run a program.
    let intrinsic = constructor == Value::object(engine.realm.promise_constructor.raw());
    // A non-object value is fulfilled at once, before anything is rooted.
    if intrinsic && !value.is_object() {
        let made = resolved_with(engine, value);
        arm_plain(engine);
        return Ok(made);
    }
    // The `constructor` read is unobservable where nothing replaced it.
    if intrinsic
        && value.is_object()
        && is_promise(engine, value)
        && engine.plain_promise_species(ObjectId::from_raw(value.as_handle()))
    {
        return Ok(value);
    }
    engine.root(value);
    engine.root(constructor);
    if is_promise(engine, value) {
        let key = engine.realm.keys.constructor;
        let object = ObjectId::from_raw(value.as_handle());
        let owner = engine.get(object, key)?;
        if owner == constructor {
            return Ok(value);
        }
    }
    // `NewPromiseCapability(%Promise%)` and its resolve is `resolved_with` without the functions.
    if intrinsic {
        return Ok(resolved_with(engine, value));
    }
    let (promise, resolve, _) = new_capability(engine, constructor)?;
    engine.root(promise);
    engine.root(resolve);
    engine.call(resolve, Value::UNDEFINED, &[value])?;
    Ok(promise)
}

/// The same, with `%Promise%`, which is what every `await` in the language uses.
///
/// # Errors
/// As [`promise_resolve`].
pub(crate) fn promise_resolve_intrinsic(engine: &mut Engine, value: Value) -> JsResult {
    let constructor = Value::object(engine.realm.promise_constructor.raw());
    promise_resolve(engine, constructor, value)
}

/// Whether a value is a promise of this engine's making.
pub(crate) fn is_promise(engine: &Engine, value: Value) -> bool {
    value.is_object() && words(engine, ObjectId::from_raw(value.as_handle())).is_some()
}

/// The receiver of a promise method, insisting.
fn require_promise(engine: &mut Engine, this: Value, method: &str) -> JsResult<ObjectId> {
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        if words(engine, object).is_some() {
            return Ok(object);
        }
    }
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

/// Resolves a promise, adopting a thenable's outcome rather than fulfilling with it.
#[inline]
pub(crate) fn resolve_promise(engine: &mut Engine, object: ObjectId, value: Value) {
    // A non-object value fulfills in a few instructions.
    if !value.is_object() {
        fulfil_promise(engine, object, value);
        return;
    }
    resolve_promise_with_object(engine, object, value);
}

/// [`resolve_promise`] for an object, which may be the promise itself or a thenable.
#[inline(never)]
fn resolve_promise_with_object(engine: &mut Engine, object: ObjectId, value: Value) {
    if Value::object(object.raw()) == value {
        let shown = engine.describe(value);
        let error = engine.new_type_error(Message::PromiseCyclic, &[&shown]);
        reject_promise(engine, object, error);
        return;
    }
    let holder = ObjectId::from_raw(value.as_handle());
    // An iterator result the realm made has no `then` while `Object.prototype` has none.
    if engine.plain_iter_result(holder) {
        fulfil_promise(engine, object, value);
        return;
    }
    // A promise the realm made and nobody touched has the built-in `then`, and reading it could run
    // nothing, the answer is known without the walk up the chain.
    if engine.plain_promise_then(holder) {
        let hook = Value::object(engine.realm.promise_then.raw());
        engine.push_job(crate::engine::Job::Adopt {
            promise: object,
            then: hook,
            thenable: value,
        });
        return;
    }
    // An object with no `then` anywhere up its chain fulfills without the read, doxbee's
    // `Promise.resolve(queryish)`, and a handler's answer of a plain record.
    if engine.never_thenable(value) {
        fulfil_promise(engine, object, value);
        return;
    }
    // Both are rooted while reading `then` may run a getter.
    let guard = engine.root_all(&[Value::object(object.raw()), value]);
    let key = engine.realm.keys.then;
    match engine.get(holder, key) {
        // Reading `then` can throw, and that rejects rather than escaping.
        Err(error) => reject_promise(engine, object, error),
        Ok(hook) if !engine.is_callable(hook) => fulfil_promise(engine, object, value),
        // Adopting a thenable is itself a job, `then` must not run during the resolve.
        Ok(hook) => engine.push_job(crate::engine::Job::Adopt {
            promise: object,
            then: hook,
            thenable: value,
        }),
    }
    engine.unroot(guard);
}

/// `PromiseResolveThenableJob`, `promise` taking on `thenable`'s outcome through its `then`.
///
/// An untouched realm promise is taken directly, as `PerformPromiseThen`.
///
/// # Errors
/// Whatever `then` throws where rejecting through the pair throws too, which it cannot.
pub(crate) fn adopt(
    engine: &mut Engine,
    promise: ObjectId,
    then: Value,
    thenable: Value,
) -> JsResult {
    if then == Value::object(engine.realm.promise_then.raw())
        && engine.on_promise.is_none()
        && is_promise(engine, thenable)
        && engine.plain_promise_species(ObjectId::from_raw(thenable.as_handle()))
    {
        let source = ObjectId::from_raw(thenable.as_handle());
        let none = Value::UNDEFINED;
        perform_then_to(engine, source, none, none, none, none, promise);
        return Ok(Value::UNDEFINED);
    }
    let held = engine.root_all(&[Value::object(promise.raw()), then, thenable]);
    let (resolve, reject) = resolvers_for(engine, promise);
    let pair = engine.root_all(&[resolve, reject]);
    // Through `reject`, a no-op once the pair has settled.
    let answer = match engine.call(then, thenable, &[resolve, reject]) {
        Err(error) => engine
            .call(reject, Value::UNDEFINED, &[error])
            .map(|_| Value::UNDEFINED),
        Ok(_) => Ok(Value::UNDEFINED),
    };
    engine.unroot(pair);
    engine.unroot(held);
    answer
}

/// Fulfils a promise with a value that is definitely not a thenable.
#[inline]
fn fulfil_promise(engine: &mut Engine, object: ObjectId, value: Value) {
    settle(engine, object, Settled::Fulfilled, value);
}

pub(crate) fn reject_promise(engine: &mut Engine, object: ObjectId, reason: Value) {
    settle(engine, object, Settled::Rejected, reason);
}

/// The half both settlings share, recording the outcome and queuing the waiters.
#[inline]
fn settle(engine: &mut Engine, object: ObjectId, outcome: Settled, value: Value) {
    let Some((flags, word)) = words(engine, object) else {
        return;
    };
    // Settling twice is not an error. It is ignored, which is what makes a resolve function
    // safe to hand to code that may call it more than once.
    if !pending(flags) {
        return;
    }
    // The reactions are queued from the run before the word becomes the value.
    if word != 0 {
        queue_waiting(engine, word, value, outcome);
    }
    let status = if outcome == Settled::Rejected {
        REJECTED
    } else {
        FULFILLED
    };
    set_words(engine, object, flags | status, value.bits());
    if outcome == Settled::Rejected || engine.hears_settled() {
        settled_tail(engine, object, outcome, flags & HANDLED != 0);
    }
}

/// Puts the reactions a pending promise's run holds on the queue.
#[inline(never)]
fn queue_waiting(engine: &mut Engine, word: u64, value: Value, outcome: Settled) {
    // SAFETY: a pending promise's word that is not zero, read while the promise is held.
    let waiting = unsafe { run_values(word) };
    for record in waiting.as_chunks::<RECORD>().0 {
        queue_record(engine, record, value, outcome);
    }
}

/// What settling tells the engine and host, an unhandled rejection and the hook.
#[cold]
#[inline(never)]
fn settled_tail(engine: &mut Engine, object: ObjectId, outcome: Settled, handled: bool) {
    // A rejection with nothing attached goes on a list and is reported at the end of the turn, not
    // now, `p = Promise.reject(x); p.catch(f)` is ordinary code and the handler has until then.
    if outcome == Settled::Rejected && !handled {
        engine.note_rejection(object);
    }
    engine.promise_event(crate::host::PromiseEvent::Settled(object));
}

/// What a promise was rejected with, if it is rejected and still nothing is listening.
///
/// `None` for a promise that was fulfilled, is still pending, or has since been given a handler,
/// which is how a rejection noted during the turn is dropped rather than reported.
pub(crate) fn unhandled_reason(engine: &Engine, object: ObjectId) -> Option<Value> {
    let (flags, word) = words(engine, object)?;
    (status_of(flags) == Settled::Rejected && flags & HANDLED == 0)
        .then_some(Value::from_bits(word))
}

/// The promise a queued reaction belongs to, the one a host heard of at `Init`.
pub(crate) fn reaction_promise(engine: &Engine, target: ObjectId, resolve: Value) -> ObjectId {
    if !target.is_none() {
        return target;
    }
    if !resolve.is_object() {
        return ObjectId::NONE;
    }
    let held = engine.captured_of(ObjectId::from_raw(resolve.as_handle()), 0);
    if held.is_object() {
        ObjectId::from_raw(held.as_handle())
    } else {
        ObjectId::NONE
    }
}

/// The `resolve` and `reject` pair for a promise.
///
/// Both share one scope, so using one disables the other.
pub(crate) fn resolvers_for(engine: &mut Engine, object: ObjectId) -> (Value, Value) {
    let scope = engine.native_scope(ScopeId::NONE, &[Value::object(object.raw()), Value::FALSE]);
    let [resolve, reject] = engine.realm.promise_resolving;
    let resolve = engine.native_closure(resolve, scope);
    let reject = engine.native_closure(reject, scope);
    (Value::object(resolve.raw()), Value::object(reject.raw()))
}

/// What a promise's `resolve` function does, the promise being the first value it closes over.
fn resolving_resolve(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let target = engine.captured(0);
    if engine.take_already_called()? {
        return Ok(Value::UNDEFINED);
    }
    let scope = engine.running_scope();
    resolve_promise(
        engine,
        ObjectId::from_raw(target.as_handle()),
        Engine::arg(args, 0),
    );
    forget_promise(engine, scope);
    Ok(Value::UNDEFINED)
}

/// Lets go of the promise a resolving pair holds once either has been used.
fn forget_promise(engine: &mut Engine, scope: ScopeId) {
    if scope.is_some() {
        engine.scopes.get_mut(scope).values[0] = Value::UNDEFINED;
    }
}

/// And its `reject` function.
fn resolving_reject(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let target = engine.captured(0);
    if engine.take_already_called()? {
        return Ok(Value::UNDEFINED);
    }
    let scope = engine.running_scope();
    let (promise, reason) = (ObjectId::from_raw(target.as_handle()), Engine::arg(args, 0));
    // A debugger hears of a rejection the program makes, not one a built-in makes for it.
    if engine.debug.is_some() {
        let by_native = engine
            .stacks
            .natives
            .last()
            .is_some_and(|waiting| waiting.below == engine.frames.len());
        if !by_native {
            engine.debug_rejected(promise, reason);
        }
    }
    reject_promise(engine, promise, reason);
    forget_promise(engine, scope);
    Ok(Value::UNDEFINED)
}

/// `NewPromiseCapability`, a promise built by a given constructor, and its two resolvers.
///
/// # Errors
/// A `TypeError` if the constructor is not one, or does not hand back two callables.
pub(super) fn new_capability(
    engine: &mut Engine,
    constructor: Value,
) -> JsResult<(Value, Value, Value)> {
    if !constructor.is_object() {
        let name = engine.name_of_function(engine.running_native);
        let method = if name == "reject" {
            "PromiseReject".to_string()
        } else {
            format!("Promise.{name}")
        };
        return engine.throw_type_error(Message::CalledOnNonObject, &[&method]);
    }
    if !engine.is_constructor(constructor) {
        let shown = engine.describe(constructor);
        return engine.throw_type_error(Message::NotConstructor, &[&shown]);
    }
    // A constructor of an untrusted realm is refused.
    if let Some(made_in) = engine.creation_realm(ObjectId::from_raw(constructor.as_handle()))
        && !engine.same_origin(engine.realm_index as usize, made_in)
    {
        return engine.throw_type_error(Message::NoAccess, &[]);
    }
    // The built-in needs no round trip, and taking it saves a closure and an object per `then`.
    if constructor == Value::object(engine.realm.promise_constructor.raw()) {
        let object = new_promise(engine);
        let (resolve, reject) = resolvers_for(engine, object);
        // The caller holds all three across whatever it does next, and it is inside this same
        // built-in call, so rooting them here covers it too.
        engine.root_object(object);
        engine.root(resolve);
        engine.root(reject);
        return Ok((Value::object(object.raw()), resolve, reject));
    }
    let holder = engine.new_ordinary_object();
    engine.root_object(holder);
    let executor = engine.make_native("", 2, |engine, _, args| {
        let holder = engine.slot_of_running("holder")?;
        let object = ObjectId::from_raw(holder.as_handle());
        // A second call of the executor is an error, either half already filled.
        let resolve_key = engine.internal_key("resolve");
        let reject_key = engine.internal_key("reject");
        if engine.get(object, resolve_key)?.is_undefined()
            && engine.get(object, reject_key)?.is_undefined()
        {
            let property = Property::data(Engine::arg(args, 0), Attributes::NONE);
            engine.define_own_property(object, resolve_key, property)?;
            let property = Property::data(Engine::arg(args, 1), Attributes::NONE);
            engine.define_own_property(object, reject_key, property)?;
            return Ok(Value::UNDEFINED);
        }
        engine.throw_type_error(Message::PromiseExecutorAlreadyInvoked, &[])
    });
    engine.set_internal_slot(executor, "holder", Value::object(holder.raw()));
    let promise = engine.construct(constructor, &[Value::object(executor.raw())], constructor)?;
    // Whatever the constructor built, and the two functions it handed the executor, all three go
    // back to a caller that will hold them across calls of its own.
    engine.root(promise);
    let resolve_key = engine.internal_key("resolve");
    let resolve = engine.get(holder, resolve_key)?;
    engine.root(resolve);
    let reject_key = engine.internal_key("reject");
    let reject = engine.get(holder, reject_key)?;
    engine.root(reject);
    if !engine.is_callable(resolve) || !engine.is_callable(reject) {
        return engine.throw_type_error(Message::PromiseNonCallable, &[]);
    }
    Ok((promise, resolve, reject))
}

/// `SpeciesConstructor`, what a derived promise should be built by.
///
/// # Errors
/// A `TypeError` if `constructor` or its species is neither a constructor nor `undefined`.
fn species_of(engine: &mut Engine, object: ObjectId) -> JsResult<Value> {
    let default = Value::object(engine.realm.promise_constructor.raw());
    // Neither read is observable when nothing has been replaced.
    if engine.plain_promise_species(object) {
        return Ok(default);
    }
    let key = engine.realm.keys.constructor;
    let owner = engine.get(object, key)?;
    if owner.is_undefined() {
        return Ok(default);
    }
    if !owner.is_object() {
        return engine.throw_type_error(Message::ConstructorNotReceiver, &[]);
    }
    let species_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Species));
    let species = engine.get(ObjectId::from_raw(owner.as_handle()), species_key)?;
    if species.is_nullish() {
        return Ok(default);
    }
    if !engine.is_constructor(species) {
        return engine.throw_type_error(Message::SpeciesNotConstructor, &[]);
    }
    Ok(species)
}

/// `then`, register a pair of reactions and hand back the promise they settle.
pub(super) fn then(engine: &mut Engine, object: ObjectId, on_ok: Value, on_err: Value) -> JsResult {
    let species = species_of(engine, object)?;
    // The intrinsic constructor's capability is a promise and two functions that nothing but the
    // reaction can reach. Naming the promise in the reaction is the same behavior without them.
    if species == Value::object(engine.realm.promise_constructor.raw()) {
        return Ok(then_plain(engine, object, on_ok, on_err));
    }
    let (promise, resolve, reject) = new_capability(engine, species)?;
    perform_then(engine, object, on_ok, on_err, resolve, reject);
    Ok(promise)
}

/// [`then`] for a promise of `%Promise%` species, running no program.
fn then_plain(engine: &mut Engine, object: ObjectId, on_ok: Value, on_err: Value) -> Value {
    // The receiver is its parent, as V8's `NewJSPromise(promise)` in `then`.
    let promise = new_promise_from(engine, object);
    perform_then_to(
        engine,
        object,
        on_ok,
        on_err,
        Value::UNDEFINED,
        Value::UNDEFINED,
        promise,
    );
    Value::object(promise.raw())
}

/// `p.then(f, g)` from compiled code ([`RuntimeCall::PromiseThen`]).
///
/// [`RuntimeCall::PromiseThen`]: rockjumper_jit::opt::graph::RuntimeCall::PromiseThen
pub(crate) fn then_from_compiled(
    engine: &mut Engine,
    this: Value,
    on_ok: Value,
    on_err: Value,
) -> JsResult {
    if let Some(derived) = then_plain_from_compiled(engine, this, on_ok, on_err) {
        return Ok(derived);
    }
    let method = Value::object(engine.realm.promise_then.raw());
    engine
        .call_native_from(method, this, &[on_ok, on_err])
        .unwrap_or_else(|| engine.call(method, this, &[on_ok, on_err]))
}

/// The case of [`then_from_compiled`] that runs no program, or `None`.
pub(crate) fn then_plain_from_compiled(
    engine: &mut Engine,
    this: Value,
    on_ok: Value,
    on_err: Value,
) -> Option<Value> {
    if !is_promise(engine, this) {
        return None;
    }
    let object = ObjectId::from_raw(this.as_handle());
    if !engine.plain_promise_species(object) {
        return None;
    }
    if engine.objects.get(object).shape == engine.realm.promise_shape {
        arm_plain(engine);
    }
    Some(then_plain(engine, object, on_ok, on_err))
}

/// Marks the realm's promises plain for compiled code ([`rockjumper_jit::abi::World`]).
pub(crate) fn arm_plain(engine: &mut Engine) {
    use crate::realm::Protected;
    let shape = engine.realm.promise_shape;
    if shape.is_some()
        && engine.on_promise.is_none()
        && engine.untouched(Protected::PromiseConstructor)
        && engine.untouched(Protected::PromiseSpecies)
    {
        let settled = engine.watches.with(|watches| watches.settled());
        engine.jit_promise_plain(shape.raw(), settled);
    }
}

/// What `then` does after its promise, for compiled code that made `derived` itself.
pub(crate) fn perform_then_compiled(
    engine: &mut Engine,
    object: ObjectId,
    on_ok: Value,
    on_err: Value,
    derived: ObjectId,
) {
    perform_then_to(
        engine,
        object,
        on_ok,
        on_err,
        Value::UNDEFINED,
        Value::UNDEFINED,
        derived,
    );
}

/// `p.catch(f)` from compiled code ([`RuntimeCall::PromiseCatch`]).
///
/// [`RuntimeCall::PromiseCatch`]: rockjumper_jit::opt::graph::RuntimeCall::PromiseCatch
pub(crate) fn catch_from_compiled(engine: &mut Engine, this: Value, on_err: Value) -> JsResult {
    if is_promise(engine, this) {
        let object = ObjectId::from_raw(this.as_handle());
        if engine.plain_promise_then(object) && engine.plain_promise_species(object) {
            return Ok(then_plain(engine, object, Value::UNDEFINED, on_err));
        }
    }
    let method = Value::object(engine.realm.promise_catch.raw());
    engine
        .call_native_from(method, this, &[on_err])
        .unwrap_or_else(|| engine.call(method, this, &[on_err]))
}

/// `Promise.resolve(x)` from compiled code ([`RuntimeCall::PromiseResolve`]).
///
/// [`RuntimeCall::PromiseResolve`]: rockjumper_jit::opt::graph::RuntimeCall::PromiseResolve
pub(crate) fn resolve_from_compiled(engine: &mut Engine, this: Value, value: Value) -> JsResult {
    if this == Value::object(engine.realm.promise_constructor.raw()) {
        return promise_resolve(engine, this, value);
    }
    let method = Value::object(engine.realm.promise_resolve.raw());
    engine
        .call_native_from(method, this, &[value])
        .unwrap_or_else(|| engine.call(method, this, &[value]))
}

/// `PerformPromiseThen`, registering two reactions against existing resolvers.
///
/// Unlike [`then`], it makes no promise.
pub(crate) fn perform_then(
    engine: &mut Engine,
    object: ObjectId,
    on_ok: Value,
    on_err: Value,
    resolve: Value,
    reject: Value,
) {
    perform_then_to(
        engine,
        object,
        on_ok,
        on_err,
        resolve,
        reject,
        ObjectId::NONE,
    );
}

/// The same, settling a promise directly rather than through a pair of functions.
pub(crate) fn perform_then_to(
    engine: &mut Engine,
    object: ObjectId,
    on_ok: Value,
    on_err: Value,
    resolve: Value,
    reject: Value,
    target: ObjectId,
) {
    perform_then_own(
        engine,
        object,
        on_ok,
        Own::Handler,
        on_err,
        Own::Handler,
        resolve,
        reject,
        target,
    );
}

/// The same, where one side or both is the engine's own reaction, as an `await`'s.
#[expect(
    clippy::too_many_arguments,
    reason = "`PerformPromiseThen`'s operands, with which of the two reactions the engine does itself"
)]
pub(crate) fn perform_then_own(
    engine: &mut Engine,
    object: ObjectId,
    on_ok: Value,
    own_ok: Own,
    on_err: Value,
    own_err: Own,
    resolve: Value,
    reject: Value,
    target: ObjectId,
) {
    let Some((flags, word)) = words(engine, object) else {
        return;
    };
    // Something listens now, so a report is taken back or dropped.
    if flags & HANDLED == 0 && status_of(flags) == Settled::Rejected {
        // The host is told, and its hook may run a program and collect. What this `then` was
        // handed, the handlers a built-in made for it among them, and the promise it made are Rust
        // locals until the reaction names them.
        let made = if target.is_some() {
            Value::object(target.raw())
        } else {
            Value::UNDEFINED
        };
        let guard = engine.root(Value::object(object.raw()));
        for value in [on_ok, on_err, resolve, reject, made] {
            engine.root(value);
        }
        engine.note_handled(object);
        engine.unroot(guard);
    }
    if pending(flags) {
        let record = [
            on_ok,
            on_err,
            Value::int(i32::from(own_ok.byte()) | i32::from(own_err.byte()) << 8),
            resolve,
            reject,
            if target.is_some() {
                Value::object(target.raw())
            } else {
                Value::UNDEFINED
            },
            engine.continuation_data(),
        ];
        push_record(engine, object, flags | HANDLED, word, record);
        return;
    }
    if flags & HANDLED == 0 {
        set_words(engine, object, flags | HANDLED, word);
    }
    // Already settled, the reaction is queued now, still not run during this call.
    let rejecting = flags & STATUS == REJECTED;
    let (handler, own) = if rejecting {
        (on_err, own_err)
    } else {
        (on_ok, own_ok)
    };
    engine.push_job(crate::engine::Job::Reaction {
        handler,
        own,
        resolve,
        reject,
        target,
        value: Value::from_bits(word),
        rejecting,
    });
}

/// Says the engine dealt with a promise's rejection, so it is not reported.
pub(crate) fn mark_handled(engine: &mut Engine, promise: Value) {
    if !promise.is_object() {
        return;
    }
    let object = ObjectId::from_raw(promise.as_handle());
    let Some((flags, word)) = words(engine, object) else {
        return;
    };
    if flags & HANDLED == 0 {
        if status_of(flags) == Settled::Rejected {
            engine.note_handled(object);
        }
        set_words(engine, object, flags | HANDLED, word);
    }
}

/// What a promise ended up as, for a waiting host.
pub(crate) fn settled(engine: &Engine, promise: Value) -> Option<Result<Value, Value>> {
    if !promise.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(promise.as_handle());
    let (flags, word) = words(engine, object)?;
    match status_of(flags) {
        Settled::Pending => None,
        Settled::Fulfilled => Some(Ok(Value::from_bits(word))),
        Settled::Rejected => Some(Err(Value::from_bits(word))),
    }
}

// What waits on a promise, for an async stack trace

/// What a running body's answer goes to, for an async stack trace.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Waiter {
    /// A promise, whose one reaction says what waits on it ([`link_above`]).
    Promise(ObjectId),
    /// A body waiting with no promise between, a `for await` asking directly.
    Body(Link),
}

/// What the one reaction waiting on a promise is.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Link {
    /// An `await` in an async function's or a module's body, the generator that waits.
    Await(ObjectId),
    /// An `await` in an async generator's body.
    Generator(ObjectId),
    /// An item of `Promise.all`, `allSettled` or `any`, and its combinator's promise.
    Item {
        /// Which combinator, [`COMBINE_ALL`], [`COMBINE_ALL_SETTLED`] or [`COMBINE_ANY`].
        which: u8,
        /// The item's place in the iterable.
        index: u32,
        /// The realm of the combinator the item belongs to.
        realm: u32,
        /// The promise the combinator settles, `NONE` once used or unknown.
        result: ObjectId,
    },
    /// Anything else given the outcome, the promise settling with it.
    Chain(ObjectId),
}

/// The promise a reaction's resolving pair settles, or `then`'s derived one.
pub(crate) fn derived_promise(
    engine: &Engine,
    target: ObjectId,
    resolve: Value,
) -> Option<ObjectId> {
    let derived = reaction_promise(engine, target, resolve);
    (derived.is_some()
        && matches!(
            *engine.objects.get(derived).data(),
            ObjectData::Promise { .. }
        ))
    .then_some(derived)
}

/// What waits on a pending promise where exactly one reaction does.
pub(crate) fn link_above(engine: &Engine, promise: ObjectId) -> Option<Link> {
    let (flags, word) = words(engine, promise)?;
    if !pending(flags) || word == 0 {
        return None;
    }
    // SAFETY: a pending promise's word, read while the promise is held.
    let values = unsafe { run_values(word) };
    let [record] = values.as_chunks::<RECORD>().0 else {
        return None;
    };
    let kinds = record[2].as_int().unwrap_or(0) as u32;
    let (own_ok, own_err) = (
        Own::from_byte(kinds as u8),
        Own::from_byte((kinds >> 8) as u8),
    );
    let object = |value: Value| {
        value
            .is_object()
            .then(|| ObjectId::from_raw(value.as_handle()))
    };
    match own_ok {
        Own::Resume => return object(record[0]).map(Link::Await),
        Own::GeneratorResume => return object(record[0]).map(Link::Generator),
        _ => {}
    }
    // An item of a promise of the realm's names the walk's own closure, and the item's index where
    // a resolver would be. One that was a thenable was given an element function of its own.
    let index = record[3].as_int().unwrap_or(0) as u32;
    let item = if own_ok == Own::Element {
        object(record[0]).map(|walk| (walk, index, false))
    } else if own_err == Own::ElementRejected {
        object(record[1]).map(|walk| (walk, index, false))
    } else {
        element_function(engine, record[0], record[1])
    };
    if let Some((handle, index, called)) = item {
        let scope = engine.scope_of_native(handle);
        // An element function's scope is its own, under the walk's.
        let shared = if scope.is_some() && engine.scopes.get(scope).values.len() < 3 {
            engine.scopes.get(scope).parent
        } else {
            scope
        };
        if shared.is_some() {
            let held = &engine.scopes.get(shared).values;
            let which = held[SHARED_WHICH]
                .as_int()
                .map_or(COMBINE_ALL, |which| which as u8);
            let realm = match *engine.objects.get(handle).data() {
                ObjectData::Function { state, .. } => engine.functions.get(state).realm,
                _ => engine.realm_index,
            };
            let resolve = held[SHARED_RESOLVE];
            let result = if called || !resolve.is_object() {
                ObjectId::NONE
            } else {
                object(engine.captured_of(ObjectId::from_raw(resolve.as_handle()), 0))
                    .filter(|&promise| {
                        matches!(
                            *engine.objects.get(promise).data(),
                            ObjectData::Promise { .. }
                        )
                    })
                    .unwrap_or(ObjectId::NONE)
            };
            return Some(Link::Item {
                which,
                index,
                realm,
                result,
            });
        }
    }
    // A promise's own `resolve` given as the handler, a `race` item, a `new Promise` executor that
    // passes its promise on, settles the promise that it closes over, if it is unused.
    if let Some(handler) = object(record[0]).filter(|&handler| is_resolver(engine, handler)) {
        let scope = engine.scope_of_native(handler);
        let held = &engine.scopes.get(scope).values;
        if held.get(Engine::CALLED) == Some(&Value::FALSE) {
            return object(held[0]).map(Link::Chain);
        }
        return None;
    }
    let target = object(record[5]).unwrap_or(ObjectId::NONE);
    derived_promise(engine, target, record[3]).map(Link::Chain)
}

/// What waits on a promise, for catch prediction ([`crate::host::predict`]).
pub(crate) enum Waiting {
    /// The object is no promise.
    NoPromise,
    /// It has settled, so whatever rejected it is no longer this promise's to catch.
    Settled,
    /// Its reactions, each a `then`'s record, copied out.
    Reactions(Vec<[Value; RECORD]>),
}

/// What waits on `promise`.
pub(crate) fn waiting_on(engine: &Engine, promise: ObjectId) -> Waiting {
    let Some((flags, word)) = words(engine, promise) else {
        return Waiting::NoPromise;
    };
    if !pending(flags) {
        return Waiting::Settled;
    }
    if word == 0 {
        return Waiting::Reactions(Vec::new());
    }
    // SAFETY: a pending promise's word, read while the promise is held.
    let values = unsafe { run_values(word) };
    Waiting::Reactions(values.as_chunks::<RECORD>().0.to_vec())
}

/// For a promise's own `resolve` or `reject`, whether it rejects and the promise while unused.
pub(crate) fn resolving_kind(
    engine: &Engine,
    function: ObjectId,
) -> Option<(bool, Option<ObjectId>)> {
    let ObjectData::Function { state, code, scope } = *engine.objects.get(function).data() else {
        return None;
    };
    if !code.is_none() || scope.is_none() {
        return None;
    }
    let made = |template: ObjectId| match *engine.objects.get(template).data() {
        ObjectData::Function { state, .. } => Some(state),
        _ => None,
    };
    let [resolve, reject] = engine.realm.promise_resolving;
    let rejects = if made(reject) == Some(state) {
        true
    } else if made(resolve) == Some(state) {
        false
    } else {
        return None;
    };
    let held = engine.scopes.get(scope).values.first().copied();
    let promise = held
        .filter(|held| held.is_object())
        .map(|held| ObjectId::from_raw(held.as_handle()))
        .filter(|&held| matches!(*engine.objects.get(held).data(), ObjectData::Promise { .. }));
    Some((rejects, promise))
}

/// Whether a function is one of `finally`'s steps, which pass the outcome on once its handler ran.
pub(crate) fn is_finally_step(engine: &Engine, function: ObjectId) -> bool {
    let Some(&symbol) = engine.internal_slots.get("species") else {
        return false;
    };
    let shape = engine.objects.get(function).shape;
    engine
        .shapes
        .lookup(shape, PropertyKey::Private(symbol))
        .is_some()
}

/// Whether a function is a promise's `resolve` as [`resolvers_for`] made it.
fn is_resolver(engine: &Engine, function: ObjectId) -> bool {
    let [template, _] = engine.realm.promise_resolving;
    match (
        engine.objects.get(function).data(),
        engine.objects.get(template).data(),
    ) {
        (ObjectData::Function { state, code, scope }, ObjectData::Function { state: made, .. }) => {
            code.is_none() && scope.is_some() && state == made
        }
        _ => false,
    }
}

/// An element function given to `then` as itself, its closure, index and called flag.
fn element_function(engine: &Engine, on_ok: Value, on_err: Value) -> Option<(ObjectId, u32, bool)> {
    let templates =
        engine
            .realm
            .promise_elements
            .map(|template| match *engine.objects.get(template).data() {
                ObjectData::Function { state, .. } => Some(state),
                _ => None,
            });
    for handler in [on_ok, on_err] {
        if !handler.is_object() {
            continue;
        }
        let handle = ObjectId::from_raw(handler.as_handle());
        let ObjectData::Function { state, code, scope } = *engine.objects.get(handle).data() else {
            continue;
        };
        if !code.is_none() || scope.is_none() || !templates.contains(&Some(state)) {
            continue;
        }
        let held = &engine.scopes.get(scope).values;
        let index = held.first().and_then(|index| index.as_int()).unwrap_or(0) as u32;
        let called = held.get(Engine::CALLED) == Some(&Value::TRUE);
        return Some((handle, index, called));
    }
    None
}

// Driving an async function

impl Engine {
    /// Starts an async function's body, answering the promise for its result.
    pub(crate) fn start_async(&mut self, generator: ObjectId) -> Value {
        // The generator is rooted before the promise is made, since the host's hook may collect.
        let depth = self.roots.len();
        self.root_object(generator);
        let promise = new_promise(self);
        self.root_object(promise);
        // The generator carries its own promise in its frame.
        if let Some((flags, frame)) = self.generator(generator) {
            frame.set_promise(Value::object(promise.raw()));
            self.set_generator_flags(generator, flags);
        }
        drive(
            self,
            generator,
            Value::UNDEFINED,
            crate::generator::Resume::Next,
        );
        self.roots.truncate(depth);
        Value::object(promise.raw())
    }
}

/// `Await` of an already fulfilled promise, queuing the one resume job.
///
/// `own` is the reaction the body gets. Answers whether it did.
pub(crate) fn await_fulfilled(
    engine: &mut Engine,
    body: ObjectId,
    awaited: Value,
    own: Own,
) -> bool {
    if engine.on_promise.is_some() || !awaited.is_object() {
        return false;
    }
    let object = ObjectId::from_raw(awaited.as_handle());
    let Some((flags, word)) = words(engine, object) else {
        return false;
    };
    if status_of(flags) != Settled::Fulfilled || !engine.plain_promise_species(object) {
        return false;
    }
    // The realm's own promise, its `Promise` untouched as of now, a compiled `await` may take one
    // itself until a watched slot is written, a realm entered or a hook installed.
    let shape = engine.objects.get(object).shape;
    if shape == engine.realm.promise_shape {
        let settled = engine.watches.with(|watches| watches.settled());
        engine.jit_promise_plain(shape.raw(), settled);
    }
    if flags & HANDLED == 0 {
        set_words(engine, object, flags | HANDLED, word);
    }
    engine.push_job(crate::engine::Job::Reaction {
        handler: Value::object(body.raw()),
        own,
        resolve: Value::UNDEFINED,
        reject: Value::UNDEFINED,
        target: ObjectId::NONE,
        value: Value::from_bits(word),
        rejecting: false,
    });
    true
}

/// One step of an async function to its next `await` or end, on cleared stack.
pub(crate) fn drive(
    engine: &mut Engine,
    generator: ObjectId,
    sent: Value,
    mode: crate::generator::Resume,
) {
    crate::heap::stack::clear_near();
    drive_on_cleared(engine, generator, sent, mode);
}

/// [`drive`] in a frame on cleared stack, for the collector's scan.
#[inline(never)]
fn drive_on_cleared(
    engine: &mut Engine,
    generator: ObjectId,
    sent: Value,
    mode: crate::generator::Resume,
) {
    let Some((_, frame)) = engine.generator(generator) else {
        return;
    };
    let promise = frame.promise();
    if !promise.is_object() {
        return;
    }
    let target = ObjectId::from_raw(promise.as_handle());
    // The body and its promise are rooted across its next stretch.
    let depth = engine.roots.len();
    engine.root_object(generator);
    engine.root(promise);
    engine.root(sent);
    drive_inner(engine, generator, target, sent, mode);
    engine.roots.truncate(depth);
}

/// Finishes a resume the jobs thunk made, as [`drive`] finishes its own.
pub(crate) fn drive_resumed(engine: &mut Engine, generator: ObjectId, outcome: JsResult) {
    crate::heap::stack::clear_near();
    drive_resumed_on_cleared(engine, generator, outcome);
}

#[inline(never)]
fn drive_resumed_on_cleared(engine: &mut Engine, generator: ObjectId, outcome: JsResult) {
    let Some((_, frame)) = engine.generator(generator) else {
        return;
    };
    let promise = frame.promise();
    if !promise.is_object() {
        return;
    }
    let target = ObjectId::from_raw(promise.as_handle());
    let depth = engine.roots.len();
    engine.root_object(generator);
    engine.root(promise);
    let (Ok(value) | Err(value)) = &outcome;
    engine.root(*value);
    let resumed = engine.resumed(generator, outcome);
    drive_after(engine, generator, target, resumed);
    engine.roots.truncate(depth);
}

fn drive_inner(
    engine: &mut Engine,
    generator: ObjectId,
    target: ObjectId,
    sent: Value,
    mode: crate::generator::Resume,
) {
    let resumed = engine.resume_generator(generator, sent, mode);
    drive_after(engine, generator, target, resumed);
}

/// What a resume came to, the promise settled or the next wait set up.
fn drive_after(
    engine: &mut Engine,
    generator: ObjectId,
    target: ObjectId,
    resumed: JsResult<(Value, crate::generator::Suspend)>,
) {
    match resumed {
        // Finished, the body's return value is the promise's, as it is, for a console's script that
        // waited ([`crate::generator::Flags::FULFILS`]).
        Ok((value, crate::generator::Suspend::Done)) => {
            if engine
                .generator(generator)
                .is_some_and(|(flags, _)| flags.0 & crate::generator::Flags::FULFILS != 0)
            {
                fulfil_promise(engine, target, value);
            } else {
                resolve_promise(engine, target, value);
            }
        }
        // Stopped at an `await`, resolve what it was given and come back when that settles. An
        // async function has no `yield`, so that is the only other way out.
        Ok((awaited, _)) => {
            // The `Await` after a `for await` step that asked directly, the answer comes to this
            // body by itself (`builtins::asyncgen::ask_for_await`).
            if awaited == Value::ANSWER_COMING {
                return;
            }
            // A non-object or never-thenable value is awaited without a wrapper, unless a host
            // watches.
            if engine.on_promise.is_none() && engine.never_thenable(awaited) {
                engine.push_job(crate::engine::Job::Reaction {
                    handler: Value::object(generator.raw()),
                    own: Own::Resume,
                    resolve: Value::UNDEFINED,
                    reject: Value::UNDEFINED,
                    target: ObjectId::NONE,
                    value: awaited,
                    rejecting: false,
                });
                return;
            }
            // A promise that has already been fulfilled is one job as well.
            if await_fulfilled(engine, generator, awaited, Own::Resume) {
                return;
            }
            // `Await`'s `PromiseResolve` failing throws into the body.
            let waited = match awaited_promise(engine, awaited, target) {
                Ok(waited) => waited,
                Err(error) => {
                    drive(engine, generator, error, crate::generator::Resume::Throw);
                    return;
                }
            };
            let object = ObjectId::from_raw(waited.as_handle());
            let held = Value::object(generator.raw());
            // The body to resume is captured, not kept in a property.
            let waiting = engine.root(waited);
            // Made before the two natives, rooted by then, the awaited promise its parent, as V8's
            // throwaway promise.
            let token = if engine.on_promise.is_some() {
                new_promise_from(engine, object)
            } else {
                ObjectId::NONE
            };
            if !token.is_none() {
                let _ = engine.root_object(token);
            }
            // The two `await` reactions only resume the waiting body.
            let (ok, err) = (held, held);
            engine.unroot(waiting);
            // `PerformPromiseThen`, so `Await` makes no promise, unless a host watching needs one.
            perform_then_own(
                engine,
                object,
                ok,
                Own::Resume,
                err,
                Own::Throw,
                Value::UNDEFINED,
                Value::UNDEFINED,
                token,
            );
        }
        Err(error) => {
            engine.forget_thrown();
            reject_promise(engine, target, error);
        }
    }
}

/// `Await`'s `PromiseResolve(%Promise%, value)`, a value that is no promise wrapped in one whose
/// parent is `outer`, the async function's or an async generator request's, as V8 tells a hook.
pub(crate) fn awaited_promise(engine: &mut Engine, value: Value, outer: ObjectId) -> JsResult {
    if engine.on_promise.is_none() || is_promise(engine, value) {
        return promise_resolve_intrinsic(engine, value);
    }
    let made = new_promise_from(engine, outer);
    let guard = engine.root_all(&[Value::object(made.raw()), value]);
    resolve_promise(engine, made, value);
    engine.unroot(guard);
    Ok(Value::object(made.raw()))
}

/// `Promise.all`, every one, or the first rejection.
pub(crate) const COMBINE_ALL: u8 = 0;
/// `Promise.allSettled`, every outcome, described.
pub(crate) const COMBINE_ALL_SETTLED: u8 = 1;
/// `Promise.any`, the first fulfilment, or every rejection at once.
pub(crate) const COMBINE_ANY: u8 = 2;
/// `Promise.race`, whichever settles first, either way.
const COMBINE_RACE: u8 = 3;

/// Defines one of the four. They differ only in what counts as done and what the answer is.
fn combinator(engine: &mut Engine, constructor: ObjectId, name: &str, which: u8) {
    let call = COMBINE_FNS[which as usize];
    engine.method(constructor, name, 1, call);
}

/// What an async stack trace calls each combinator, in [`COMBINE_ALL`]'s order.
pub(crate) const COMBINATOR_NAMES: [&str; 3] = ["all", "allSettled", "any"];

/// The body of each.
const COMBINE_FNS: [crate::function::NativeFn; 4] = [
    combine::<COMBINE_ALL>,
    combine::<COMBINE_ALL_SETTLED>,
    combine::<COMBINE_ANY>,
    combine::<COMBINE_RACE>,
];

/// All four combinators, walking the iterable one item at a time as specified.
fn combine<const WHICH: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    // The result is built by `this`, not by `Promise`, `class P extends Promise {}` means
    // `P.all([…])` is a `P`, and the resolvers are the ones `P` handed back.
    let (result, resolve, reject) = new_capability(engine, this)?;

    // `this.resolve` is read once and used for every item, so a subclass that replaced it sees
    // exactly as many calls as there are items, and reading it is the first thing that can fail.
    let resolve_key = engine.key("resolve");
    let coerce = match engine.get_on_value(this, resolve_key) {
        Ok(coerce) if engine.is_callable(coerce) => coerce,
        Ok(_) => {
            let error = engine.new_type_error(Message::CalledNonCallable, &["resolve"]);
            engine.call(reject, Value::UNDEFINED, &[error])?;
            return Ok(result);
        }
        Err(error) => {
            engine.call(reject, Value::UNDEFINED, &[error])?;
            return Ok(result);
        }
    };

    // A realm-iterated array is walked by index, its `length` asked at every step.
    let iterable = Engine::arg(args, 0);
    let array = iterable
        .is_object()
        .then(|| ObjectId::from_raw(iterable.as_handle()))
        .filter(|&id| {
            engine.objects.get(id).data().is_array() && engine.array_iteration_is_the_realm_s(id)
        });
    // Opening the iterator can throw, and that rejects the result rather than escaping, which is
    // what makes `Promise.all(null)` a rejected promise and not an exception.
    let (iterator, next) = if array.is_some() {
        (iterable, Value::UNDEFINED)
    } else {
        match engine.open_iterator_rooted(iterable) {
            Ok(pair) => pair,
            Err(error) => {
                engine.call(reject, Value::UNDEFINED, &[error])?;
                return Ok(result);
            }
        }
    };
    // The iterator and its `next` are rooted for the walk.
    engine.root(iterator);
    engine.root(next);
    engine.root(coerce);

    let state = CombineState {
        which: WHICH,
        this,
        coerce,
        resolve,
        reject,
        iterator,
        next,
        array,
    };
    match walk(engine, &state) {
        Ok(()) => Ok(result),
        Err((error, exhausted)) => {
            // Held, closing the iterator and calling `reject` are both the program's code, and an
            // error travelling in a Rust `Err` is nowhere the collector looks.
            engine.root(error);
            // An iterator that said it was done is not closed again. One abandoned mid-way is. An
            // array walked by index has none, and its iterator's `return` is nothing.
            if !exhausted && array.is_none() {
                // The completion being carried out is a throw, so whatever the close reports,
                // including a `return` that is not callable at all, is dropped.
                engine.close_iterator_quietly(iterator);
            }
            engine.call(reject, Value::UNDEFINED, &[error])?;
            Ok(result)
        }
    }
}

/// Everything one combinator's walk needs that does not change between items.
struct CombineState {
    /// Which of the four.
    which: u8,
    /// The constructor the walk was called on, which is what `resolve` is invoked with.
    this: Value,
    /// That constructor's `resolve`, read once.
    coerce: Value,
    /// The result's two resolvers.
    resolve: Value,
    reject: Value,
    /// The iterator being walked, and its `next`.
    iterator: Value,
    /// The `next` method, read once, as an iterator record holds it.
    next: Value,
    /// The array walked by index in place of an iterator.
    array: Option<ObjectId>,
}

/// Where the shared element scope keeps its state.
const SHARED_ANSWERS: usize = 0;
const SHARED_LEFT: usize = 1;
const SHARED_RESOLVE: usize = 2;
const SHARED_REJECT: usize = 3;
const SHARED_WHICH: usize = 4;
/// Where an element function's own scope keeps its item's index.
const ELEMENT_INDEX: usize = 0;

/// The loop, one item at a time, until the iterator says it is done.
///
/// The error half of the result says whether the iterator is already finished, because that is
/// what decides whether it is owed a `return()`.
fn walk(engine: &mut Engine, state: &CombineState) -> Result<(), (Value, bool)> {
    // The tally starts at one, the walk itself, taken away when the iterator runs out. An array
    // walked by index has the slots of its run made at once, the length cut back below where the
    // program shortened the array on the way, the array the walk's alone until it is answered.
    let made = state
        .array
        .map_or(0, |array| engine.objects.get(array).dense_len());
    let answers = engine.new_array(vec![Value::UNDEFINED; made]);
    engine.root_object(answers);
    let which = Value::from(u32::from(state.which));
    let values = [
        Value::object(answers.raw()),
        Value::from(1u32),
        state.resolve,
        state.reject,
        which,
    ];
    let shared = engine.native_scope(ScopeId::NONE, &values);
    // The walk is a loop of calls into JavaScript, and a scope is reachable from nothing until a
    // closure over it is, the root list holds values, and a closure is the value that holds one.
    let handle = engine.native_closure(engine.realm.promise_elements[0], shared);
    engine.root_object(handle);
    // The realm's own `Promise.resolve` and `then` ask nothing observable.
    let intrinsic = state.this == Value::object(engine.realm.promise_constructor.raw())
        && state.coerce == Value::object(engine.realm.promise_resolve.raw());
    // The protectors as last found ([`Engine::promise_protectors_at`]).
    let mut protected_at = None;

    let mut index: u32 = 0;
    loop {
        // A stop ends the walk as an iterator that is done, no `return` running more of the program.
        engine.count_step().map_err(|error| (error, true))?;
        // Each item leaves a promise, a reaction and, for a settled one, a job, faster than any
        // program's safe point comes, so the walk takes its collection here, where all it holds
        // is rooted, and the budget sees what it holds.
        engine.safepoint();
        let item = match state.array {
            Some(array) => {
                let length = match *engine.objects.get(array).data() {
                    ObjectData::Array { length } => length,
                    _ => 0,
                };
                if index >= length {
                    break;
                }
                match engine.dense_element(array, u64::from(index)) {
                    Some(item) => item,
                    None => engine
                        .get(array, PropertyKey::Index(index))
                        .map_err(|error| (error, false))?,
                }
            }
            None => match step(engine, state) {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(error) => return Err((error, true)),
            },
        };
        // The slot exists before anything can fill it, so that an element function arriving out of
        // order writes where it belongs, the next one of an array this walk alone has made.
        if index as usize >= made {
            engine.array_push(answers, Value::UNDEFINED);
        }

        let plain = intrinsic && engine.on_promise.is_none() && is_promise(engine, item) && {
            let shape = engine
                .objects
                .get(ObjectId::from_raw(item.as_handle()))
                .shape;
            let settled = engine.watches.with(|watches| watches.settled());
            if protected_at != Some(settled) {
                protected_at = engine.promise_protectors_at();
            }
            shape.is_some() && shape == engine.realm.promise_shape && protected_at == Some(settled)
        };
        let promise = if plain {
            Ok(item)
        } else if intrinsic {
            promise_resolve(engine, state.this, item)
        } else {
            engine.call(state.coerce, state.this, &[item])
        };
        let promise = promise.map_err(|error| (error, false))?;
        engine.scopes.get_mut(shared).values[SHARED_LEFT] = Value::from(tally(engine, shared) + 1);
        if plain
            || intrinsic
                && is_promise(engine, promise)
                && engine.plain_promise_then(ObjectId::from_raw(promise.as_handle()))
                && engine.plain_promise_species(ObjectId::from_raw(promise.as_handle()))
                && engine.on_promise.is_none()
        {
            // A realm promise settles once, so its item needs no guarding element function.
            let source = ObjectId::from_raw(promise.as_handle());
            let element = Value::object(handle.raw());
            let (on_ok, own_ok, on_err, own_err) = match state.which {
                COMBINE_ALL => (element, Own::Element, state.reject, Own::Handler),
                COMBINE_ANY => (state.resolve, Own::Handler, element, Own::ElementRejected),
                COMBINE_RACE => (state.resolve, Own::Handler, state.reject, Own::Handler),
                _ => (element, Own::Element, element, Own::ElementRejected),
            };
            perform_then_own(
                engine,
                source,
                on_ok,
                own_ok,
                on_err,
                own_err,
                Value::from(index),
                Value::UNDEFINED,
                ObjectId::NONE,
            );
        } else {
            let (on_ok, on_err) = handlers(engine, state, shared, index);
            // The element functions were made just now, and reading `then` may run a getter.
            let held = engine.root_all(&[on_ok, on_err]);
            let then_key = engine.realm.keys.then;
            let called = engine
                .get_on_value(promise, then_key)
                .and_then(|hook| engine.call(hook, promise, &[on_ok, on_err]));
            engine.unroot(held);
            called.map_err(|error| (error, false))?;
        }
        index += 1;
    }

    if (index as usize) < made {
        let key = engine.length_key();
        engine
            .set_or_throw(answers, key, Value::from(index))
            .map_err(|error| (error, true))?;
    }
    // The iterator is finished, so the walk gives up its own share of the tally. If nothing else
    // is outstanding, the answer is complete.
    let left = tally(engine, shared) - 1;
    engine.scopes.get_mut(shared).values[SHARED_LEFT] = Value::from(left);
    if left == 0 {
        finish(engine, state.which, state.resolve, state.reject, answers)
            .map_err(|error| (error, true))?;
    }
    Ok(())
}

/// How many items a walk is still waiting for, the walk's own share counted.
fn tally(engine: &Engine, shared: ScopeId) -> u32 {
    engine.scopes.get(shared).values[SHARED_LEFT]
        .as_int()
        .map_or(0, |left| left as u32)
}

/// One turn of the iterator, the next value, or `None` when it is done.
fn step(engine: &mut Engine, state: &CombineState) -> JsResult<Option<Value>> {
    let result = engine.call(state.next, state.iterator, &[])?;
    if !result.is_object() {
        let shown = engine.describe(result);
        return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
    }
    let object = ObjectId::from_raw(result.as_handle());
    let done_key = engine.realm.keys.done;
    let done = engine.get(object, done_key)?;
    if engine.to_boolean(done) {
        return Ok(None);
    }
    let value_key = engine.realm.keys.value;
    engine.get(object, value_key).map(Some)
}

/// The two functions one item's promise is given, which tell the combinators apart.
fn handlers(
    engine: &mut Engine,
    state: &CombineState,
    shared: ScopeId,
    index: u32,
) -> (Value, Value) {
    if state.which == COMBINE_RACE {
        return (state.resolve, state.reject);
    }
    let own = engine.native_scope(shared, &[Value::from(index), Value::FALSE]);
    let [fulfilled, rejected] = engine.realm.promise_elements;
    let mut element = |template| Value::object(engine.native_closure(template, own).raw());
    match state.which {
        COMBINE_ALL => (element(fulfilled), state.reject),
        COMBINE_ANY => (state.resolve, element(rejected)),
        _ => (element(fulfilled), element(rejected)),
    }
}

/// Everything has arrived, settle the result with what was collected.
fn finish(
    engine: &mut Engine,
    which: u8,
    resolve: Value,
    reject: Value,
    answers: ObjectId,
) -> JsResult {
    // `race` collects nothing and has no tally, running out of items settles nothing, which is why
    // `Promise.race([])` is a promise that never settles at all.
    if which == COMBINE_RACE {
        return Ok(Value::UNDEFINED);
    }
    if which == COMBINE_ANY {
        // Every one rejected, so the answer is all the reasons together.
        let error = aggregate_error(engine, answers);
        return engine.call(reject, Value::UNDEFINED, &[error]);
    }
    let all = Value::object(answers.raw());
    engine.call(resolve, Value::UNDEFINED, &[all])
}

/// One outcome arriving at a combinator, `rejected` for a rejection.
fn combine_step(engine: &mut Engine, args: &[Value], rejected: bool) -> JsResult {
    if engine.take_already_called()? {
        return Ok(Value::UNDEFINED);
    }
    let own = engine.running_scope();
    let index = engine.scopes.get(own).values[ELEMENT_INDEX]
        .as_int()
        .map_or(0, |at| at as u32);
    let shared = engine.scopes.get(own).parent;
    arrived(engine, shared, index, Engine::arg(args, 0), rejected)
}

/// An item arrived by its reaction ([`Own::Element`]), its walk's closure and index.
pub(crate) fn element_arrived(
    engine: &mut Engine,
    handle: Value,
    index: Value,
    value: Value,
    rejected: bool,
) -> JsResult {
    let shared = engine.scope_of_native(ObjectId::from_raw(handle.as_handle()));
    let index = index.as_int().map_or(0, |at| at as u32);
    arrived(engine, shared, index, value, rejected)
}

/// Records an arrival, counting the tally down and settling at zero.
fn arrived(
    engine: &mut Engine,
    shared: ScopeId,
    index: u32,
    value: Value,
    rejected: bool,
) -> JsResult {
    let held = &engine.scopes.get(shared).values;
    let (answers, resolve, reject) = (
        held[SHARED_ANSWERS],
        held[SHARED_RESOLVE],
        held[SHARED_REJECT],
    );
    let which = held[SHARED_WHICH]
        .as_int()
        .map_or(COMBINE_ALL, |which| which as u8);
    let recorded = if which == COMBINE_ALL_SETTLED {
        describe_outcome(engine, value, rejected)?
    } else {
        value
    };
    let array = ObjectId::from_raw(answers.as_handle());
    // The slot the walk made, written in place where it is still one of a dense run.
    if !engine
        .objects
        .get_mut(array)
        .dense_overwrite(index as usize, recorded)
    {
        let property = Property::data(recorded, Attributes::DEFAULT);
        engine.define_own_property(array, PropertyKey::Index(index), property)?;
    }

    let left = tally(engine, shared) - 1;
    engine.scopes.get_mut(shared).values[SHARED_LEFT] = Value::from(left);
    if left > 0 {
        return Ok(Value::UNDEFINED);
    }
    finish(engine, which, resolve, reject, array)
}

/// `{status, value}` or `{status, reason}`, which is what `allSettled` reports.
fn describe_outcome(engine: &mut Engine, value: Value, rejected: bool) -> JsResult {
    let object = engine.new_ordinary_object();
    let status = engine.string_value(if rejected { "rejected" } else { "fulfilled" });
    let status_key = engine.key("status");
    engine.define_own_property(
        object,
        status_key,
        Property::data(status, Attributes::DEFAULT),
    )?;
    let key = engine.key(if rejected { "reason" } else { "value" });
    engine.define_own_property(object, key, Property::data(value, Attributes::DEFAULT))?;
    Ok(Value::object(object.raw()))
}

/// The `AggregateError` `Promise.any` rejects with when nothing fulfilled.
fn aggregate_error(engine: &mut Engine, reasons: ObjectId) -> Value {
    let error = engine.error_from(
        crate::realm::NativeError::Aggregate,
        Message::AllPromisesRejected,
        &[],
    );
    if error.is_object() {
        let object = ObjectId::from_raw(error.as_handle());
        let key = engine.key("errors");
        let property = Property::data(Value::object(reasons.raw()), Attributes::BUILTIN);
        engine.define_known(object, key, property);
    }
    error
}
