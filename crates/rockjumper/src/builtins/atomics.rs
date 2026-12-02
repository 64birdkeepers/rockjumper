// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `SharedArrayBuffer` and `Atomics`.
//!
//! A shared buffer's bytes are [`SharedCells`], which never move and are
//! reached only atomically. The operations are the machine's sequentially consistent atomics, and a
//! wait joins a list every agent of the cluster shares, wasm's `memory.atomic.wait` included. All
//! but `wait` work on an ordinary `ArrayBuffer` too.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::shared::{Rmw, SharedBuffer, SharedCells};
use crate::heap::table::{Buffer, Bytes, ElementKind, Internal, View};
use crate::message::Message;
use crate::realm::WellKnown;
use crate::value::Value;

use super::typed::{
    MAX_BYTE_LENGTH, array_buffer_length, buffer_index, byte_count, incompatible,
    max_length_option, max_past_limit, relative_index,
};

/// Builds `SharedArrayBuffer` and `Atomics`.
pub(super) fn install(engine: &mut Engine) {
    shared_array_buffer(engine);
    atomics(engine);
}

/// The bytes behind a value, when it is a *shared* buffer.
fn shared_index(engine: &Engine, value: Value) -> Option<u32> {
    let index = buffer_index(engine, value)?;
    engine
        .buffer(index)
        .filter(|buffer| buffer.shared)
        .map(|_| index)
}

fn shared_array_buffer(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    let constructor = engine.make_constructor("SharedArrayBuffer", 1, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_self_building_construct(constructor, |engine, _, args| {
        // `ToIndex` only, a length past what this engine can hold is refused after the object is
        // made, which a `new.target` whose `prototype` throws can tell.
        let length = array_buffer_length(engine, Engine::arg(args, 0))?;
        let max = max_length_option(engine, Engine::arg(args, 1))?;
        if let Some(max) = max
            && length > max
        {
            return engine.throw_range_error(Message::InvalidArrayBufferMaxLength, &[]);
        }
        let object = engine.new_object(engine.realm.shared_array_buffer_prototype);
        engine.retarget(object)?;
        if length as f64 > MAX_BYTE_LENGTH || max.is_some_and(max_past_limit) {
            return engine.throw_range_error(Message::InvalidArrayBufferLength, &[]);
        }
        // A growable buffer reserves its maximum and commits what it has, so its bytes never move,
        // the host's per-buffer limit bounding the maximum.
        crate::builtins::typed::within_limit(engine, max.unwrap_or(length))?;
        crate::builtins::typed::within_budget(engine, length)?;
        let Some(cells) = SharedCells::new(length, max.unwrap_or(length)) else {
            return engine.throw_range_error(Message::ArrayBufferAllocationFailed, &[]);
        };
        let bytes = Bytes::Shared {
            cells: std::sync::Arc::new(cells),
            length: max.is_none().then_some(length),
        };
        let buffer = Buffer {
            bytes,
            detached: false,
            max_length: max,
            shared: true,
            immutable: false,
            wasm_memory: false,
            detach_key: Value::UNDEFINED,
            owner: object,
            realm: engine.realm_index,
            kind: ElementKind::Raw,
        };
        let index = engine.alloc_internal(Internal::Buffer(buffer));
        engine.attach_internal(object, index);
        Ok(Value::object(object.raw()))
    });
    engine.realm.shared_array_buffer_prototype = prototype;
    engine.realm.shared_array_buffer_constructor = constructor;
    engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.to_string_tag(prototype, "SharedArrayBuffer");

    engine.getter(prototype, "byteLength", |engine, this, _| {
        let Some(index) = shared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get SharedArrayBuffer.prototype.byteLength",
                this,
            ));
        };
        let length = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        Ok(Value::from(length))
    });
    engine.getter(prototype, "maxByteLength", |engine, this, _| {
        let Some(index) = shared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get SharedArrayBuffer.prototype.maxByteLength",
                this,
            ));
        };
        let Some(buffer) = engine.buffer(index) else {
            return Ok(Value::int(0));
        };
        let length = buffer.max_length.unwrap_or(buffer.bytes.len());
        Ok(Value::from(length))
    });
    engine.getter(prototype, "growable", |engine, this, _| {
        let Some(index) = shared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get SharedArrayBuffer.prototype.growable",
                this,
            ));
        };
        let growable = engine
            .buffer(index)
            .is_some_and(|buffer| buffer.max_length.is_some());
        Ok(Value::bool(growable))
    });
    engine.receiver_method(prototype, "grow", 1, |engine, this, args| {
        const GROW: &str = "SharedArrayBuffer.prototype.grow";
        let Some(index) = shared_index(engine, this) else {
            return Err(incompatible(engine, GROW, this));
        };
        let wanted = byte_count(
            engine,
            Engine::arg(args, 0),
            (Message::InvalidArrayBufferResizeLength, GROW),
        )?;
        // One that cannot grow is not the receiver `grow` wants.
        let Some(max) = engine.buffer(index).and_then(|buffer| buffer.max_length) else {
            return Err(incompatible(engine, GROW, this));
        };
        // `HostGrowSharedArrayBuffer`, a WebAssembly memory's buffer grows by growing the memory, a
        // whole number of pages at a time.
        if engine
            .buffer(index)
            .is_some_and(|buffer| buffer.wasm_memory)
        {
            crate::wasm::runtime::resize_memory_buffer(engine, index, wanted)?;
            return Ok(Value::UNDEFINED);
        }
        let Some(cells) = engine
            .buffer(index)
            .and_then(|buffer| buffer.bytes.shared().cloned())
        else {
            return Err(incompatible(engine, GROW, this));
        };
        // The host's limit as well, a buffer made before the host lowered it can still be asked to
        // grow past what the host now allows.
        crate::builtins::typed::within_limit(engine, wanted)?;
        crate::builtins::typed::within_budget(engine, wanted.saturating_sub(cells.len()))?;
        // Only ever bigger, compared with the length under the lock that grows it, another agent
        // may be growing it at this moment, or already reading what is there.
        if wanted > max || cells.grow_to(wanted).is_none() {
            return engine.throw_range_error(Message::InvalidArrayBufferResizeLength, &[GROW]);
        }
        engine.buffer_changed(index);
        Ok(Value::UNDEFINED)
    });
    engine.free_method(prototype, "slice", 2, |engine, this, args| {
        let Some(index) = shared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "SharedArrayBuffer.prototype.slice",
                this,
            ));
        };
        let length = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        let from = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let to = relative_index(engine, Engine::arg(args, 1), length, length)?;
        let count = to.saturating_sub(from);
        let target = super::typed::buffer_species_create(
            engine,
            this,
            count,
            true,
            "SharedArrayBuffer.prototype.slice",
        )?;
        let taken = engine
            .buffer(index)
            .map_or_default(|buffer| buffer.bytes.slice(from, to));
        if let Some(buffer) = engine.buffer_mut(target) {
            buffer.bytes.put(0, &taken);
        }
        Ok(engine.buffer_object(target))
    });
    engine.global_property("SharedArrayBuffer", Value::object(constructor.raw()));
}

fn atomics(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;
    let atomics = engine.new_object(object_prototype);
    engine.to_string_tag(atomics, "Atomics");

    engine.method(atomics, "add", 3, |engine, _, args| {
        modify(engine, args, Rmw::Add)
    });
    engine.method(atomics, "and", 3, |engine, _, args| {
        modify(engine, args, Rmw::And)
    });
    engine.method(atomics, "exchange", 3, |engine, _, args| {
        modify(engine, args, Rmw::Exchange)
    });
    engine.method(atomics, "or", 3, |engine, _, args| {
        modify(engine, args, Rmw::Or)
    });
    engine.method(atomics, "sub", 3, |engine, _, args| {
        modify(engine, args, Rmw::Sub)
    });
    engine.method(atomics, "xor", 3, |engine, _, args| {
        modify(engine, args, Rmw::Xor)
    });

    engine.free_method(atomics, "load", 2, |engine, _, args| {
        let (view, at) = validate(
            engine,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
            false,
        )?;
        // Coercing the index could have run a `valueOf` that detached the buffer.
        revalidate(engine, view, at)?;
        Ok(read(engine, view, at))
    });
    engine.method(atomics, "store", 3, |engine, _, args| {
        let (view, at) = validate(
            engine,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
            true,
        )?;
        // The value is converted first and handed back *as converted*, which is what makes
        // `Atomics.store(ta, 0, "3")` answer with the number three rather than the string.
        let given = Engine::arg(args, 2);
        let (bits, answer) = convert(engine, view, given)?;
        revalidate(engine, view, at)?;
        write(engine, view, at, bits);
        Ok(answer)
    });
    engine.method(atomics, "compareExchange", 4, |engine, _, args| {
        let (view, at) = validate(
            engine,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            false,
            true,
        )?;
        let (expected, _) = convert(engine, view, Engine::arg(args, 2))?;
        let (replacement, _) = convert(engine, view, Engine::arg(args, 3))?;
        revalidate(engine, view, at)?;
        // Compared as the stored bytes, so `-0` and `0` are one value, under the same hold that
        // writes, or the exchange would not be atomic.
        let wanted = truncate(view.kind, expected);
        let held = compare_exchange(engine, view, at, wanted, replacement);
        Ok(from_bits(engine, view, held))
    });
    engine.free_method(atomics, "isLockFree", 1, |engine, _, args| {
        let size = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        // The four widths this machine does in one instruction. It is a *constant* answer, the
        // specification requires that two calls with the same argument agree forever.
        Ok(Value::bool(matches!(size as i64, 1 | 2 | 4 | 8)))
    });
    engine.free_method(atomics, "pause", 0, |engine, _, args| {
        let count = Engine::arg(args, 0);
        if !count.is_undefined() {
            // A whole number and nothing else, not a string that looks like one, not a fraction,
            // and not something with a `valueOf`, the argument is looked at, never converted.
            let whole = count.is_number() && {
                let number = count.as_number();
                number.is_finite() && number.trunc() == number
            };
            if !whole {
                return engine.throw_type_error(
                    Message::ArgumentIsNotUndefinedOrInteger,
                    &["Atomics.pause"],
                );
            }
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(atomics, "wait", 4, |engine, _, args| {
        let view = validate_array(engine, Engine::arg(args, 0), true, false)?;
        if !engine
            .buffer(view.buffer)
            .is_some_and(|buffer| buffer.shared)
        {
            let shown = engine.describe(args[0]);
            return engine.throw_type_error(Message::NotSharedTypedArray, &[&shown]);
        }
        // `[[CanBlock]]`, an agent whose thread must not stop, a browser's main thread, is refused
        // before anything is read.
        if !engine.can_block {
            return engine.throw_type_error(Message::AtomicsOperationNotAllowed, &["Atomics.wait"]);
        }
        let at = validate_access(engine, view, Engine::arg(args, 1))?;
        let (expected, _) = convert(engine, view, Engine::arg(args, 2))?;
        let timeout = engine.to_number(Engine::arg(args, 3))?;
        revalidate(engine, view, at)?;
        let millis = if timeout.is_nan() {
            f64::INFINITY
        } else {
            timeout.max(0.0)
        };
        let Some(signal) = park(engine, view, at, expected, None, None) else {
            return Ok(engine.string_value("not-equal"));
        };
        // A termination meanwhile takes the waiter off the list before the program stops.
        if millis > 0.0
            && let Err(stopped) = wait_serving(engine, &signal, millis)
        {
            unpark_all(std::slice::from_ref(&signal));
            return Err(stopped);
        }
        let woken = unpark(&signal);
        Ok(engine.string_value(if woken { "ok" } else { "timed-out" }))
    });
    engine.method(atomics, "waitAsync", 4, |engine, _, args| {
        let view = validate_array(engine, Engine::arg(args, 0), true, false)?;
        if !engine
            .buffer(view.buffer)
            .is_some_and(|buffer| buffer.shared)
        {
            let shown = engine.describe(args[0]);
            return engine.throw_type_error(Message::NotSharedTypedArray, &[&shown]);
        }
        let at = validate_access(engine, view, Engine::arg(args, 1))?;
        let (expected, _) = convert(engine, view, Engine::arg(args, 2))?;
        let timeout = engine.to_number(Engine::arg(args, 3))?;
        revalidate(engine, view, at)?;
        let held = load_bits(engine, view, at);
        let millis = if timeout.is_nan() {
            f64::INFINITY
        } else {
            timeout.max(0.0)
        };
        let text = if held != truncate(view.kind, expected) {
            "not-equal"
        } else if millis <= 0.0 {
            "timed-out"
        } else {
            // The answer is not known yet, so the waiter joins the cluster's list and a later
            // `notify` says "ok" or the deadline "timed-out".
            let waker = engine.waiter_waker.clone();
            let notified = Some(std::sync::Arc::clone(&engine.waiters_woken));
            let Some(signal) = park(engine, view, at, expected, waker, notified) else {
                let answer = engine.string_value("not-equal");
                return wait_async_answer(engine, false, answer);
            };
            let promise = super::new_promise_for_host(engine);
            let deadline = millis
                .is_finite()
                .then(|| crate::os::time::Instant::now() + crate::runtime::after(millis));
            let key = wait_key(engine, view, at).unwrap_or_default();
            let memory = engine
                .buffer(view.buffer)
                .and_then(|buffer| buffer.bytes.shared())
                .cloned();
            engine.waiters.push(crate::engine::Waiter {
                signal,
                promise,
                deadline,
                key,
                memory,
            });
            if let Some(deadline) = deadline {
                engine.waiters_due =
                    Some(engine.waiters_due.map_or(deadline, |due| due.min(deadline)));
            }
            engine.owe_between_jobs();
            return wait_async_answer(engine, true, Value::object(promise.raw()));
        };
        let answer = engine.string_value(text);
        wait_async_answer(engine, false, answer)
    });
    engine.method(atomics, "notify", 3, |engine, _, args| {
        let (view, at) = validate(
            engine,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
            true,
            false,
        )?;
        let count = Engine::arg(args, 2);
        let count = if count.is_undefined() {
            f64::INFINITY
        } else {
            engine.to_integer_or_infinity(count)?.max(0.0)
        };
        // A buffer nobody else can see has nobody waiting on it, whatever happened to it while
        // the index was being coerced.
        if !engine
            .buffer(view.buffer)
            .is_some_and(|buffer| buffer.shared)
        {
            return Ok(Value::int(0));
        }
        let Some(key) = wait_key(engine, view, at) else {
            return Ok(Value::int(0));
        };
        Ok(Value::from(wake(key, count)))
    });
    engine.global_property("Atomics", Value::object(atomics.raw()));
}

/// `ValidateIntegerTypedArray`, the array itself, before anything is coerced.
///
/// # Errors
/// A `TypeError` for anything that is not an integer typed array, `wait` narrows that further to
/// the two the specification allows it on, for one whose buffer has gone, and for one whose bytes
/// can never change.
fn validate_array(
    engine: &mut Engine,
    target: Value,
    waiting: bool,
    writing: bool,
) -> JsResult<View> {
    // The refusals name the value, in the words of the kinds the operation takes.
    let refuse = |engine: &mut Engine| -> JsResult<View> {
        let message = if waiting {
            Message::NotInt32OrBigInt64TypedArray
        } else {
            Message::NotIntegerTypedArray
        };
        let shown = engine.describe(target);
        engine.throw_type_error(message, &[&shown])
    };
    if !target.is_object() {
        return refuse(engine);
    }
    let object = ObjectId::from_raw(target.as_handle());
    let Some(view) = engine.typed_array_of(object) else {
        return refuse(engine);
    };
    let allowed = if waiting {
        matches!(view.kind, ElementKind::Int32 | ElementKind::BigInt64)
    } else {
        matches!(
            view.kind,
            ElementKind::Int8
                | ElementKind::Uint8
                | ElementKind::Int16
                | ElementKind::Uint16
                | ElementKind::Int32
                | ElementKind::Uint32
                | ElementKind::BigInt64
                | ElementKind::BigUint64
        )
    };
    if !allowed {
        return refuse(engine);
    }
    if engine.view_out_of_bounds(view) {
        // Named, `Atomics.load`, the operation running.
        let method = format!("Atomics.{}", engine.name_of_function(engine.running_native));
        return engine.throw_type_error(Message::TypedArrayValidateErrorOperation, &[&method]);
    }
    // Bytes that can never change cannot be written atomically either, and the refusal comes
    // before the index and the value are asked for anything. Reading them is fine.
    if writing
        && engine
            .buffer(view.buffer)
            .is_some_and(|buffer| buffer.immutable)
    {
        return engine.throw_type("this buffer is immutable");
    }
    Ok(view)
}

/// `ValidateAtomicAccess`, the index, against the length as it was *before* the index was coerced.
///
/// # Errors
/// A `RangeError` for an index outside the array, and whatever coercing it throws.
fn validate_access(engine: &mut Engine, view: View, index: Value) -> JsResult<usize> {
    let length = engine.view_length(view);
    let requested = engine.to_integer_or_infinity(index)?;
    if requested < 0.0 || requested >= length as f64 {
        return engine.throw_range_error(Message::InvalidAtomicAccessIndex, &[]);
    }
    Ok(requested as usize)
}

/// `RevalidateAtomicAccess`, where the array ends after a conversion that may have changed it.
///
/// A `TypeError` where the buffer is gone, a `RangeError` where the index is past what is left.
///
/// # Errors
/// As said.
fn revalidate(engine: &mut Engine, view: View, at: usize) -> JsResult<()> {
    if engine.view_out_of_bounds(view) {
        let method = format!("Atomics.{}", engine.name_of_function(engine.running_native));
        return engine.throw_type_error(Message::TypedArrayValidateErrorOperation, &[&method]);
    }
    if at >= engine.view_length(view) {
        return engine.throw_range_error(Message::InvalidAtomicAccessIndex, &[]);
    }
    Ok(())
}

/// Both halves, for the operations that do them together.
///
/// # Errors
/// As the two halves.
fn validate(
    engine: &mut Engine,
    target: Value,
    index: Value,
    waiting: bool,
    writing: bool,
) -> JsResult<(View, usize)> {
    let view = validate_array(engine, target, waiting, writing)?;
    let at = validate_access(engine, view, index)?;
    Ok((view, at))
}

/// The value at an index, as the language sees it.
fn read(engine: &mut Engine, view: View, at: usize) -> Value {
    let bits = load_bits(engine, view, at);
    from_bits(engine, view, bits)
}

/// One read-modify-write.
fn modify(engine: &mut Engine, args: &[Value], op: Rmw) -> JsResult {
    let (view, at) = validate(
        engine,
        Engine::arg(args, 0),
        Engine::arg(args, 1),
        false,
        true,
    )?;
    let (given, _) = convert(engine, view, Engine::arg(args, 2))?;
    revalidate(engine, view, at)?;
    // One indivisible step for the read and the write both, two agents adding one to the same word
    // must not both read what was there and both write one more than it.
    let held = read_modify_write(engine, view, at, op, given);
    Ok(from_bits(engine, view, held))
}

/// The argument as the bits this array stores and as the value the operation answers.
fn convert(engine: &mut Engine, view: View, value: Value) -> JsResult<(u64, Value)> {
    if view.kind.is_big() {
        let number = engine.to_bigint(value)?;
        // The low sixty-four bits, whatever the number's size or sign, what the array stores.
        let bits = number.low_u64();
        let held = engine.new_bigint(&number);
        return Ok((bits, held));
    }
    let number = engine.to_integer_or_infinity(value)?;
    // The integer modulo the width, every one of these arrays 32 bits or narrower. A cast saturates,
    // so an infinity or a value past `2^63` would store all ones.
    let bits = u64::from(crate::numeric::to_uint32(number));
    // `𝔽(v)` of the mathematical value, there is no negative zero among those.
    Ok((bits, Value::number(number + 0.0)))
}

/// The bytes at an index, zero-extended, a sequentially consistent load when they are shared.
fn load_bits(engine: &Engine, view: View, at: usize) -> u64 {
    let width = view.kind.width();
    let start = view.offset + at * width;
    let Some(buffer) = engine.buffer(view.buffer) else {
        return 0;
    };
    if let Some(cells) = buffer.bytes.shared() {
        return cells.atomic_load(start, width).unwrap_or(0);
    }
    u64::from_le_bytes(buffer.bytes.word(start, width))
}

/// Applies `op` with `given` to the element at an index, answering what was there.
///
/// On shared bytes the machine's own read-modify-write, since agents run on real threads.
fn read_modify_write(engine: &mut Engine, view: View, at: usize, op: Rmw, given: u64) -> u64 {
    let width = view.kind.width();
    let start = view.offset + at * width;
    let Some(buffer) = engine.buffer_mut(view.buffer) else {
        return 0;
    };
    if let Some(cells) = buffer.bytes.shared() {
        return cells.rmw(start, width, op, given).unwrap_or(0);
    }
    replace(&mut buffer.bytes, start, width, |held| {
        Some(op.apply(held, given))
    })
}

/// Stores `replacement` at an index if what is there is `expected`. Answers with what was there.
fn compare_exchange(
    engine: &mut Engine,
    view: View,
    at: usize,
    expected: u64,
    replacement: u64,
) -> u64 {
    let width = view.kind.width();
    let start = view.offset + at * width;
    let Some(buffer) = engine.buffer_mut(view.buffer) else {
        return 0;
    };
    if let Some(cells) = buffer.bytes.shared() {
        return cells
            .compare_exchange(start, width, expected, replacement)
            .unwrap_or(0);
    }
    replace(&mut buffer.bytes, start, width, |held| {
        (held == expected).then_some(replacement)
    })
}

/// Reads the element at `start`, offers it to `next`, and stores what it hands back.
///
/// On bytes no other agent sees. `None` from `next` stores nothing.
fn replace(
    bytes: &mut Bytes,
    start: usize,
    width: usize,
    next: impl FnOnce(u64) -> Option<u64>,
) -> u64 {
    bytes
        .write_range(start, start + width, |slice| {
            let mut raw = [0u8; 8];
            raw[..width].copy_from_slice(slice);
            let held = u64::from_le_bytes(raw);
            // Written back as it was when nothing replaces it, a write of the whole range is what
            // `write_range` asks for.
            let stored = next(held).unwrap_or(held);
            slice.copy_from_slice(&stored.to_le_bytes()[..width]);
            held
        })
        .unwrap_or(0)
}

/// Writes them back, a sequentially consistent store when they are shared.
fn write(engine: &mut Engine, view: View, at: usize, bits: u64) {
    let width = view.kind.width();
    let start = view.offset + at * width;
    let raw = bits.to_le_bytes();
    if let Some(buffer) = engine.buffer_mut(view.buffer) {
        if let Some(cells) = buffer.bytes.shared() {
            cells.atomic_store(start, width, bits);
            return;
        }
        buffer.bytes.put(start, &raw[..width]);
    }
}

/// Only the bytes this array would have stored.
const fn truncate(kind: ElementKind, bits: u64) -> u64 {
    match kind.width() {
        1 => bits & 0xff,
        2 => bits & 0xffff,
        4 => bits & 0xffff_ffff,
        _ => bits,
    }
}

/// The bits, as the language sees them.
fn from_bits(engine: &mut Engine, view: View, bits: u64) -> Value {
    match view.kind {
        ElementKind::Int8 => Value::int(i32::from(bits as u8 as i8)),
        ElementKind::Uint8 => Value::int(i32::from(bits as u8)),
        ElementKind::Int16 => Value::int(i32::from(bits as u16 as i16)),
        ElementKind::Uint16 => Value::int(i32::from(bits as u16)),
        ElementKind::Int32 => Value::int(bits as u32 as i32),
        ElementKind::Uint32 => Value::number(f64::from(bits as u32)),
        ElementKind::BigInt64 => {
            let number = crate::heap::bigint::BigInt::from_i64(bits as i64);
            engine.new_bigint(&number)
        }
        ElementKind::BigUint64 => {
            let number = crate::heap::bigint::BigInt::from_u64(bits);
            engine.new_bigint(&number)
        }
        _ => Value::UNDEFINED,
    }
}

/// One agent waiting on one place in shared memory.
///
/// The specification's waiter list, per address rather than buffer, and process-wide, as agents
/// are.
#[derive(Debug)]
struct Waiting {
    /// The bytes by the shared allocation's address, and the byte within them.
    key: (usize, usize),
    /// Which cluster's agent is waiting, by the address of their shared counter.
    ///
    /// A host done with its agents takes their waiters off the list, or one would haunt the next
    /// allocation at that address.
    cluster: usize,
    /// What tells the waiter it was woken rather than timing out.
    signal: std::sync::Arc<Signal>,
}

/// What wakes a host's event loop from another thread for this agent's `waitAsync`.
///
/// See `Engine::set_waiter_waker`.
pub(crate) type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The half of a waiter that the notifier touches.
#[derive(Default)]
pub(crate) struct Signal {
    /// Set by `notify`, read by whoever was waiting.
    pub woken: std::sync::Mutex<bool>,
    /// What a *synchronous* wait is parked on.
    pub wake: std::sync::Condvar,
    /// What an asynchronous wait wakes, the host's loop where its host gave one.
    ///
    /// So the loop runs a checkpoint and the waiter settles, rather than polling.
    pub waker: Option<Waker>,
    /// An asynchronous wait's engine's mark that one of its waiters was woken
    /// (`Engine::waiters_woken`), so it looks over its waiters only when one may be due.
    pub notified: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl std::fmt::Debug for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signal")
            .field("woken", &self.woken)
            .field("waker", &self.waker.is_some())
            .finish_non_exhaustive()
    }
}

impl Signal {
    /// Tells whoever waits on this, a parked thread, and a host's loop.
    fn nudge(&self) {
        if let Some(notified) = &self.notified {
            notified.store(true, std::sync::atomic::Ordering::Release);
        }
        self.wake.notify_all();
        if let Some(waker) = &self.waker {
            waker();
        }
    }
}

/// Tells every wait parked in `cluster` to give up, and starts the cluster's next run.
///
/// Only that cluster's, since a woken non-thread waiter would not park again.
pub fn end_cluster(cluster: &std::sync::atomic::AtomicU64) {
    cluster.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let ended = std::ptr::from_ref(cluster) as usize;
    if let Ok(mut list) = waiters().lock() {
        for waiting in list.iter().filter(|waiting| waiting.cluster == ended) {
            waiting.signal.nudge();
        }
        list.retain(|waiting| waiting.cluster != ended);
    }
}

/// Every waiter in the agent cluster.
///
/// The lock is also what makes a wait atomic, the value is compared and the waiter is registered
/// without letting go, so a `notify` between the two, which would otherwise be lost, cannot happen.
fn waiters() -> &'static std::sync::Mutex<Vec<Waiting>> {
    static WAITERS: std::sync::OnceLock<std::sync::Mutex<Vec<Waiting>>> =
        std::sync::OnceLock::new();
    WAITERS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Wakes up to `count` agents waiting on one place, and says how many.
///
/// In waiting order, across every agent, since wasm and JavaScript waits on the same bytes share
/// the memory's list.
fn wake(key: (usize, usize), count: f64) -> u32 {
    let mut woken = 0u32;
    if let Ok(mut list) = waiters().lock() {
        for waiting in list.iter().filter(|waiting| waiting.key == key) {
            if f64::from(woken) >= count {
                break;
            }
            if let Ok(mut flag) = waiting.signal.woken.lock() {
                *flag = true;
            }
            waiting.signal.nudge();
            woken += 1;
        }
        // A woken waiter takes itself off the list. Leaving it here would let one `notify` count it
        // twice.
        let mut left = woken;
        list.retain(|waiting| {
            if waiting.key == key && left > 0 {
                left -= 1;
                return false;
            }
            true
        });
    }
    woken
}

/// `memory.atomic.notify`, waking up to `count` agents at byte `at`, and says how many.
pub(crate) fn notify_at(cells: &SharedCells, at: usize, count: u32) -> u32 {
    wake((std::ptr::from_ref(cells) as usize, at), f64::from(count))
}

/// `memory.atomic.wait32` and `wait64` at byte `at` while its `width` bytes hold `expected`.
///
/// For at most `timeout` nanoseconds, forever when negative. Answers 0 woken, 1 not equal or 2
/// timed out.
pub(crate) fn wait_at(
    engine: &Engine,
    cells: &SharedCells,
    at: usize,
    width: usize,
    expected: u64,
    timeout: i64,
) -> Option<u64> {
    if !engine.can_block {
        return None;
    }
    let key = (std::ptr::from_ref(cells) as usize, at);
    let still = || cells.atomic_load(at, width) == Some(expected);
    let Some(signal) = park_key(engine, key, still, None, None) else {
        return Some(1);
    };
    // Nanoseconds as the instruction gives them. The waiting itself is in the milliseconds every
    // other wait is in.
    let millis = if timeout < 0 {
        f64::INFINITY
    } else {
        timeout as f64 / 1_000_000.0
    };
    if millis > 0.0 {
        wait_on(
            &engine.cluster,
            engine.cluster_run,
            engine.interrupt.as_ref(),
            &signal,
            millis,
        );
    }
    // A wait the host stopped answers "timed out", the body's next check of the stop word ends it.
    Some(if unpark(&signal) { 0 } else { 2 })
}

/// Which waiter list a place in a typed array belongs to.
fn wait_key(engine: &Engine, view: View, at: usize) -> Option<(usize, usize)> {
    let shared = engine.buffer(view.buffer)?.bytes.shared()?;
    let byte = view.offset + at * view.kind.width();
    Some((std::sync::Arc::as_ptr(shared) as usize, byte))
}

/// `Atomics.waitAsync`'s answer, `{ async, value }`, both made with `CreateDataPropertyOrThrow`.
///
/// Made once what it says is known, `value` held by the waiter list where it is the promise.
fn wait_async_answer(engine: &mut Engine, asynchronous: bool, value: Value) -> JsResult {
    let result = engine.new_ordinary_object();
    let key = engine.key("async");
    engine.create_data_property(result, key, Value::bool(asynchronous))?;
    let key = engine.key("value");
    engine.create_data_property(result, key, value)?;
    Ok(Value::object(result.raw()))
}

/// Registers a waiter, unless the value has already changed.
///
/// `None` is the `"not-equal"` answer. Comparison and registration share one lock, so no `notify`
/// slips between.
fn park(
    engine: &Engine,
    view: View,
    at: usize,
    expected: u64,
    waker: Option<Waker>,
    notified: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Option<std::sync::Arc<Signal>> {
    let key = wait_key(engine, view, at)?;
    park_key(
        engine,
        key,
        || load_bits(engine, view, at) == truncate(view.kind, expected),
        waker,
        notified,
    )
}

/// What an `Atomics.waitAsync` not yet answered takes outside the heap, its record, its signal and
/// its place on the cluster's list.
pub(crate) const WAITER_BYTES: usize = size_of::<crate::engine::Waiter>()
    + size_of::<Signal>()
    + 2 * size_of::<usize>()
    + size_of::<Waiting>();

/// Registers a waiter for `key`, unless `still`, asked under the lock, says the value changed.
fn park_key(
    engine: &Engine,
    key: (usize, usize),
    still: impl FnOnce() -> bool,
    waker: Option<Waker>,
    notified: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Option<std::sync::Arc<Signal>> {
    let mut list = waiters().lock().ok()?;
    if !still() {
        return None;
    }
    let signal = std::sync::Arc::new(Signal {
        waker,
        notified,
        ..Signal::default()
    });
    let cluster = std::sync::Arc::as_ptr(&engine.cluster) as usize;
    list.push(Waiting {
        key,
        cluster,
        signal: std::sync::Arc::clone(&signal),
    });
    Some(signal)
}

/// Takes a waiter off the list, whether it was woken or gave up, and says whether it was woken.
///
/// Only off the list is the answer final. A `notify` decides under the list's lock whom it wakes
/// and counts, so a wait whose time ran out while a `notify` took it off the list was woken.
#[must_use]
pub(crate) fn unpark(signal: &std::sync::Arc<Signal>) -> bool {
    unpark_all(std::slice::from_ref(signal));
    woken(signal)
}

/// Whether a `notify` has woken this waiter, final once it is off the list.
pub(crate) fn woken(signal: &Signal) -> bool {
    signal.woken.lock().is_ok_and(|flag| *flag)
}

/// Takes waiters off the list in one pass over it, however many there are.
pub(crate) fn unpark_all(signals: &[std::sync::Arc<Signal>]) {
    if signals.is_empty() {
        return;
    }
    let leaving: rustc_hash::FxHashSet<*const Signal> =
        signals.iter().map(std::sync::Arc::as_ptr).collect();
    if let Ok(mut list) = waiters().lock() {
        list.retain(|waiting| !leaving.contains(&std::sync::Arc::as_ptr(&waiting.signal)));
    }
}

/// Waits out the time, or until the signal is set.
///
/// No other thread on `wasm32-unknown-unknown` can notify, and std's condition variable sleeps,
/// which panics there. So the wait lasts its time on the engine's clocks, a host's or the engine's
/// own, and ends early only where the host moved on (`run`).
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn wait_on(
    cluster: &std::sync::atomic::AtomicU64,
    run: u64,
    stop: Option<&crate::host::Interrupt>,
    signal: &std::sync::Arc<Signal>,
    millis: f64,
) {
    const SLICE: std::time::Duration = std::time::Duration::from_millis(20);
    let deadline = millis
        .is_finite()
        .then(|| crate::os::time::Instant::now() + crate::runtime::after(millis));
    while !woken(signal)
        && cluster.load(std::sync::atomic::Ordering::SeqCst) == run
        && !stop.is_some_and(crate::host::Interrupt::stopping)
    {
        let left = deadline.map_or(SLICE, |deadline| {
            deadline.saturating_duration_since(crate::os::time::Instant::now())
        });
        if left.is_zero() {
            return;
        }
        crate::os::time::sleep(left.min(SLICE));
    }
}

/// Parks until the signal is set or the time runs out.
///
/// `run` is this agent's cluster run, so a host that moved on ends the wait before it parks, and
/// `stop` the interrupt of a wait that serves none ([`wait_at`]'s), looked at every slice, so a
/// host that terminates it is heard.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
fn wait_on(
    cluster: &std::sync::atomic::AtomicU64,
    run: u64,
    stop: Option<&crate::host::Interrupt>,
    signal: &std::sync::Arc<Signal>,
    millis: f64,
) {
    // In slices, so that a wait with no end still notices when the host has finished with the
    // agents it started.
    const SLICE: std::time::Duration = std::time::Duration::from_millis(20);
    let Ok(mut woken) = signal.woken.lock() else {
        return;
    };
    let deadline = millis
        .is_finite()
        .then(|| crate::os::time::Instant::now() + crate::runtime::after(millis));
    while !*woken
        && cluster.load(std::sync::atomic::Ordering::SeqCst) == run
        && !stop.is_some_and(crate::host::Interrupt::stopping)
    {
        let left = match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(crate::os::time::Instant::now());
                if left.is_zero() {
                    return;
                }
                left.min(SLICE)
            }
            None => SLICE,
        };
        let Ok((held, _)) = signal.wake.wait_timeout(woken, left) else {
            return;
        };
        woken = held;
    }
}

/// Waits as [`wait_on`] does, and serves what the host asks meanwhile, so a debugger's pause or a
/// watchdog's report reaches a program waiting forever. A termination ends the wait with the
/// program.
///
/// The host's callback may run a program and collect. Nothing this wait holds is a heap value,
/// and the agent stays parked, so a notify meanwhile still wakes it.
fn wait_serving(engine: &mut Engine, signal: &std::sync::Arc<Signal>, millis: f64) -> JsResult<()> {
    // As often as the wait itself looks at its cluster.
    const SLICE: f64 = 20.0;
    let Some(asked) = engine.interrupt.clone() else {
        wait_on(&engine.cluster, engine.cluster_run, None, signal, millis);
        return Ok(());
    };
    let deadline = millis
        .is_finite()
        .then(|| crate::os::time::Instant::now() + crate::runtime::after(millis));
    loop {
        let left = deadline.map_or(f64::INFINITY, |deadline| {
            deadline
                .saturating_duration_since(crate::os::time::Instant::now())
                .as_secs_f64()
                * 1e3
        });
        if left <= 0.0 {
            return Ok(());
        }
        wait_on(
            &engine.cluster,
            engine.cluster_run,
            None,
            signal,
            left.min(SLICE),
        );
        if woken(signal)
            || engine.cluster.load(std::sync::atomic::Ordering::SeqCst) != engine.cluster_run
        {
            return Ok(());
        }
        if !asked.is_idle() && engine.poll_interrupt() {
            return Err(Value::UNDEFINED);
        }
    }
}

/// Memory shared with other agents.
impl Engine {
    /// The memory behind a `SharedArrayBuffer` and how much it covers, to share with another agent.
    ///
    /// `None` for anything else, since only shared bytes may leave their engine.
    #[must_use]
    pub fn shared_bytes_of(&self, value: Value) -> Option<SharedBuffer> {
        self.door(value);
        let index = buffer_index(self, value)?;
        self.buffer(index)?.bytes.share()
    }

    /// How many agents wait on one element of a shared typed array.
    ///
    /// With `asynchronous`, how many of this agent's settled `Atomics.waitAsync`s still have a
    /// promise.
    #[must_use]
    pub fn atomics_waiters(&self, array: Value, index: usize, asynchronous: bool) -> u32 {
        self.door(array);
        let Some(object) = array.as_object() else {
            return 0;
        };
        let Some(view) = self.typed_array_of(object) else {
            return 0;
        };
        let Some(key) = wait_key(self, view, index) else {
            return 0;
        };
        // A `waitAsync` that was woken or ran out of time is no waiter any more but an unresolved
        // promise, until the job that settles it has run.
        let now = crate::os::time::Instant::now();
        let unresolved = self
            .waiters
            .iter()
            .filter(|waiter| waiter.key == key)
            .filter(|waiter| {
                waiter.signal.woken.lock().is_ok_and(|flag| *flag)
                    || waiter.deadline.is_some_and(|when| when <= now)
            })
            .count() as u32;
        if asynchronous {
            return unresolved;
        }
        let Ok(list) = waiters().lock() else { return 0 };
        let listed = list.iter().filter(|waiting| waiting.key == key).count() as u32;
        // A woken one has left the list already. One that ran out of time leaves it when settled.
        let expired = self
            .waiters
            .iter()
            .filter(|waiter| waiter.key == key && waiter.deadline.is_some_and(|when| when <= now))
            .count() as u32;
        listed.saturating_sub(expired)
    }

    /// A `SharedArrayBuffer` over memory another agent already has.
    ///
    /// What a host does with what a worker's `postMessage` handed it, the object is this engine's,
    /// and the bytes are everybody's.
    pub fn new_shared_array_buffer(&mut self, shared: SharedBuffer) -> Value {
        let object = self.new_object(self.realm.shared_array_buffer_prototype);
        let max_length = shared.length.is_none().then(|| shared.bytes.max_len());
        let buffer = Buffer {
            bytes: Bytes::Shared {
                cells: shared.bytes,
                length: shared.length,
            },
            detached: false,
            max_length,
            shared: true,
            immutable: false,
            wasm_memory: false,
            detach_key: Value::UNDEFINED,
            owner: object,
            realm: self.realm_index,
            kind: ElementKind::Raw,
        };
        let index = self.alloc_internal(Internal::Buffer(buffer));
        self.attach_internal(object, index);
        Value::object(object.raw())
    }
}
