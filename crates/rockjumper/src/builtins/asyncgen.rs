// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Async iteration, `for await`, `async function*`, and the two prototypes underneath them.
//!
//! An async generator's `next()` answers with a promise, so questions queue. A resume
//! ([`Engine::resume_generator`]) stops at an `await` or at a `yield` answering the queue's head,
//! and [`resume`] acts on the [`Suspend`] saying which. A synchronous iterable is
//! wrapped in `%AsyncFromSyncIteratorPrototype%`.

use crate::JsResult;
use crate::engine::Engine;
use crate::generator::{Flags, Resume, Running, Suspend};
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::heap::table::Own;
use crate::ops::property::Property;
use crate::realm::WellKnown;
use crate::value::Value;

use super::promise::{
    new_promise, perform_then, perform_then_own, promise_resolve_intrinsic, reject_promise,
    resolve_promise, resolved_with, resolvers_for,
};

/// Builds `%AsyncIteratorPrototype%`, `%AsyncFromSyncIteratorPrototype%` and async generators.
pub(super) fn install(engine: &mut Engine) {
    async_iterator_prototype(engine);
    async_from_sync(engine);
    async_generator(engine);
}

/// The object every async iterator inherits, holding one method that answers with the receiver.
fn async_iterator_prototype(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.async_iterator_prototype = prototype;
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::AsyncIterator));
    let method = engine.make_free_native("[Symbol.asyncIterator]", 0, |_, this, _| Ok(this));
    engine.realm.async_iterator_self = method;
    let property = Property::data(Value::object(method.raw()), Attributes::BUILTIN);
    engine.define_known(prototype, key, property);

    // An async iterator is a resource too, `await using it = …` closes it, and what closing means
    // is its `return`, waited for.
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::AsyncDispose));
    let dispose = engine.make_native("[Symbol.asyncDispose]", 0, |engine, this, _| {
        let promise = crate::builtins::new_promise_for_host(engine);
        let answer = Value::object(promise.raw());
        // The promise is held, as every line below allocates and nothing else refers to it, and a
        // `Value` in a Rust local is nowhere the collector looks.
        engine.root(answer);
        let key = engine.key("return");
        let method = match engine.get_method(this, key) {
            Ok(method) => method,
            Err(error) => {
                engine.root(error);
                crate::builtins::reject_host_promise(engine, promise, error);
                return Ok(answer);
            }
        };
        engine.root(method);
        if method.is_undefined() {
            crate::builtins::resolve_host_promise(engine, promise, Value::UNDEFINED);
            return Ok(answer);
        }
        match engine.call(method, this, &[]) {
            Ok(result) if result.is_object() => {
                engine.root(result);
                // Whatever `return` gives back is waited for and its value discarded, closing
                // answers with `undefined` however it went.
                let done = engine.make_native("", 1, |engine, _, _| {
                    let waiting = engine.slot_of_running("promise")?;
                    let target = ObjectId::from_raw(waiting.as_handle());
                    crate::builtins::resolve_host_promise(engine, target, Value::UNDEFINED);
                    Ok(Value::UNDEFINED)
                });
                let failed = engine.make_native("", 1, |engine, _, args| {
                    let waiting = engine.slot_of_running("promise")?;
                    let target = ObjectId::from_raw(waiting.as_handle());
                    crate::builtins::reject_host_promise(engine, target, Engine::arg(args, 0));
                    Ok(Value::UNDEFINED)
                });
                for helper in [done, failed] {
                    engine.root_object(helper);
                    engine.set_internal_slot(helper, "promise", answer);
                }
                let target = ObjectId::from_raw(result.as_handle());
                let (ok, err) = (Value::object(done.raw()), Value::object(failed.raw()));
                crate::builtins::host_then(engine, target, ok, err);
            }
            Ok(_) => {
                let error = engine.make_error(
                    crate::realm::NativeError::Type,
                    "an iterator's `return` must give back an object",
                );
                crate::builtins::reject_host_promise(engine, promise, error);
            }
            Err(error) => {
                engine.root(error);
                crate::builtins::reject_host_promise(engine, promise, error);
            }
        }
        Ok(answer)
    });
    let property = Property::data(Value::object(dispose.raw()), Attributes::BUILTIN);
    engine.define_known(prototype, key, property);
}

/// The wrapper that makes a synchronous iterator answer asynchronously.
fn async_from_sync(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.async_iterator_prototype);
    engine.realm.async_from_sync_iterator_prototype = prototype;
    let step = |engine: &mut Engine, name: &str, mode: Resume| {
        let call: crate::function::NativeFn = match mode {
            Resume::Next => {
                |engine, this, args| Ok(from_sync_step(engine, this, args, Resume::Next))
            }
            Resume::Return => {
                |engine, this, args| Ok(from_sync_step(engine, this, args, Resume::Return))
            }
            Resume::Throw => {
                |engine, this, args| Ok(from_sync_step(engine, this, args, Resume::Throw))
            }
        };
        engine.method(prototype, name, 1, call);
    };
    step(engine, "next", Resume::Next);
    step(engine, "return", Resume::Return);
    step(engine, "throw", Resume::Throw);
}

/// One `next`, `return` or `throw` on the wrapper.
///
/// Each calls the synchronous method and answers a promise for its value, with `done` carried
/// along. They differ in the method and what happens when the inner iterator lacks it.
fn from_sync_step(engine: &mut Engine, this: Value, args: &[Value], mode: Resume) -> Value {
    let promise = new_promise(engine);
    let (resolve, reject) = resolvers_for(engine, promise);
    // All three outlive a call into JavaScript, the body being resumed, or a settle, and none of
    // them is anywhere the collector looks until then.
    engine.root_object(promise);
    engine.root(resolve);
    engine.root(reject);
    let answer = Value::object(promise.raw());
    let sent = Engine::arg(args, 0);
    // A `return()` is the iterator being abandoned already, so a rejection on the way out has
    // nothing left to close. The other two do.
    let closing = mode != Resume::Return;

    let outcome = from_sync_inner(engine, this, sent, mode, args.is_empty());
    match outcome {
        Ok(Some((iterator, value, done))) => {
            // The value is awaited before it is handed out, that is the whole point of the wrapper,
            // and a rejection there rejects this step rather than the next one.
            let waited = match promise_resolve_intrinsic(engine, value) {
                Ok(waited) => waited,
                Err(error) => {
                    // The synchronous iterator is still open and is being abandoned, so it is told
                    // so. What the closing says is dropped, this error is the reason for it.
                    if !done && closing {
                        engine.close_iterator_quietly(iterator);
                    }
                    let done = engine.call(reject, Value::UNDEFINED, &[error]);
                    debug_assert!(
                        done.is_ok() || engine.is_terminating(),
                        "only a termination stops a promise's own resolving functions"
                    );
                    return answer;
                }
            };
            engine.root(waited);
            let object = ObjectId::from_raw(waited.as_handle());
            let unwrap = engine.make_native("", 1, |engine, _, args| {
                let done = engine.slot_of_running("done")?;
                Ok(engine.iter_result(Engine::arg(args, 0), done == Value::TRUE))
            });
            engine.root_object(unwrap);
            engine.set_internal_slot(unwrap, "done", Value::bool(done));
            // A value that turns out to be a rejected promise abandons the synchronous iterator
            // too, the loop that was stepping it is not going to ask again.
            let on_err = if done || !closing {
                Value::UNDEFINED
            } else {
                let close = engine.make_native("", 1, |engine, _, args| {
                    let iterator = engine.slot_of_running("syncIterator")?;
                    engine.close_iterator_quietly(iterator);
                    Err(Engine::arg(args, 0))
                });
                engine.set_internal_slot(close, "syncIterator", iterator);
                Value::object(close.raw())
            };
            // The reaction settles this promise rather than one of its own, since another promise
            // between would add a turn of the job queue that programs can see.
            perform_then(
                engine,
                object,
                Value::object(unwrap.raw()),
                on_err,
                resolve,
                reject,
            );
        }
        // The inner iterator has no `return`/`throw`, `return` answers `{value, done: true}` and
        // `throw` is a `TypeError`, both after closing what there is to close.
        Ok(None) => {
            if mode == Resume::Return {
                let result = engine.iter_result(sent, true);
                let done = engine.call(resolve, Value::UNDEFINED, &[result]);
                debug_assert!(
                    done.is_ok() || engine.is_terminating(),
                    "only a termination stops a promise's own resolving functions"
                );
            } else {
                let error = engine.new_type_error(crate::message::Message::ThrowMethodMissing, &[]);
                let done = engine.call(reject, Value::UNDEFINED, &[error]);
                debug_assert!(
                    done.is_ok() || engine.is_terminating(),
                    "only a termination stops a promise's own resolving functions"
                );
            }
        }
        Err(error) => {
            let done = engine.call(reject, Value::UNDEFINED, &[error]);
            debug_assert!(
                done.is_ok() || engine.is_terminating(),
                "only a termination stops a promise's own resolving functions"
            );
        }
    }
    answer
}

/// The synchronous half, call the inner method and take `{value, done}` off the result.
///
/// `Ok(None)` means the inner iterator has no such method, which the caller turns into whatever
/// that means for the method being asked for.
fn from_sync_inner(
    engine: &mut Engine,
    this: Value,
    sent: Value,
    mode: Resume,
    no_argument: bool,
) -> JsResult<Option<(Value, Value, bool)>> {
    if !this.is_object() {
        return engine.throw_type("this is not an async-from-sync iterator");
    }
    let wrapper = ObjectId::from_raw(this.as_handle());
    let iterator = engine.slot_of_running_object(wrapper, "syncIterator")?;
    let result = match mode {
        Resume::Next => {
            let next = engine.slot_of_running_object(wrapper, "syncNext")?;
            if no_argument {
                engine.call(next, iterator, &[])?
            } else {
                engine.call(next, iterator, &[sent])?
            }
        }
        Resume::Return | Resume::Throw => {
            let name = if mode == Resume::Return {
                "return"
            } else {
                "throw"
            };
            let key = engine.key(name);
            let method = engine.get_on_value(iterator, key)?;
            if method.is_nullish() {
                // A `throw` at an iterator that has none is a protocol violation, and the iterator
                // is given the chance to clean up before it is reported as one.
                if mode == Resume::Throw {
                    engine.close_iterator(iterator)?;
                }
                return Ok(None);
            }
            if !engine.is_callable(method) {
                return Err(super::array::callback_not_callable(engine, method));
            }
            if no_argument {
                engine.call(method, iterator, &[])?
            } else {
                engine.call(method, iterator, &[sent])?
            }
        }
    };
    if !result.is_object() {
        let shown = engine.describe(result);
        return engine.throw_type_error(
            crate::message::Message::IteratorResultNotAnObject,
            &[&shown],
        );
    }
    let object = ObjectId::from_raw(result.as_handle());
    let done_key = engine.realm.keys.done;
    let done = engine.get(object, done_key)?;
    let done = engine.to_boolean(done);
    let value_key = engine.realm.keys.value;
    let value = engine.get(object, value_key)?;
    Ok(Some((iterator, value, done)))
}

// %AsyncGeneratorPrototype% and the queue

/// The async generator prototypes, and the three methods that enqueue.
fn async_generator(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.async_iterator_prototype);
    engine.realm.async_generator_prototype = prototype;
    engine.to_string_tag(prototype, "AsyncGenerator");
    let next = engine.method(prototype, "next", 1, |engine, this, args| {
        Ok(enqueue(engine, this, Engine::arg(args, 0), Resume::Next))
    });
    engine.realm.async_generator_next = next;
    engine.method(prototype, "return", 1, |engine, this, args| {
        Ok(enqueue(engine, this, Engine::arg(args, 0), Resume::Return))
    });
    engine.method(prototype, "throw", 1, |engine, this, args| {
        Ok(enqueue(engine, this, Engine::arg(args, 0), Resume::Throw))
    });

    let function_prototype = engine.new_object(engine.realm.function_prototype);
    engine.realm.async_generator_function_prototype = function_prototype;
    engine.to_string_tag(function_prototype, "AsyncGeneratorFunction");
    let key = engine.realm.keys.prototype;
    let property = Property::data(Value::object(prototype.raw()), Attributes::CONFIGURABLE);
    engine.define_known(function_prototype, key, property);
    let key = engine.realm.keys.constructor;
    let property = Property::data(
        Value::object(function_prototype.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, key, property);
    engine.realm.async_generator_function_constructor = super::function::hidden_constructor(
        engine,
        "AsyncGeneratorFunction",
        function_prototype,
        |engine, _, args| super::function::dynamic_function(engine, args, "async function*"),
    );

    // `%AsyncFunction.prototype%`, which has no `prototype` of its own, an async function is not a
    // constructor, so its instances inherit nothing from it.
    let async_prototype = engine.new_object(engine.realm.function_prototype);
    engine.realm.async_function_prototype = async_prototype;
    engine.to_string_tag(async_prototype, "AsyncFunction");
    engine.realm.async_function_constructor = super::function::hidden_constructor(
        engine,
        "AsyncFunction",
        async_prototype,
        |engine, _, args| super::function::dynamic_function(engine, args, "async function"),
    );
}

/// An async generator, where this value is one, its object.
fn async_generator_of(engine: &Engine, this: Value) -> Option<ObjectId> {
    if !this.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(this.as_handle());
    let (flags, frame) = engine.generator(object)?;
    let generator = engine
        .codes
        .get(frame.code())
        .flags
        .contains(crate::bytecode::CodeFlags::GENERATOR);
    (flags.has(Flags::ASYNC) && generator).then_some(object)
}

/// Where an async generator has got to, in the terms the specification uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    /// Made, body not started.
    Start,
    /// Stopped at a `yield`.
    SuspendedYield,
    /// Its body is on the stack, or a `return` is waiting on its argument.
    Busy,
    /// Finished.
    Completed,
}

/// Reads it.
fn state_of(engine: &Engine, generator: ObjectId) -> State {
    let Some((flags, _)) = engine.generator(generator) else {
        return State::Completed;
    };
    if flags.has(Flags::AWAITING_RETURN) || flags.has(Flags::AWAITING) {
        return State::Busy;
    }
    match flags.running() {
        Running::Start => State::Start,
        Running::Suspended => State::SuspendedYield,
        Running::Executing => State::Busy,
        Running::Done => State::Completed,
    }
}

/// Sets or clears one of its flags' bits.
fn set_flag(engine: &mut Engine, generator: ObjectId, bit: u32, on: bool) {
    if let Some((flags, _)) = engine.generator(generator) {
        engine.set_generator_flags(generator, flags.with(bit, on));
    }
}

// The queue, a run of requests in the generator's frame

/// One unanswered `next`, `return` or `throw` on an async generator.
#[derive(Clone, Copy, Debug)]
struct AsyncRequest {
    /// Which of the three it was.
    mode: Resume,
    /// The argument it was given.
    value: Value,
    /// Who the answer goes to.
    asker: Asker,
}

/// Who a request's answer goes to.
#[derive(Clone, Copy, Debug)]
enum Asker {
    /// The promise the caller was handed.
    ///
    /// Kept rather than its resolving functions, since only `AsyncGeneratorCompleteStep` settles
    /// it.
    Promise(ObjectId),
    /// A body stopped at the `Await` right after a `for await` step that asked.
    ///
    /// See [`ask_for_await`]. An async function's, a module's or, with `generator`, an async
    /// generator's, answered as its promise would have queued it ([`answer_body`]).
    Body { body: ObjectId, generator: bool },
}

/// Values in one request of an async generator's queue.
///
/// Its mode as an integer with who asked folded in, its value, and the promise or body the answer
/// goes to.
const REQUEST: usize = rockjumper_jit::layout::ASYNC_REQUEST as usize;

/// The mode bit saying a request's answer goes to a body, not a promise.
const ASKED_BY_BODY: i32 = 4;
/// … and that body is an async generator's.
const ASKED_BY_GENERATOR: i32 = 8;

impl AsyncRequest {
    fn of(values: &[Value]) -> Self {
        let bits = values[0].as_int().unwrap_or(0);
        let mode = match bits & 3 {
            1 => Resume::Return,
            2 => Resume::Throw,
            _ => Resume::Next,
        };
        let held = ObjectId::from_raw(values[2].as_handle());
        let asker = if bits & ASKED_BY_BODY == 0 {
            Asker::Promise(held)
        } else {
            Asker::Body {
                body: held,
                generator: bits & ASKED_BY_GENERATOR != 0,
            }
        };
        Self {
            mode,
            value: values[1],
            asker,
        }
    }

    fn values(self) -> [Value; REQUEST] {
        let mode = match self.mode {
            Resume::Next => 0,
            Resume::Return => 1,
            Resume::Throw => 2,
        };
        let (bits, held) = match self.asker {
            Asker::Promise(promise) => (mode, promise),
            Asker::Body { body, generator } => (
                mode | ASKED_BY_BODY | if generator { ASKED_BY_GENERATOR } else { 0 },
                body,
            ),
        };
        [Value::int(bits), self.value, Value::object(held.raw())]
    }
}

/// What waits for the answer to the front request of an async generator's queue.
///
/// The promise its caller was handed, or the body that asked directly. An async stack trace goes on
/// from the generator's frame there.
pub(crate) fn head_waiter(engine: &Engine, generator: ObjectId) -> Option<super::promise::Waiter> {
    use super::promise::{Link, Waiter};
    queue_head(engine, generator).map(|request| match request.asker {
        Asker::Promise(promise) => Waiter::Promise(promise),
        Asker::Body {
            body,
            generator: true,
        } => Waiter::Body(Link::Generator(body)),
        Asker::Body {
            body,
            generator: false,
        } => Waiter::Body(Link::Await(body)),
    })
}

/// The request at the front of the queue, if there is one.
fn queue_head(engine: &Engine, generator: ObjectId) -> Option<AsyncRequest> {
    let (_, frame) = engine.generator(generator)?;
    // SAFETY: read at once, before anything writes the queue.
    let values = unsafe { frame.queued() };
    (values.len() >= REQUEST).then(|| AsyncRequest::of(&values[..REQUEST]))
}

/// Puts a request at the back of the queue, doubling a full cell.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn queue_push(engine: &mut Engine, generator: ObjectId, request: AsyncRequest) {
    let Some((flags, frame)) = engine.generator(generator) else {
        return;
    };
    let first = frame.queue();
    let (length, room) = if first.is_null() {
        (0, 0)
    } else {
        // SAFETY: as `queued`.
        let header = unsafe { first.cast::<u64>().sub(1).read() };
        (header as u32 as usize, (header >> 32) as usize)
    };
    let first = if length + REQUEST <= room {
        first
    } else {
        let room = (room * 2).max(REQUEST);
        let fresh = engine
            .runs
            .with(|runs| runs.alloc(length as u64 | (room as u64) << 32))
            .as_ptr();
        if length > 0 {
            // SAFETY: the old run holds `length` values and the fresh one has room for more.
            unsafe { std::ptr::copy_nonoverlapping(first, fresh, length) };
        }
        frame.set_queue(fresh);
        fresh
    };
    // SAFETY: the run has room for a request past its length, and it is this generator's alone.
    unsafe {
        std::ptr::copy_nonoverlapping(request.values().as_ptr(), first.add(length), REQUEST);
        let header = first.cast::<u64>().sub(1);
        *header = (*header & !u64::from(u32::MAX)) | (length + REQUEST) as u64;
    }
    // The funnel that remembers an old generator as written, whose next walk finds the request.
    engine.set_generator_flags(generator, flags);
}

/// Takes the request at the front of the queue off it.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn queue_pop(engine: &Engine, generator: ObjectId) -> Option<AsyncRequest> {
    let (_, frame) = engine.generator(generator)?;
    let (request, left) = {
        // SAFETY: read before the queue is written below.
        let values = unsafe { frame.queued() };
        if values.len() < REQUEST {
            return None;
        }
        (AsyncRequest::of(&values[..REQUEST]), values.len() - REQUEST)
    };
    let first = frame.queue();
    // SAFETY: the run's values past the first request move down over it. The length goes down to
    // match, and a queue is a handful of requests at most.
    unsafe {
        std::ptr::copy(first.add(REQUEST), first, left);
        let header = first.cast::<u64>().sub(1);
        *header = (*header & !u64::from(u32::MAX)) | left as u64;
    }
    Some(request)
}

/// `next`, `return` and `throw`, queuing the question and asking the body if it is free.
fn enqueue(engine: &mut Engine, this: Value, sent: Value, mode: Resume) -> Value {
    let promise = new_promise(engine);
    // It outlives a call into JavaScript, the body being resumed, or a settle, and is nowhere the
    // collector looks until then.
    engine.root_object(promise);
    let answer = Value::object(promise.raw());

    let Some(generator) = async_generator_of(engine, this) else {
        let method = match mode {
            Resume::Next => "[AsyncGenerator].prototype.next",
            Resume::Return => "[AsyncGenerator].prototype.return",
            Resume::Throw => "[AsyncGenerator].prototype.throw",
        };
        let shown = engine.describe(this);
        let error = engine.new_type_error(
            crate::message::Message::IncompatibleMethodReceiver,
            &[method, &shown],
        );
        reject_promise(engine, promise, error);
        return answer;
    };
    let state = state_of(engine, generator);

    // A `throw` at a generator that has not started kills it without running the body, and then
    // behaves like a `throw` at a finished one.
    let state = if mode == Resume::Throw && state == State::Start {
        engine.finish_generator(generator);
        State::Completed
    } else {
        state
    };

    match (mode, state) {
        // A finished generator answers `next` and rethrows a `throw` without the queue, but
        // `return` still awaits its argument before answering.
        (Resume::Next, State::Completed) => {
            let result = engine.iter_result(Value::UNDEFINED, true);
            resolve_promise(engine, promise, result);
            return answer;
        }
        (Resume::Throw, State::Completed) => {
            reject_promise(engine, promise, sent);
            return answer;
        }
        _ => {}
    }

    queue_push(
        engine,
        generator,
        AsyncRequest {
            mode,
            value: sent,
            asker: Asker::Promise(promise),
        },
    );

    match (mode, state) {
        // A `return` at a generator that has not started, or has finished, never runs the body, it
        // waits for its own argument and then reports.
        (Resume::Return, State::Start | State::Completed) => {
            engine.finish_generator(generator);
            await_return(engine, generator);
        }
        (_, State::Start | State::SuspendedYield) => {
            let request = queue_head(engine, generator).expect("just pushed");
            resume(engine, generator, request.mode, request.value);
        }
        // Busy, the body will find this in the queue when it next reaches a `yield`.
        _ => {}
    }
    answer
}

/// `AsyncGeneratorAwaitReturn`, wait for a `return()`'s own argument, then answer with it.
fn await_return(engine: &mut Engine, generator: ObjectId) {
    let Some(request) = queue_head(engine, generator) else {
        return;
    };
    set_flag(engine, generator, Flags::AWAITING_RETURN, true);
    engine.root_object(generator);
    let waited = resolved_with(engine, request.value);
    engine.root(waited);
    let object = ObjectId::from_raw(waited.as_handle());
    let held = Value::object(generator.raw());
    // `PerformPromiseThen`, not `then`, so `Await` makes no promise, looks up no species and takes
    // no extra turn, as a program counting `constructor` reads can see.
    perform_then_own(
        engine,
        object,
        held,
        Own::ReturnDone,
        held,
        Own::ReturnFailed,
        Value::UNDEFINED,
        Value::UNDEFINED,
        ObjectId::NONE,
    );
}

/// What the two callbacks above do, answering the `return` and then the next request.
fn settle_return(engine: &mut Engine, generator: ObjectId, value: Value, threw: bool) {
    let Some(generator) = async_generator_of(engine, Value::object(generator.raw())) else {
        return;
    };
    set_flag(engine, generator, Flags::AWAITING_RETURN, false);
    engine.finish_generator(generator);
    complete_step(engine, generator, value, true, threw);
    drain(engine, generator);
}

/// `AsyncGeneratorDrainQueue`, answer everything still waiting on a generator that has finished.
fn drain(engine: &mut Engine, generator: ObjectId) {
    loop {
        let Some(request) = queue_head(engine, generator) else {
            return;
        };
        match request.mode {
            // A `return` still has to wait for its argument, so the draining stops here and
            // continues from the callback.
            Resume::Return => {
                await_return(engine, generator);
                return;
            }
            Resume::Throw => complete_step(engine, generator, request.value, true, true),
            Resume::Next => complete_step(engine, generator, Value::UNDEFINED, true, false),
        }
    }
}

/// `AsyncGeneratorCompleteStep`, take the question off the front and answer it.
fn complete_step(engine: &mut Engine, generator: ObjectId, value: Value, done: bool, threw: bool) {
    let Some(request) = queue_pop(engine, generator) else {
        return;
    };
    let answer = if threw {
        value
    } else {
        engine.iter_result(value, done)
    };
    let promise = match request.asker {
        Asker::Promise(promise) => promise,
        Asker::Body { body, generator } => {
            match answer_body(engine, body, generator, answer, threw) {
                Some(promise) => promise,
                None => return,
            }
        }
    };
    // Settled directly, being the intrinsic promise made for this, as its resolving functions
    // would. `iter_result`'s object is still resolved, not fulfilled outright.
    if threw {
        reject_promise(engine, promise, answer);
    } else {
        resolve_promise(engine, promise, answer);
    }
}

/// The answer to a body that asked directly ([`ask_for_await`]), queued as its promise would.
///
/// Where the promise could be observed, it is made after all and returned for the caller to settle,
/// so a body still inside its ask finds it settled ([`Engine::answered_early`]).
fn answer_body(
    engine: &mut Engine,
    body: ObjectId,
    generator: bool,
    answer: Value,
    threw: bool,
) -> Option<ObjectId> {
    let waiting = engine
        .generator(body)
        .is_some_and(|(flags, _)| flags.running() == Running::Suspended);
    let (resumes, throws) = if generator {
        (Own::GeneratorResume, Own::GeneratorThrow)
    } else {
        (Own::Resume, Own::Throw)
    };
    let plain = !threw
        && answer.is_object()
        && engine.plain_iter_result(ObjectId::from_raw(answer.as_handle()));
    if !waiting && plain {
        // Held as the promise below is, the queue behind this request is still to be answered.
        engine.root(answer);
        engine.answered_early = ObjectId::from_raw(answer.as_handle());
        // Tells compiled code that the realm's `Promise` is as made, so its `await`s may queue
        // their own resumes, as an `await` of the replaced promise would have.
        super::promise::arm_plain(engine);
        return None;
    }
    if waiting && (threw || plain) {
        engine.push_job(crate::engine::Job::Reaction {
            handler: Value::object(body.raw()),
            own: if threw { throws } else { resumes },
            resolve: Value::UNDEFINED,
            reject: Value::UNDEFINED,
            target: ObjectId::NONE,
            value: answer,
            rejecting: threw,
        });
        return None;
    }
    // The answer is a Rust local across the allocation below, and what settling it reads may run a
    // getter.
    engine.root(answer);
    let promise = new_promise(engine);
    engine.root_object(promise);
    if waiting {
        let held = Value::object(body.raw());
        perform_then_own(
            engine,
            promise,
            held,
            resumes,
            held,
            throws,
            Value::UNDEFINED,
            Value::UNDEFINED,
            ObjectId::NONE,
        );
    } else {
        engine.answered_early = promise;
    }
    Some(promise)
}

/// `for await`'s step, asking one of the realm's async generators directly.
///
/// The answer reaches the body at the step's `Await` while the promise is unobservable
/// ([`Protected`]), else `None` ([`answer_body`]).
///
/// [`Protected`]: crate::realm::Protected
pub(crate) fn ask_for_await(
    engine: &mut Engine,
    body: ObjectId,
    iterator: Value,
    next: Value,
) -> Option<Value> {
    use crate::realm::Protected;
    if next != Value::object(engine.realm.async_generator_next.raw())
        || engine.on_promise.is_some()
        || !engine.untouched(Protected::PromiseConstructor)
        || !engine.untouched(Protected::PromiseSpecies)
    {
        return None;
    }
    // Near the end of the stack the ordinary call is what reports it, where it always has.
    if body.is_none() || engine.generator(body).is_none() || !engine.stack_left() {
        return None;
    }
    let generator = async_generator_of(engine, iterator)?;
    let state = state_of(engine, generator);
    if state == State::Completed {
        return None;
    }
    let asker = Asker::Body {
        body,
        generator: async_generator_of(engine, Value::object(body.raw())).is_some(),
    };
    queue_push(
        engine,
        generator,
        AsyncRequest {
            mode: Resume::Next,
            value: Value::UNDEFINED,
            asker,
        },
    );
    // What the run below roots is held until it returns, as a native's is until it returns.
    let depth = engine.roots.len();
    // An ask inside the run below keeps its own early answer to itself.
    let outer = std::mem::replace(&mut engine.answered_early, ObjectId::NONE);
    // A generator stopped at a `yield`, or not started, has nothing else in its queue, this is the
    // question at the front, and the body takes it up now.
    if matches!(state, State::Start | State::SuspendedYield) {
        resume(engine, generator, Resume::Next, Value::UNDEFINED);
    }
    let early = std::mem::replace(&mut engine.answered_early, outer);
    engine.roots.truncate(depth);
    Some(if early.is_some() {
        Value::object(early.raw())
    } else {
        Value::ANSWER_COMING
    })
}

/// `AsyncGeneratorResume`, and everything that follows from it.
///
/// One turn of the body, then a decision by why it stopped. An `await` resolves its value, and a
/// `yield` answers the front request and takes the next without the job queue.
fn resume(engine: &mut Engine, generator: ObjectId, mode: Resume, sent: Value) {
    let mut mode = mode;
    let mut sent = sent;
    loop {
        set_flag(engine, generator, Flags::AWAITING, false);
        let resumed = engine.resume_generator(generator, sent, mode);
        match stopped(engine, generator, resumed) {
            Some((next, value)) => (mode, sent) = (next, value),
            None => return,
        }
    }
}

/// What a turn of the body came to, acted on.
///
/// A step answered at a `yield` or the end, a wait begun at an `await`, and any request to take up
/// straight away.
fn stopped(
    engine: &mut Engine,
    generator: ObjectId,
    resumed: JsResult<(Value, Suspend)>,
) -> Option<(Resume, Value)> {
    match resumed {
        // The body finished. Its return value answers the question in hand, and anything
        // behind it is answered as if the generator had always been finished.
        Ok((value, Suspend::Done)) => {
            complete_step(engine, generator, value, true, false);
            drain(engine, generator);
            None
        }
        // An `await`, nobody is told anything. The value is resolved and the body comes back when
        // it settles.
        Ok((value, Suspend::Await)) => {
            // The `Await` after a `for await` step that asked directly, the answer comes to this
            // body by itself ([`ask_for_await`]).
            if value == Value::ANSWER_COMING {
                set_flag(engine, generator, Flags::AWAITING, true);
                return None;
            }
            // A value no `then` can be read off is resumed in its one job without a promise, as
            // `drive` does for async functions ([`Engine::never_thenable`]).
            if engine.on_promise.is_none() && engine.never_thenable(value) {
                set_flag(engine, generator, Flags::AWAITING, true);
                engine.push_yield_resume(generator, value);
                return None;
            }
            // A promise that has already been fulfilled is one job as well
            // ([`await_fulfilled`]).
            if crate::builtins::promise::await_fulfilled(
                engine,
                generator,
                value,
                Own::GeneratorResume,
            ) {
                set_flag(engine, generator, Flags::AWAITING, true);
                return None;
            }
            // `Await` begins with `? PromiseResolve(%Promise%, value)`, and the `?` throws at
            // the `await` rather than out of the generator. What wraps a value has the request's
            // promise as parent for a host that watches, as V8 tells it.
            let outer = if engine.on_promise.is_some() {
                asked_promise(engine, generator)
            } else {
                ObjectId::NONE
            };
            let waited = match crate::builtins::promise::awaited_promise(engine, value, outer) {
                Ok(waited) => waited,
                Err(error) => return Some((Resume::Throw, error)),
            };
            set_flag(engine, generator, Flags::AWAITING, true);
            wait(engine, generator, waited);
            None
        }
        // A `yield`, the answer to the question in hand. An async generator never hands out a
        // result object as it is, its `yield*` waits for each value and yields that.
        Ok((value, Suspend::Yield | Suspend::YieldResult | Suspend::Start)) => {
            complete_step(engine, generator, value, false, false);
            // Someone asked again while the body ran, so it carries straight on, as the
            // specification requires, since a turn of the queue here would be visible.
            queue_head(engine, generator).map(|request| (request.mode, request.value))
        }
        Err(error) => {
            engine.finish_generator(generator);
            complete_step(engine, generator, error, true, true);
            drain(engine, generator);
            None
        }
    }
}

/// A resume the jobs thunk made, finished with its body's `outcome` or its error.
///
/// Followed through as [`resume`] follows its own.
pub(crate) fn resumed_by_thunk(engine: &mut Engine, generator: ObjectId, outcome: JsResult) {
    let depth = engine.roots.len();
    engine.root_object(generator);
    let (Ok(value) | Err(value)) = &outcome;
    engine.root(*value);
    let resumed = engine.resumed(generator, outcome);
    if let Some((mode, sent)) = stopped(engine, generator, resumed) {
        resume(engine, generator, mode, sent);
    }
    engine.roots.truncate(depth);
}

/// A `for await` step's resume from compiled code, followed through as [`ask_for_await`] does.
///
/// It leaves for the step's `Await` the answer coming, or the promise an early answer was put in.
pub(crate) fn asked_by_code(engine: &mut Engine, generator: ObjectId, outcome: JsResult) -> Value {
    let outer = std::mem::replace(&mut engine.answered_early, ObjectId::NONE);
    resumed_by_thunk(engine, generator, outcome);
    let early = std::mem::replace(&mut engine.answered_early, outer);
    if early.is_some() {
        Value::object(early.raw())
    } else {
        Value::ANSWER_COMING
    }
}

/// Whether `object` is an async generator, its body a generator's, and async.
pub(crate) fn is_async_generator(engine: &Engine, object: ObjectId) -> bool {
    async_generator_of(engine, Value::object(object.raw())).is_some()
}

/// An `await` inside an async generator, resolving the value and returning with the answer.
///
/// `PerformPromiseThen`, as `Await` is specified, not `then`, so `constructor` is read once. The
/// two reactions are the engine's own.
fn wait(engine: &mut Engine, generator: ObjectId, waited: Value) {
    engine.root(waited);
    let object = ObjectId::from_raw(waited.as_handle());
    let held = Value::object(generator.raw());
    // V8's throwaway promise, the awaited one its parent, made only for a host that watches.
    let token = if engine.on_promise.is_some() {
        let token = crate::builtins::promise::new_promise_from(engine, object);
        engine.root_object(token);
        token
    } else {
        ObjectId::NONE
    };
    perform_then_own(
        engine,
        object,
        held,
        Own::GeneratorResume,
        held,
        Own::GeneratorThrow,
        Value::UNDEFINED,
        Value::UNDEFINED,
        token,
    );
}

/// The promise of the request in hand, which V8 makes the parent of what an `await` wraps.
fn asked_promise(engine: &Engine, generator: ObjectId) -> ObjectId {
    match queue_head(engine, generator).map(|request| request.asker) {
        Some(Asker::Promise(promise)) => promise,
        _ => ObjectId::NONE,
    }
}

/// The engine's own reactions for an async generator, in place of function objects. See [`Own`].
pub(crate) fn own_reaction(engine: &mut Engine, own: Own, generator: ObjectId, value: Value) {
    match own {
        Own::GeneratorResume => continue_after_await(engine, generator, value, Resume::Next),
        Own::GeneratorThrow => continue_after_await(engine, generator, value, Resume::Throw),
        Own::ReturnDone => settle_return(engine, generator, value, false),
        Own::ReturnFailed => settle_return(engine, generator, value, true),
        Own::Handler | Own::Resume | Own::Throw | Own::Element | Own::ElementRejected => {}
    }
}

/// The body of those two callbacks.
fn continue_after_await(engine: &mut Engine, generator: ObjectId, value: Value, mode: Resume) {
    let Some(generator) = async_generator_of(engine, Value::object(generator.raw())) else {
        return;
    };
    // A `yield` whose value has arrived stops again at once without entering the body
    // ([`Engine::stop_at_yield_after_await`]), answered as `resume` answers a `yield`.
    if mode == Resume::Next && engine.stop_at_yield_after_await(generator) {
        // Compiled code queued this one, the next the jobs thunk answers finds what it reads.
        engine.note_yield_world();
        complete_step(engine, generator, value, false, false);
        if let Some(request) = queue_head(engine, generator) {
            resume(engine, generator, request.mode, request.value);
        }
        return;
    }
    resume(engine, generator, mode, value);
}
