// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ArrayBuffer`, the typed arrays and `DataView`.

use super::sort;
use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::heap::table::{Buffer, Bytes, ElementKind, Internal, View};
use crate::message::Message;
use crate::ops::property::Property;
use crate::ops::typed::{read_at, write_at};
use crate::realm::WellKnown;
use crate::value::Value;

/// The most bytes one buffer may hold.
///
/// Past it `new ArrayBuffer(2**40)` is a `RangeError` rather than a dead host. Below it buffers are
/// asked of the system zeroed ([`zeroed_bytes`]), untouched pages costing nothing.
pub(crate) const MOST_BUFFER_BYTES: u64 = (1 << 35) - 1;
pub(in super::super) const MAX_BYTE_LENGTH: f64 = MOST_BUFFER_BYTES as f64;

/// Builds all thirteen constructors.
pub(in super::super) fn install(engine: &mut Engine) {
    array_buffer(engine);
    let base = typed_array_base(engine);
    for kind in ElementKind::all() {
        concrete(engine, base, kind);
    }
    data_view(engine);
    super::super::atomics::install(engine);
}

pub(super) fn array_buffer(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    let constructor = engine.make_constructor("ArrayBuffer", 1, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_self_building_construct(constructor, |engine, _, args| {
        // The lengths are compared before anything is built, the allocation coming after the
        // `prototype` getter.
        let length = array_buffer_length(engine, Engine::arg(args, 0))?;
        let max = max_length_option(engine, Engine::arg(args, 1))?;
        if let Some(max) = max
            && length > max
        {
            return engine.throw_range_error(Message::InvalidArrayBufferMaxLength, &[]);
        }
        let object = engine.new_object(engine.realm.array_buffer_prototype);
        engine.retarget(object)?;
        if length as f64 > MAX_BYTE_LENGTH || max.is_some_and(max_past_limit) {
            return engine.throw_range_error(Message::InvalidArrayBufferLength, &[]);
        }
        // What a resizable buffer may grow to is asked here.
        if let Some(max) = max {
            within_limit(engine, max)?;
        }
        let buffer = Buffer {
            bytes: Bytes::Own(zeroed_bytes(engine, length)?),
            detached: false,
            max_length: max,
            shared: false,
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
    engine.realm.array_buffer_prototype = prototype;
    engine.realm.array_buffer_constructor = constructor;
    engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.to_string_tag(prototype, "ArrayBuffer");

    engine.free_method(constructor, "isView", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        let answer = value.is_object()
            && engine
                .view_of(ObjectId::from_raw(value.as_handle()))
                .is_some();
        Ok(Value::bool(answer))
    });

    engine.getter(prototype, "byteLength", |engine, this, _| {
        let Some(index) = unshared_index(engine, this) else {
            // Not even on `ArrayBuffer.prototype` itself, which is an ordinary object with no
            // bytes behind it and gets the same `TypeError` as anything else without them.
            return Err(incompatible(
                engine,
                "get ArrayBuffer.prototype.byteLength",
                this,
            ));
        };
        let length = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        Ok(Value::from(length))
    });
    engine.getter(prototype, "maxByteLength", |engine, this, _| {
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get ArrayBuffer.prototype.maxByteLength",
                this,
            ));
        };
        let Some(buffer) = engine.buffer(index) else {
            return Ok(Value::int(0));
        };
        // A detached buffer has no bytes and so no room to grow into, whatever it was made with.
        let length = if buffer.detached {
            0
        } else {
            buffer.max_length.unwrap_or(buffer.bytes.len())
        };
        Ok(Value::from(length))
    });
    engine.getter(prototype, "resizable", |engine, this, _| {
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get ArrayBuffer.prototype.resizable",
                this,
            ));
        };
        Ok(Value::bool(
            engine
                .buffer(index)
                .is_some_and(|buffer| buffer.max_length.is_some()),
        ))
    });
    engine.getter(prototype, "detached", |engine, this, _| {
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get ArrayBuffer.prototype.detached",
                this,
            ));
        };
        Ok(Value::bool(
            engine.buffer(index).is_none_or(|buffer| buffer.detached),
        ))
    });

    engine.free_method(prototype, "slice", 2, |engine, this, args| {
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(engine, "ArrayBuffer.prototype.slice", this));
        };
        if engine.buffer(index).is_none_or(|buffer| buffer.detached) {
            return engine.throw_type_error(
                Message::TypedArrayDetachedErrorOperation,
                &["ArrayBuffer.prototype.slice"],
            );
        }
        let length = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 1), length, length)?;
        let count = end.saturating_sub(start);
        // `Symbol.species` decides what kind of buffer the piece goes in, and what comes back is
        // checked rather than trusted, it can be the very buffer being sliced.
        let destination =
            buffer_species_create(engine, this, count, false, "ArrayBuffer.prototype.slice")?;
        if engine.buffer(index).is_none_or(|buffer| buffer.detached) {
            return engine.throw_type_error(
                Message::TypedArrayDetachedErrorOperation,
                &["ArrayBuffer.prototype.slice"],
            );
        }
        if engine
            .buffer(destination)
            .is_some_and(|buffer| buffer.immutable)
        {
            return engine.throw_type("a buffer species constructor returned an immutable buffer");
        }
        // The constructor may have resized the source, and what is copied is what is left of the
        // piece in it now, the bytes that are still there, and the rest of the new buffer's zeros.
        let bytes = match engine.buffer(index) {
            Some(buffer) if start < buffer.bytes.len() => buffer
                .bytes
                .slice(start, start + count.min(buffer.bytes.len() - start)),
            _ => Vec::new(),
        };
        if let Some(buffer) = engine.buffer_mut(destination) {
            buffer.bytes.put(0, &bytes);
        }
        Ok(engine.buffer_object(destination))
    });
    engine.receiver_method(prototype, "resize", 1, |engine, this, args| {
        const RESIZE: &str = "ArrayBuffer.prototype.resize";
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(engine, RESIZE, this));
        };
        // What the buffer *is* is settled before the new length is even coerced, a `valueOf` on the
        // argument of a buffer that cannot be resized is never called.
        let Some(buffer) = engine.buffer(index) else {
            return Err(incompatible(engine, RESIZE, this));
        };
        if buffer.immutable {
            return engine.throw_type("this buffer is immutable");
        }
        // One that cannot be resized is not the receiver `resize` wants.
        let Some(max) = buffer.max_length else {
            return Err(incompatible(engine, RESIZE, this));
        };
        let refusal = (Message::InvalidArrayBufferResizeLength, RESIZE);
        let wanted = byte_count(engine, Engine::arg(args, 0), refusal)?;
        let Some(buffer) = engine.buffer_mut(index) else {
            return Err(incompatible(engine, RESIZE, this));
        };
        if buffer.detached {
            return engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &[RESIZE]);
        }
        if wanted > max {
            return engine.throw_range_error(Message::InvalidArrayBufferResizeLength, &[RESIZE]);
        }
        // `HostResizeArrayBuffer`, a WebAssembly memory's buffer grows by growing the memory.
        if buffer.wasm_memory {
            crate::wasm::runtime::resize_memory_buffer(engine, index, wanted)?;
            return Ok(Value::UNDEFINED);
        }
        let (before, capacity) = (buffer.bytes.len(), buffer.bytes.capacity());
        if wanted <= capacity {
            // Inside what the buffer holds, growth zeroes the old bytes, needing no allocation.
            buffer.bytes.resize(wanted);
        } else {
            // Past it the buffer is remade through the host's limit, zeroed by the allocator and
            // asked first, doubling its room.
            within_limit(engine, wanted)?;
            let room = wanted
                .max(capacity.saturating_mul(2))
                .min(max)
                .max(wanted)
                .min(engine.buffer_allocation_limit.max(wanted));
            let mut grown = zeroed_bytes(engine, room)?;
            grown.truncate(wanted);
            let Some(buffer) = engine.buffer_mut(index) else {
                return Err(incompatible(engine, RESIZE, this));
            };
            let held = buffer.bytes.take();
            grown[..held.len()].copy_from_slice(&held);
            buffer.bytes = Bytes::Own(grown);
        }
        engine.buffer_changed(index);
        engine.note_buffer_bytes(wanted.saturating_sub(before));
        Ok(Value::UNDEFINED)
    });
    engine.receiver_method(prototype, "transfer", 0, |engine, this, args| {
        copy_and_detach(
            engine,
            this,
            Engine::arg(args, 0),
            true,
            "ArrayBuffer.prototype.transfer",
        )
    });
    engine.receiver_method(
        prototype,
        "transferToFixedLength",
        0,
        |engine, this, args| {
            copy_and_detach(
                engine,
                this,
                Engine::arg(args, 0),
                false,
                "ArrayBuffer.prototype.transferToFixedLength",
            )
        },
    );

    // An immutable buffer, its bytes are fixed for ever, so it can be handed to anybody without a
    // copy and nothing can change it underneath them.
    engine.getter(prototype, "immutable", |engine, this, _| {
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(
                engine,
                "get ArrayBuffer.prototype.immutable",
                this,
            ));
        };
        Ok(Value::bool(
            engine.buffer(index).is_some_and(|buffer| buffer.immutable),
        ))
    });
    engine.receiver_method(prototype, "transferToImmutable", 0, |engine, this, args| {
        let value = copy_and_detach(
            engine,
            this,
            Engine::arg(args, 0),
            false,
            "ArrayBuffer.prototype.transferToImmutable",
        )?;
        let Some(made) = buffer_index(engine, value) else {
            return Ok(value);
        };
        if let Some(buffer) = engine.buffer_mut(made) {
            buffer.immutable = true;
            buffer.max_length = None;
        }
        Ok(value)
    });
    engine.free_method(prototype, "sliceToImmutable", 2, |engine, this, args| {
        // Unlike `transferToImmutable` the source is left alone, which is what makes this the
        // cheap way to hand out part of a buffer that is still being written to.
        const SLICE: &str = "ArrayBuffer.prototype.sliceToImmutable";
        let Some(index) = unshared_index(engine, this) else {
            return Err(incompatible(engine, SLICE, this));
        };
        if engine.buffer(index).is_none_or(|buffer| buffer.detached) {
            return engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &[SLICE]);
        }
        let length = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 1), length, length)?;
        // The buffer may have been detached or resized while the indices were coerced, detachment
        // checked first.
        if engine.buffer(index).is_none_or(|buffer| buffer.detached) {
            return engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &[SLICE]);
        }
        let now = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
        if end > now {
            return Err(engine.range_error("this buffer shrank below the end of the slice"));
        }
        let bytes = match engine.buffer(index) {
            Some(buffer) if end > start => buffer.bytes.slice(start, end),
            _ => Vec::new(),
        };
        let value = new_buffer(engine, bytes);
        let Some(made) = buffer_index(engine, value) else {
            return Ok(value);
        };
        if let Some(buffer) = engine.buffer_mut(made) {
            buffer.immutable = true;
        }
        Ok(value)
    });
}

/// `ArrayBufferCopyAndDetach`, which `transfer` and `transferToFixedLength` differ only in.
///
/// The bytes move, the source is detached either way, and only the destination's resizability
/// differs. `method` is the one a refusal names.
pub(super) fn copy_and_detach(
    engine: &mut Engine,
    this: Value,
    length: Value,
    resizable: bool,
    method: &str,
) -> JsResult {
    let Some(index) = unshared_index(engine, this) else {
        return Err(incompatible(engine, method, this));
    };
    let current = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
    // The length is coerced before the buffer is looked at, so a `valueOf` that detaches it is
    // still what decides which error comes out.
    let wanted = if length.is_undefined() {
        current
    } else {
        byte_count(engine, length, (Message::InvalidArrayBufferLength, ""))?
    };
    if engine.buffer(index).is_some_and(|buffer| buffer.immutable) {
        return engine.throw_type("an immutable buffer cannot be transferred");
    }
    if let Some(buffer) = engine.buffer(index)
        && (buffer.wasm_memory || !buffer.detach_key.is_undefined())
    {
        // The words for each, a memory's buffer as the structured clone says it, and a key not
        // given as `transfer` refuses one.
        let message = if buffer.wasm_memory {
            Message::DataCloneErrorNonDetachableArrayBuffer
        } else {
            Message::ArrayBufferDetachKeyDoesntMatch
        };
        return engine.throw_type_error(message, &[]);
    }
    if engine.buffer(index).is_none_or(|buffer| buffer.detached) {
        return engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &[method]);
    }
    let max = match engine.buffer(index).and_then(|buffer| buffer.max_length) {
        Some(max) if resizable => {
            // A resizable buffer longer than its cap is refused before the source is detached.
            if wanted > max {
                return engine.throw_range_error(Message::InvalidArrayBufferLength, &[]);
            }
            Some(max)
        }
        _ => None,
    };
    // Bytes beyond what the transfer holds are asked through the host's limit before the source is
    // detached.
    let held = engine.buffer(index).map_or(0, |buffer| buffer.bytes.len());
    let grown = if wanted > held {
        Some(zeroed_bytes(engine, wanted)?)
    } else {
        None
    };
    let mut bytes = match engine.buffer_mut(index) {
        Some(buffer) => buffer.bytes.take(),
        None => Vec::new(),
    };
    bytes = if let Some(mut grown) = grown {
        grown[..bytes.len()].copy_from_slice(&bytes);
        grown
    } else {
        bytes.truncate(wanted);
        bytes
    };
    engine.detach_buffer(index);
    Ok(new_buffer_with(engine, bytes, max))
}

/// `SpeciesConstructor` for a buffer, checking what it hands back in `method`'s words.
pub(in super::super) fn buffer_species_create(
    engine: &mut Engine,
    source: Value,
    length: usize,
    shared: bool,
    method: &str,
) -> JsResult<u32> {
    // A shared buffer's pieces are shared buffers, so the constructor it falls back to is its own.
    let intrinsic = if shared {
        engine.realm.shared_array_buffer_constructor
    } else {
        engine.realm.array_buffer_constructor
    };
    let default = Value::object(intrinsic.raw());
    let object = ObjectId::from_raw(source.as_handle());
    let key = engine.key("constructor");
    let found = engine.get(object, key)?;
    let constructor = if found.is_undefined() {
        default
    } else if found.is_object() {
        let species_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Species));
        let species = engine.get(ObjectId::from_raw(found.as_handle()), species_key)?;
        if species.is_nullish() {
            default
        } else {
            species
        }
    } else {
        return engine.throw_type_error(Message::ConstructorNotReceiver, &[]);
    };
    if !engine.is_constructor(constructor) {
        return engine.throw_type_error(Message::SpeciesNotConstructor, &[]);
    }
    let made = engine.construct(constructor, &[Value::from(length)], constructor)?;
    // A buffer of the other kind is no buffer of this one.
    let Some(index) = buffer_index(engine, made).filter(|&index| {
        engine
            .buffer(index)
            .is_some_and(|buffer| buffer.shared == shared)
    }) else {
        return Err(incompatible(engine, method, made));
    };
    if made == source {
        let message = if shared {
            Message::SharedArrayBufferSpeciesThis
        } else {
            Message::ArrayBufferSpeciesThis
        };
        return engine.throw_type_error(message, &[]);
    }
    match engine.buffer(index) {
        Some(buffer) if buffer.detached => {
            engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &[method])
        }
        Some(buffer) if buffer.bytes.len() < length => {
            let message = if shared {
                Message::SharedArrayBufferTooShort
            } else {
                Message::ArrayBufferTooShort
            };
            engine.throw_type_error(message, &[])
        }
        _ => Ok(index),
    }
}

/// A receiver a built-in of this file does not take, naming the method.
pub(in super::super) fn incompatible(engine: &mut Engine, method: &str, this: Value) -> Value {
    let shown = engine.describe(this);
    engine.new_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

/// A fresh `ArrayBuffer` over some bytes, or an immutable `Uint8Array` over the host's.
///
/// For `import … with { type: "bytes" }`, whose export is a window onto the file.
pub(crate) fn immutable_bytes(engine: &mut Engine, bytes: Vec<u8>) -> Value {
    let length = bytes.len();
    let buffer = new_buffer(engine, bytes);
    let index = buffer_index(engine, buffer).expect("just made");
    if let Some(held) = engine.buffer_mut(index) {
        held.immutable = true;
    }
    let prototype = engine.realm.typed_array_prototypes[ElementKind::Uint8 as usize];
    let object = engine.new_object(prototype);
    let view = View {
        buffer: index,
        offset: 0,
        length: Some(length),
        kind: ElementKind::Uint8,
    };
    let internal = engine.alloc_internal(Internal::View(view));
    engine.attach_internal(object, internal);
    Value::object(object.raw())
}

pub(in super::super) fn new_buffer(engine: &mut Engine, bytes: Vec<u8>) -> Value {
    new_buffer_with(engine, bytes, None)
}

/// `ArrayBuffer`s over the host's bytes.
impl Engine {
    /// An `ArrayBuffer` over bytes the host already has.
    ///
    /// What a shell needs to hand a file to a program, a `.wasm`, an image, anything that is not
    /// text. The bytes are moved, not copied.
    pub fn new_array_buffer(&mut self, bytes: Vec<u8>) -> Value {
        new_buffer(self, bytes)
    }
}

/// The same, resizable up to `max`, what a structured clone of a resizable buffer makes.
pub(crate) fn new_buffer_with(engine: &mut Engine, bytes: Vec<u8>, max: Option<usize>) -> Value {
    let object = engine.new_object(engine.realm.array_buffer_prototype);
    let buffer = Buffer {
        bytes: Bytes::Own(bytes),
        detached: false,
        max_length: max,
        shared: false,
        immutable: false,
        wasm_memory: false,
        detach_key: Value::UNDEFINED,
        owner: object,
        realm: engine.realm_index,
        kind: ElementKind::Raw,
    };
    let index = engine.alloc_internal(Internal::Buffer(buffer));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// The side-table index of an unshared buffer, the only kind `ArrayBuffer.prototype` takes.
pub(super) fn unshared_index(engine: &Engine, value: Value) -> Option<u32> {
    let index = buffer_index(engine, value)?;
    engine
        .buffer(index)
        .filter(|buffer| !buffer.shared)
        .map(|_| index)
}

/// The side-table index of the buffer an object is, if it is one.
pub(crate) fn buffer_index(engine: &Engine, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    let ObjectData::Internal(index) = *engine
        .objects
        .get(ObjectId::from_raw(value.as_handle()))
        .data()
    else {
        return None;
    };
    matches!(
        engine.internals.get(index as usize),
        Some(Internal::Buffer(_))
    )
    .then_some(index)
}

/// What the host allows one buffer to hold ([`Engine::set_buffer_allocation_limit`]).
///
/// At every way buffer memory is obtained or grown. A `WebAssembly.Memory` grows past it.
///
/// # Errors
/// `RangeError: Array buffer allocation failed`, as a refused allocation is.
pub(crate) fn within_limit(engine: &mut Engine, bytes: usize) -> JsResult<()> {
    if bytes > engine.buffer_allocation_limit {
        return engine.throw_range_error(Message::ArrayBufferAllocationFailed, &[]);
    }
    Ok(())
}

/// Refuses `bytes` more of buffer memory where they would take the engine past the host's budget.
///
/// A native such as `fill` writes a buffer's pages before any safepoint asks the budget, so it is
/// asked here, of the counters alone. Without a host's budget buffers are left out of it.
///
/// A buffer is refused only where what the last major found live leaves it no room. Else it is
/// made, and the major the buffers' weighing asks for stops the program at the next safe point if
/// the heap stays full.
///
/// # Errors
/// The heap's `RangeError`, as the budget gives anywhere.
pub(crate) fn within_budget(engine: &mut Engine, bytes: usize) -> JsResult<()> {
    if engine.host_budget == crate::host::memory::HostBudget::Memory {
        let after = engine.heap_figure().saturating_add(bytes);
        if engine.past_budget(after)
            && engine.past_budget(engine.walked_memory.saturating_add(bytes))
        {
            return Err(engine.heap_limit_error());
        }
        // Where as many again would not fit, the next safe point frees what died.
        if bytes >= LARGE_BUFFER {
            engine.note_large_allocation(after, bytes);
        }
    }
    Ok(())
}

/// The bytes from which a buffer made under a host's budget asks whether another as large fits
/// ([`Engine::note_large_allocation`]), a megabyte.
const LARGE_BUFFER: usize = 1 << 20;

/// Zeroed bytes for a buffer, or a `RangeError` past the limit ([`within_limit`]).
///
/// Asked of the allocator zeroed, so untouched pages cost nothing, and refused rather than
/// aborting.
///
/// # Errors
/// `RangeError: Array buffer allocation failed`.
pub(crate) fn zeroed_bytes(engine: &mut Engine, length: usize) -> JsResult<Vec<u8>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    within_limit(engine, length)?;
    within_budget(engine, length)?;
    let Ok(layout) = std::alloc::Layout::array::<u8>(length) else {
        return engine.throw_range_error(Message::ArrayBufferAllocationFailed, &[]);
    };
    // SAFETY: a layout of a non-zero size.
    let at = unsafe { std::alloc::alloc_zeroed(layout) };
    if at.is_null() {
        return engine.throw_range_error(Message::ArrayBufferAllocationFailed, &[]);
    }
    #[expect(
        clippy::same_length_and_capacity,
        reason = "the allocation holds exactly `length` bytes, all of them initialized"
    )]
    // SAFETY: `length` bytes from the global allocator, with the layout a `Vec<u8>` of that
    // capacity frees with, every one of them initialized to zero.
    let bytes = unsafe { Vec::from_raw_parts(at, length, length) };
    Ok(bytes)
}

/// A byte count checked against what a machine can hold, `ToIndex`, refused as `refusal` says.
///
/// # Errors
/// A `RangeError` for a length that is negative, fractional, or larger than this engine allows.
pub(in super::super) fn byte_count(
    engine: &mut Engine,
    value: Value,
    refusal: (Message, &str),
) -> JsResult<usize> {
    let integer = if value.is_undefined() {
        0.0
    } else {
        engine.to_integer_or_infinity(value)?
    };
    if !(0.0..=MAX_BYTE_LENGTH).contains(&integer) {
        return engine.throw_range_error(refusal.0, &[refusal.1]);
    }
    Ok(integer as usize)
}

/// The `maxByteLength` of an options object, if it has one, as `ToIndex`.
///
/// Only a number past `2^53 - 1` is refused here. One past what this engine holds is refused once
/// the object is made ([`max_past_limit`]), after `new.target`'s `prototype` is read.
pub(in super::super) fn max_length_option(
    engine: &mut Engine,
    options: Value,
) -> JsResult<Option<usize>> {
    if !options.is_object() {
        return Ok(None);
    }
    let object = ObjectId::from_raw(options.as_handle());
    let key = engine.key("maxByteLength");
    let value = engine.get(object, key)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let integer = engine.to_integer_or_infinity(value)?;
    if !(0.0..=9_007_199_254_740_991.0).contains(&integer) {
        return engine.throw_range_error(Message::InvalidArrayBufferMaxLength, &[""]);
    }
    // Past what a `usize` holds it saturates, and is refused with the others.
    Ok(Some(usize::try_from(integer as u64).unwrap_or(usize::MAX)))
}

/// Whether a maximum is more than one buffer may hold, so no block as long could be made.
pub(in super::super) fn max_past_limit(max: usize) -> bool {
    max as f64 > MAX_BYTE_LENGTH || max == usize::MAX
}

/// Where a forward search starts, `None` when there is nowhere left to look.
///
/// `undefined` and `-Infinity` are the beginning, `+Infinity` finds nothing, and a negative number
/// counts back from the end.
pub(super) fn search_from(
    engine: &mut Engine,
    value: Value,
    length: usize,
) -> JsResult<Option<usize>> {
    let from = engine.to_integer_or_infinity(value)?;
    if from == f64::INFINITY {
        return Ok(None);
    }
    let from = if from == f64::NEG_INFINITY {
        0.0
    } else if from >= 0.0 {
        from
    } else {
        (length as f64 + from).max(0.0)
    };
    if from >= length as f64 {
        Ok(None)
    } else {
        Ok(Some(from as usize))
    }
}

/// A `slice` bound, counting from the end when negative.
pub(in super::super) fn relative_index(
    engine: &mut Engine,
    value: Value,
    length: usize,
    default: usize,
) -> JsResult<usize> {
    if value.is_undefined() {
        return Ok(default);
    }
    let relative = engine.to_integer_or_infinity(value)?;
    let length = length as f64;
    let index = if relative < 0.0 {
        (length + relative).max(0.0)
    } else {
        relative.min(length)
    };
    Ok(index as usize)
}

/// Builds the intrinsic every typed array constructor inherits from, and returns it.
pub(super) fn typed_array_base(engine: &mut Engine) -> ObjectId {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.typed_array_prototype = prototype;

    // Not on the global object, `%TypedArray%` has no name a program can write, and reaching it
    // means going through `Object.getPrototypeOf(Int8Array)`.
    let constructor = engine.make_free_native("TypedArray", 0, |engine, _, _| {
        engine.throw_type_error(Message::ConstructAbstractClass, &["TypedArray"])
    });
    engine.set_construct(constructor, |engine, _, _| {
        engine.throw_type_error(Message::ConstructAbstractClass, &["TypedArray"])
    });
    if let ObjectData::Function { state, .. } = *engine.objects.get(constructor).data() {
        engine.functions.get_mut(state).constructor = crate::function::ConstructorKind::Base;
    }
    let prototype_key = engine.key("prototype");
    let property = Property::data(Value::object(prototype.raw()), Attributes::NONE);
    engine.define_known(constructor, prototype_key, property);
    let constructor_key = engine.key("constructor");
    let property = Property::data(Value::object(constructor.raw()), Attributes::BUILTIN);
    engine.define_known(prototype, constructor_key, property);
    engine.realm.typed_array_constructor = constructor;
    let species = engine.symbol_getter(
        constructor,
        WellKnown::Species,
        "[Symbol.species]",
        |_, this, _| Ok(this),
    );
    engine.realm.typed_array_species = species;

    // Both build with `this`, whose write converts the values.
    engine.free_method(constructor, "of", 0, |engine, this, args| {
        let object = build_from_constructor(engine, this, args.len() as u64, "%TypedArray%.of")?;
        write_all(engine, object, args)?;
        Ok(Value::object(object.raw()))
    });
    engine.free_method(constructor, "from", 1, |engine, this, args| {
        let mapper = Engine::arg(args, 1);
        let mapping = if mapper.is_undefined() {
            false
        } else if engine.is_callable(mapper) {
            true
        } else {
            let site = engine.default_call_site(mapper);
            return engine.throw_type_error(Message::CalledNonCallable, &[&site]);
        };
        let context = Engine::arg(args, 2);
        let source = Engine::arg(args, 0);
        let hook = engine.iterator_method(source)?;
        if !hook.is_nullish() && !engine.is_callable(hook) {
            return engine.throw_type_error(
                Message::FirstArgumentIteratorSymbolNonCallable,
                &["%TypedArray%.from"],
            );
        }
        // An iterable is drained first, an array-like measured first and read after, as a getter
        // can see.
        if !hook.is_nullish() {
            // A plain array of numbers into one of the realm's own kinds is read straight off its
            // run, as the constructor reads it.
            if !mapping
                && let Some(kind) = own_kind(engine, this)
                && !kind.is_big()
                && let Some(bytes) = run_as_bytes(engine, source, kind)?
            {
                let proto = engine.realm.typed_array_prototypes[kind as usize];
                return Ok(Value::object(
                    typed_over_own(engine, proto, kind, bytes).raw(),
                ));
            }
            // A realm-iterated typed array is copied where it lies ([`Engine::copy_between`]).
            if !mapping
                && source.is_object()
                && let Some(from) =
                    engine.typed_iterated_view(ObjectId::from_raw(source.as_handle()))
                && let Some(kind) = own_kind(engine, this)
                && kind.is_big() == from.kind.is_big()
            {
                let count = engine.view_length(from);
                let object = fresh_typed_array(engine, kind, count as u64)?;
                if let Some(target) = engine.typed_array_of(object) {
                    engine.copy_between(target, 0, from, count);
                }
                return Ok(Value::object(object.raw()));
            }
            let values = engine.iterate_method_to_vec(source, hook)?;
            engine.root_all(&values);
            let object =
                build_from_constructor(engine, this, values.len() as u64, "%TypedArray%.from")?;
            engine.root_object(object);
            let view = engine.typed_array_of(object);
            // Unmapped, the leading numbers are written at once, nothing being run between them.
            let start = match view {
                Some(view) if !mapping => engine.write_leading_values(view, &values),
                _ => 0,
            };
            for (index, &value) in values.iter().enumerate().skip(start) {
                let value = if mapping {
                    engine.call(mapper, context, &[value, Value::from(index)])?
                } else {
                    value
                };
                if let Some(view) = view {
                    engine.write_element(view, index, value)?;
                }
            }
            return Ok(Value::object(object.raw()));
        }
        let arraylike = engine.to_object(source)?;
        engine.root_object(arraylike);
        let length = engine.length_of(arraylike)?;
        let object = build_from_constructor(engine, this, length, "%TypedArray%.from")?;
        engine.root_object(object);
        let view = engine.typed_array_of(object);
        for index in 0..length {
            engine.count_step()?;
            let value = engine.get_index(arraylike, index)?;
            let value = if mapping {
                engine.call(mapper, context, &[value, Value::number(index as f64)])?
            } else {
                value
            };
            // An index past a `usize` is past every view, as one past the view's end is.
            if let Some(view) = view {
                engine.write_element(view, usize::try_from(index).unwrap_or(usize::MAX), value)?;
            }
        }
        Ok(Value::object(object.raw()))
    });

    // The four that describe the window insist on a typed array, answering zero or the buffer when
    // detached.
    let length = engine.getter(prototype, "length", |engine, this, _| {
        let view = require_typed(engine, this, "get TypedArray.prototype.length")?;
        if engine.view_out_of_bounds(view) {
            return Ok(Value::int(0));
        }
        Ok(Value::from(engine.view_length(view)))
    });
    engine.realm.typed_array_length = length;
    engine.realm.typed_array_byte_length =
        engine.getter(prototype, "byteLength", |engine, this, _| {
            let view = require_typed(engine, this, "get TypedArray.prototype.byteLength")?;
            if engine.view_out_of_bounds(view) {
                return Ok(Value::int(0));
            }
            Ok(Value::from(engine.view_byte_length(view)))
        });
    engine.realm.typed_array_byte_offset =
        engine.getter(prototype, "byteOffset", |engine, this, _| {
            typed_byte_offset(engine, this)
        });
    engine.realm.typed_array_buffer = engine.getter(prototype, "buffer", |engine, this, _| {
        typed_buffer(engine, this)
    });
    engine.symbol_getter(
        prototype,
        WellKnown::ToStringTag,
        "[Symbol.toStringTag]",
        |engine, this, _| {
            // Not a string on anything that is not a typed array, which is how
            // `Object.prototype.toString` tells one from an ordinary object without an own check.
            let Some(view) = this_view(engine, this) else {
                return Ok(Value::UNDEFINED);
            };
            Ok(engine.string_value(view.kind.name()))
        },
    );

    // the methods
    engine.free_method(prototype, "at", 1, |engine, this, args| {
        let view = require_view(engine, this, "at")?;
        let length = engine.view_length(view) as f64;
        let relative = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let index = if relative < 0.0 {
            length + relative
        } else {
            relative
        };
        if index < 0.0 || index >= length {
            return Ok(Value::UNDEFINED);
        }
        Ok(engine
            .read_element(view, index as usize)
            .unwrap_or(Value::UNDEFINED))
    });
    engine.method(prototype, "fill", 1, |engine, this, args| {
        let view = require_writable(engine, this, "fill")?;
        let length = engine.view_length(view);
        // The value is converted once, before the range, then the array revalidated and the range
        // clipped.
        let one = if view.kind.is_big() {
            engine
                .to_bigint(Engine::arg(args, 0))?
                .low_u64()
                .to_le_bytes()
        } else {
            let number = engine.to_number(Engine::arg(args, 0))?;
            let mut one = [0u8; 8];
            write_at(&mut one, 0, view.kind, number, true);
            one
        };
        let start = relative_index(engine, Engine::arg(args, 1), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 2), length, length)?;
        if engine.view_out_of_bounds(view) {
            return Err(detached_view(engine, "fill"));
        }
        engine.fill_elements(view, start, end, one);
        Ok(this)
    });
    engine.method(prototype, "set", 1, |engine, this, args| {
        // Not a validation, `set` looks at its offset before it looks at its buffer, so a detached
        // target throws a `TypeError` *after* the offset has been coerced and range-checked.
        let Some(view) = this_view(engine, this) else {
            return Err(not_a_typed_array(engine, this, "set"));
        };
        // An immutable buffer is refused before anything else is even coerced.
        if engine.view_immutable(view) {
            return engine.throw_type("`set` cannot write to an immutable buffer");
        }
        let offset = engine.to_integer_or_infinity(Engine::arg(args, 1))?;
        if offset < 0.0 {
            return engine.throw_range_error(Message::TypedArraySetOffsetOutOfBounds, &[]);
        }
        if engine.view_out_of_bounds(view) {
            return Err(detached_view(engine, "set"));
        }
        let length = engine.view_length(view);
        let source = Engine::arg(args, 0);

        // A typed array source is copied as bytes. Anything else is read property by property, and
        // each read can run a program that resizes the destination underneath it.
        let from_typed = source
            .is_object()
            .then(|| ObjectId::from_raw(source.as_handle()))
            .and_then(|object| {
                engine
                    .typed_array_of(object)
                    .map(|source_view| (object, source_view))
            });
        if let Some((_, source_view)) = from_typed {
            if engine.view_out_of_bounds(source_view) {
                return Err(detached_view(engine, "set"));
            }
            if source_view.kind.is_big() != view.kind.is_big() {
                return engine.throw_type_error(Message::BigIntMixedTypes, &[]);
            }
            let count = engine.view_length(source_view);
            // Compared as numbers, an offset past what a `usize` holds saturates, and the sum would
            // wrap round to somewhere inside the array.
            if offset + count as f64 > length as f64 {
                return engine.throw_range_error(Message::TypedArraySetOffsetOutOfBounds, &[]);
            }
            engine.copy_between(view, offset as usize, source_view, count);
            return Ok(Value::UNDEFINED);
        }

        // A primitive's wrapper is fresh, and each element's conversion may run a `valueOf`.
        let object = engine.to_object_rooted(source)?;
        let count = engine.length_of(object)?;
        if offset + count as f64 > length as f64 {
            return engine.throw_range_error(Message::TypedArraySetOffsetOutOfBounds, &[]);
        }
        let start = engine.set_leading_numbers(view, offset as usize, object, count);
        for index in start..count {
            let key = engine.index_key(index);
            let value = engine.get(object, key)?;
            // An index the destination no longer has is skipped, not an error, but the value is
            // still converted, because that is what can throw and what can be seen.
            engine.write_element(view, offset as usize + index as usize, value)?;
        }
        Ok(Value::UNDEFINED)
    });
    engine.free_method(prototype, "subarray", 2, |engine, this, args| {
        // Not `ValidateTypedArray`, a `subarray` of an array whose buffer has gone away is not an
        // error, it is a subarray of nothing, the arguments are still coerced, in order.
        let view = require_typed(engine, this, "%TypedArray%.prototype.subarray")?;
        let length = if engine.view_out_of_bounds(view) {
            0
        } else {
            engine.view_length(view)
        };
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        // A subarray shares the bytes, built through the species constructor.
        let buffer = engine.buffer_object(view.buffer);
        let offset = Value::from(view.offset + start * view.kind.width());
        // A view that tracks its buffer's length passes no length on when it was given no end, what
        // comes back tracks the buffer too, rather than being frozen at today's size.
        let object = if engine.view_tracks(view) && Engine::arg(args, 1).is_undefined() {
            species_create(
                engine,
                this,
                view.kind,
                &[buffer, offset],
                false,
                "subarray",
            )?
        } else {
            let end = relative_index(engine, Engine::arg(args, 1), length, length)?;
            let count = end.saturating_sub(start);
            species_create(
                engine,
                this,
                view.kind,
                &[buffer, offset, Value::from(count)],
                false,
                "subarray",
            )?
        };
        Ok(Value::object(object.raw()))
    });
    engine.free_method(prototype, "slice", 2, |engine, this, args| {
        let view = require_view(engine, this, "slice")?;
        let length = engine.view_length(view);
        let start = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 1), length, length)?;
        let count = end.saturating_sub(start);
        // An untouched species makes a plain array of the same kind and runs no code, so its bytes
        // are the piece's, copied once into its own rather than zeroed and copied over.
        if count > 0
            && engine.plain_typed_species(ObjectId::from_raw(this.as_handle()), view.kind)
            && !engine.view_out_of_bounds(view)
        {
            let width = view.kind.width();
            let end = end.min(engine.view_length(view)).max(start);
            let from = view.offset + start * width;
            let mut bytes = Vec::with_capacity(count * width);
            if let Some(buffer) = engine.buffer(view.buffer) {
                buffer
                    .bytes
                    .read_range(from, from + (end - start) * width, |piece| {
                        bytes.extend_from_slice(piece);
                    });
            }
            // What the source no longer holds stays zero, as the specified copy leaves it.
            bytes.resize(count * width, 0);
            let proto = engine.realm.typed_array_prototypes[view.kind as usize];
            let object = typed_over_own(engine, proto, view.kind, bytes);
            return Ok(Value::object(object.raw()));
        }
        // The destination is built first, `Symbol.species` is user code and may detach the source,
        // and only then are the elements read.
        let object = species_create(
            engine,
            this,
            view.kind,
            &[Value::from(count)],
            true,
            "slice",
        )?;
        if count > 0 {
            // What is copied is what the species constructor left of the source, the rest staying
            // zero.
            if engine.view_out_of_bounds(view) {
                return Err(detached_view(engine, "slice"));
            }
            let end = end.min(engine.view_length(view));
            if let Some(target) = engine.typed_array_of(object) {
                // The copy is a run at once unless species hands back the same buffer or another
                // content type.
                let apart =
                    target.buffer != view.buffer && target.kind.is_big() == view.kind.is_big();
                if apart {
                    let mut source = view;
                    source.offset += start * view.kind.width();
                    source.length = Some(end.saturating_sub(start));
                    engine.copy_between(target, 0, source, end.saturating_sub(start));
                } else {
                    for (slot, index) in (start..end).enumerate() {
                        let value = engine.read_element(view, index).unwrap_or(Value::UNDEFINED);
                        engine.write_element(target, slot, value)?;
                    }
                }
            }
        }
        Ok(Value::object(object.raw()))
    });
    engine.free_method(prototype, "join", 1, |engine, this, args| {
        let view = require_view(engine, this, "join")?;
        // The length is taken before the separator is coerced, vanished elements reading as
        // `undefined`.
        let length = engine.view_length(view);
        // The separator's own units, a lone surrogate kept as it is.
        let separator = if Engine::arg(args, 0).is_undefined() {
            None
        } else {
            Some(engine.to_string_value(args[0])?)
        };
        let most = crate::heap::string::MAX_LENGTH as usize;
        // The separators alone, refused before any of it is written.
        let between = separator.map_or(1, |text| engine.strings.len_of(text) as usize);
        engine.string_fits(length.saturating_sub(1).saturating_mul(between))?;
        let mut built = rockjumper_syntax::TextBuilder::default();
        // A number's digits are written from the stack, no string made for each element.
        let mut digits = crate::numeric::DecimalBuffer::new();
        for index in 0..length {
            if index > 0 {
                let text = match separator {
                    Some(text) => engine.strings.flatten(text),
                    None => rockjumper_syntax::TextRef::Latin1(b","),
                };
                if built.len() + text.len() > most {
                    return engine.throw_range_error(Message::InvalidStringLength, &[]);
                }
                built.push(text);
            }
            let Some(value) = engine.read_element(view, index) else {
                continue;
            };
            if value.is_number() {
                let text = digits.format(value.as_number());
                if built.len() + text.len() > most {
                    return engine.throw_range_error(Message::InvalidStringLength, &[]);
                }
                built.push_str(text);
            } else {
                // A `BigInt`, whose text is ASCII.
                let text = engine.to_rust_string(value)?;
                if built.len() + text.len() > most {
                    return engine.throw_range_error(Message::InvalidStringLength, &[]);
                }
                built.push_str(&text);
            }
        }
        Ok(Value::string(engine.strings.from_builder(built).raw()))
    });
    engine.method(prototype, "reverse", 0, |engine, this, _| {
        let view = require_writable(engine, this, "reverse")?;
        let length = engine.view_length(view);
        engine.reverse_elements(view, length);
        Ok(this)
    });
    engine.free_method(prototype, "indexOf", 1, |engine, this, args| {
        let view = require_view(engine, this, "indexOf")?;
        let length = engine.view_length(view);
        if length == 0 {
            return Ok(Value::int(-1));
        }
        let wanted = Engine::arg(args, 0);
        let Some(from) = search_from(engine, Engine::arg(args, 1), length)? else {
            return Ok(Value::int(-1));
        };
        // A number among numbers is searched for in the bytes ([`Engine::find_number`]).
        if wanted.is_number()
            && let Some(found) = engine.find_number(view, from, length, wanted.as_number(), false)
        {
            return Ok(found.map_or(Value::int(-1), Value::from));
        }
        for index in from..length {
            // `indexOf` asks whether the index is *there* before reading it, so a buffer the
            // `fromIndex` coercion detached has nothing at any index and the answer is -1.
            let Some(value) = engine.read_element(view, index) else {
                continue;
            };
            if engine.strict_equals(value, wanted) {
                return Ok(Value::from(index));
            }
        }
        Ok(Value::int(-1))
    });
    engine.free_method(prototype, "includes", 1, |engine, this, args| {
        let view = require_view(engine, this, "includes")?;
        let length = engine.view_length(view);
        if length == 0 {
            return Ok(Value::FALSE);
        }
        let wanted = Engine::arg(args, 0);
        let Some(from) = search_from(engine, Engine::arg(args, 1), length)? else {
            return Ok(Value::FALSE);
        };
        if wanted.is_number()
            && let Some(found) = engine.find_number(
                view,
                from,
                length,
                wanted.as_number(),
                wanted.as_number().is_nan(),
            )
        {
            return Ok(Value::bool(found.is_some()));
        }
        for index in from..length {
            // `includes` reads without asking, so a detached buffer answers `undefined` at every
            // index, `includes(undefined)` is true on one and `includes(0)` is false.
            let value = engine.read_element(view, index).unwrap_or(Value::UNDEFINED);
            if engine.same_value_zero(value, wanted) {
                return Ok(Value::TRUE);
            }
        }
        Ok(Value::FALSE)
    });
    engine.method(prototype, "sort", 1, |engine, this, args| {
        let comparator = Engine::arg(args, 0);
        if !comparator.is_undefined() && !engine.is_callable(comparator) {
            let shown = engine.describe(comparator);
            return engine.throw_type_error(Message::BadSortComparisonFunction, &[&shown]);
        }
        let view = require_writable(engine, this, "sort")?;
        if comparator.is_undefined() {
            sort::in_place(engine, view);
            return Ok(this);
        }
        let length = engine.view_length(view);
        // Sorting by a program's comparison takes a value per element and as many again to merge
        // through, so past what a run holds it is refused.
        if length > crate::heap::object::MAX_DENSE as usize {
            return engine.throw_type_error(Message::TypedArrayTooLargeToSort, &[]);
        }
        let mut values: Vec<Value> = (0..length)
            .map(|index| engine.read_element(view, index).unwrap_or(Value::UNDEFINED))
            .collect();
        sort_with(engine, &mut values, comparator)?;
        for (index, value) in values.into_iter().enumerate() {
            engine.write_element(view, index, value)?;
        }
        Ok(this)
    });
    // The iteration methods walk the length fixed at the start, seeing `undefined` after a detach.
    engine.free_method(prototype, "forEach", 1, walk::<WALK_FOR_EACH>);
    engine.free_method(prototype, "map", 1, walk::<WALK_MAP>);
    engine.free_method(prototype, "filter", 1, walk::<WALK_FILTER>);
    engine.free_method(prototype, "some", 1, walk::<WALK_SOME>);
    engine.free_method(prototype, "every", 1, walk::<WALK_EVERY>);
    engine.free_method(prototype, "find", 1, walk::<WALK_FIND>);
    engine.free_method(prototype, "findIndex", 1, walk::<WALK_FIND_INDEX>);
    engine.free_method(prototype, "findLast", 1, walk::<WALK_FIND_LAST>);
    engine.free_method(prototype, "findLastIndex", 1, |engine, this, args| {
        walk::<WALK_FIND_LAST_INDEX>(engine, this, args)
    });
    engine.free_method(prototype, "reduce", 1, fold::<false>);
    engine.free_method(prototype, "reduceRight", 1, fold::<true>);

    engine.free_method(prototype, "lastIndexOf", 1, |engine, this, args| {
        let view = require_view(engine, this, "lastIndexOf")?;
        let length = engine.view_length(view);
        if length == 0 {
            return Ok(Value::int(-1));
        }
        let wanted = Engine::arg(args, 0);
        // Present rather than defined, `lastIndexOf(x, undefined)` searches from zero, and
        // `lastIndexOf(x)` searches from the end.
        let last = length as f64 - 1.0;
        let from = if args.len() > 1 {
            engine.to_integer_or_infinity(args[1])?
        } else {
            last
        };
        if from == f64::NEG_INFINITY {
            return Ok(Value::int(-1));
        }
        let from = if from >= 0.0 {
            from.min(last)
        } else {
            length as f64 + from
        };
        if from < 0.0 {
            return Ok(Value::int(-1));
        }
        for index in (0..=from as usize).rev() {
            let Some(value) = engine.read_element(view, index) else {
                continue;
            };
            if engine.strict_equals(value, wanted) {
                return Ok(Value::from(index));
            }
        }
        Ok(Value::int(-1))
    });
    engine.method(prototype, "copyWithin", 2, |engine, this, args| {
        let view = require_writable(engine, this, "copyWithin")?;
        let length = engine.view_length(view);
        let target = relative_index(engine, Engine::arg(args, 0), length, 0)?;
        let start = relative_index(engine, Engine::arg(args, 1), length, 0)?;
        let end = relative_index(engine, Engine::arg(args, 2), length, length)?;
        // Nothing to copy at the length the conversions began with asks nothing more of the view.
        if end.saturating_sub(start).min(length.saturating_sub(target)) == 0 {
            return Ok(this);
        }
        // Any of the three conversions may have detached the buffer or shrunk it.
        if engine.view_out_of_bounds(view) {
            return Err(detached_view(engine, "copyWithin"));
        }
        let length = length.min(engine.view_length(view));
        let (target, start, end) = (target.min(length), start.min(length), end.min(length));
        let count = (end.saturating_sub(start)).min(length.saturating_sub(target));
        if count > 0 {
            // Copies the representation, NaN payloads included, overlapping either way.
            let width = view.kind.width();
            let source = view.offset + start * width;
            let target = view.offset + target * width;
            let buffer = engine
                .buffer_mut(view.buffer)
                .expect("a validated typed-array buffer");
            buffer.bytes.copy_within(source, target, count * width);
        }
        Ok(this)
    });
    engine.free_method(prototype, "with", 2, |engine, this, args| {
        let view = require_view(engine, this, "with")?;
        let length = engine.view_length(view);
        let relative = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        let index = if relative < 0.0 {
            length as f64 + relative
        } else {
            relative
        };
        // The value is coerced before the index is checked.
        let given = Engine::arg(args, 1);
        let value = if view.kind.is_big() {
            let big = engine.to_bigint(given)?;
            engine.new_bigint(&big)
        } else {
            let number = engine.to_number(given)?;
            Value::number(number)
        };
        let now = if engine.view_out_of_bounds(view) {
            0
        } else {
            engine.view_length(view)
        };
        if index < 0.0 || index >= now as f64 {
            return engine.throw_range_error(Message::InvalidTypedArrayIndex, &[]);
        }
        // The copy is as long as the array was, vanished elements reading as `undefined`.
        let mut values = snapshot(engine, view);
        values.resize(length, Value::UNDEFINED);
        // A buffer that *grew* during the coercion can leave the index past the end of the copy,
        // which is as long as the array was. Then the new value has nowhere to go and is dropped.
        if let Some(slot) = values.get_mut(index as usize) {
            *slot = value;
        }
        let object = new_typed_array(engine, view.kind, values.len());
        write_all(engine, object, &values)?;
        Ok(Value::object(object.raw()))
    });
    engine.free_method(prototype, "toReversed", 0, |engine, this, _| {
        let view = require_view(engine, this, "toReversed")?;
        // The bytes copied and turned round an element at a time, none of them read as a value.
        let (width, end) = (
            view.kind.width(),
            view.offset + engine.view_byte_length(view),
        );
        let mut bytes = engine
            .buffer(view.buffer)
            .expect("a validated typed-array buffer")
            .bytes
            .slice(view.offset, end);
        crate::ops::typed::reverse_by_width(&mut bytes, width);
        let length = bytes.len() / width;
        let buffer = new_buffer(engine, bytes);
        engine.root(buffer);
        // The realm's own constructor, as `toSorted`'s, neither the source's nor its species.
        let constructor =
            Value::object(engine.realm.typed_array_constructors[view.kind as usize].raw());
        engine.construct(
            constructor,
            &[buffer, Value::int(0), Value::from(length)],
            constructor,
        )
    });
    engine.free_method(prototype, "toSorted", 1, |engine, this, args| {
        let comparator = Engine::arg(args, 0);
        if !comparator.is_undefined() && !engine.is_callable(comparator) {
            let shown = engine.describe(comparator);
            return engine.throw_type_error(Message::BadSortComparisonFunction, &[&shown]);
        }
        let view = require_view(engine, this, "toSorted")?;
        if comparator.is_undefined() {
            let bytes = sort::copy(engine, view);
            let length = bytes.len() / view.kind.width();
            let buffer = new_buffer(engine, bytes);
            engine.root(buffer);
            // The realm's intrinsic has an immutable own prototype property. Neither the source's
            // constructor nor its species is consulted for this fresh view.
            let constructor =
                Value::object(engine.realm.typed_array_constructors[view.kind as usize].raw());
            return engine.construct(
                constructor,
                &[buffer, Value::int(0), Value::from(length)],
                constructor,
            );
        }
        let mut values = snapshot(engine, view);
        sort_with(engine, &mut values, comparator)?;
        let object = new_typed_array(engine, view.kind, values.len());
        write_all(engine, object, &values)?;
        Ok(Value::object(object.raw()))
    });
    engine.free_method(prototype, "toLocaleString", 0, |engine, this, args| {
        let view = require_view(engine, this, "toLocaleString")?;
        // The locale and the options go through to every element, as they do for an array.
        let (locales, options) = (Engine::arg(args, 0), Engine::arg(args, 1));
        let most = crate::heap::string::MAX_LENGTH as usize;
        let mut built = rockjumper_syntax::TextBuilder::default();
        for index in 0..engine.view_length(view) {
            if index > 0 {
                engine.string_fits(built.len() + 1)?;
                built.push(rockjumper_syntax::TextRef::Latin1(b","));
            }
            let value = engine.read_element(view, index).unwrap_or(Value::UNDEFINED);
            if !value.is_nullish() {
                let object = engine.to_object(value)?;
                let key = engine.key("toLocaleString");
                let hook = engine.get(object, key)?;
                let text = engine.call(hook, value, &[locales, options])?;
                // Its own units, copied in before anything else runs.
                let text = engine.to_string_value(text)?;
                let units = engine.strings.flatten(text);
                if built.len() + units.len() > most {
                    return engine.throw_range_error(Message::InvalidStringLength, &[]);
                }
                built.push(units);
            }
        }
        Ok(Value::string(engine.strings.from_builder(built).raw()))
    });

    // the three iterators, which are the array ones over a typed array's elements
    engine.free_method(prototype, "keys", 0, |engine, this, _| {
        iterator_over(engine, this, crate::builtins::array::KIND_KEY, "keys")
    });
    let values = engine.free_method(prototype, "values", 0, |engine, this, _| {
        iterator_over(engine, this, crate::builtins::array::KIND_VALUE, "values")
    });
    engine.free_method(prototype, "entries", 0, |engine, this, _| {
        iterator_over(engine, this, crate::builtins::array::KIND_ENTRY, "entries")
    });
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
    engine.define_builtin(prototype, key, Value::object(values.raw()));
    engine.realm.typed_array_values = values;

    // Not a second function that does the same thing, `%TypedArray%.prototype.toString` *is*
    // `Array.prototype.toString`, and a program can check that the two are one object.
    let array_prototype = engine.realm.array_prototype;
    let key = engine.key("toString");
    if let Ok(shared) = engine.get(array_prototype, key) {
        engine.define_builtin(prototype, key, shared);
    }

    prototype
}

/// Builds one of the eleven.
pub(super) fn concrete(engine: &mut Engine, base_prototype: ObjectId, kind: ElementKind) {
    let prototype = engine.new_object(base_prototype);
    let call = CONSTRUCTORS[kind as usize];
    let constructor = engine.make_constructor(kind.name(), 3, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_self_building_construct(constructor, call);
    // Every concrete constructor inherits from `%TypedArray%`, which is what makes
    // `Object.getPrototypeOf(Int8Array) === Object.getPrototypeOf(Float64Array)`.
    let base = engine.realm.typed_array_constructor;
    engine.ordinary_set_prototype_of(constructor, base);
    engine.constant_property(constructor, "BYTES_PER_ELEMENT", Value::from(kind.width()));
    engine.constant_property(prototype, "BYTES_PER_ELEMENT", Value::from(kind.width()));
    engine.realm.typed_array_prototypes[kind as usize] = prototype;
    engine.realm.typed_array_constructors[kind as usize] = constructor;
    // Only `Uint8Array` has the base64 and hexadecimal methods, they are about *bytes*, and it is
    // the one typed array whose elements are exactly that.
    if kind == ElementKind::Uint8 {
        super::super::base64::install(engine, constructor, prototype);
    }
}

/// `new` of the realm's own constructor of `kind` from compiled code (`RuntimeCall::NewTyped`).
pub(crate) fn construct_own(engine: &mut Engine, kind: usize, argument: Value) -> JsResult {
    let own = Value::object(engine.realm.typed_array_constructors[kind].raw());
    construct_for(engine, kind, own, &[argument])
}

/// The same for any `new.target`, a `super(…)` reaching it (`RuntimeCall::ConstructTyped`).
///
/// Run as the engine runs a native, its frame in a trace and its roots let go of after, without
/// the general construct around it.
pub(crate) fn construct_for(
    engine: &mut Engine,
    kind: usize,
    new_target: Value,
    args: &[Value],
) -> JsResult {
    let function = engine.realm.typed_array_constructors[kind];
    let target = std::mem::replace(&mut engine.native_new_target, new_target);
    let running = std::mem::replace(&mut engine.running_native, function);
    let receiver = std::mem::replace(&mut engine.native_this, Value::EMPTY);
    let rooted = engine.roots.len();
    let made = CONSTRUCTORS[kind](engine, Value::UNDEFINED, args);
    engine.roots.truncate(rooted);
    engine.native_this = receiver;
    engine.running_native = running;
    engine.native_new_target = target;
    made
}

/// The construct body for each kind, as a native the installer can hand straight over.
pub(super) const CONSTRUCTORS: [crate::function::NativeFn; 12] = [
    construct::<0>,
    construct::<1>,
    construct::<2>,
    construct::<3>,
    construct::<4>,
    construct::<5>,
    construct::<6>,
    construct::<7>,
    construct::<8>,
    construct::<9>,
    construct::<10>,
    construct::<11>,
];

/// An array buffer's length, as `ToIndex`, with the wording every other engine uses.
pub(in super::super) fn array_buffer_length(engine: &mut Engine, value: Value) -> JsResult<usize> {
    if value.is_undefined() {
        return Ok(0);
    }
    let integer = engine.to_integer_or_infinity(value)?;
    if integer < 0.0 || integer > 9_007_199_254_740_991.0 {
        return engine.throw_range_error(Message::InvalidArrayBufferLength, &[]);
    }
    Ok(integer as usize)
}

/// A typed array's length as `ToIndex`, but saying which length was refused.
///
/// So the message names the number asked for, as other engines' do.
pub(super) fn typed_array_length(engine: &mut Engine, value: Value) -> JsResult<usize> {
    if value.is_undefined() {
        return Ok(0);
    }
    let integer = engine.to_integer_or_infinity(value)?;
    if integer < 0.0 || integer > 9_007_199_254_740_991.0 {
        let shown = crate::numeric::to_string(integer);
        return engine.throw_range_error(Message::InvalidTypedArrayLength, &[&shown]);
    }
    Ok(integer as usize)
}

/// The view `new Int8Array(buffer, offset, length)` asks for, once checked against the buffer.
///
/// `asked` is the length, `None` for a view to the end, which tracks a resizable buffer.
///
/// # Errors
/// A `TypeError` for a detached buffer and a `RangeError` for a window that does not fit.
pub(super) fn checked_view(
    engine: &mut Engine,
    kind: ElementKind,
    buffer_index: u32,
    offset: u64,
    asked: Option<u64>,
) -> JsResult<View> {
    // Measured in `u64`, as `ToIndex` counts, on `wasm32` a `usize` would cut an offset of `2^32`
    // to zero and put the view at the start of the buffer.
    let width = kind.width() as u64;
    if engine
        .buffer(buffer_index)
        .is_none_or(|buffer| buffer.detached)
    {
        return engine.throw_type_error(Message::TypedArrayDetachedErrorOperation, &["Construct"]);
    }
    let available = engine
        .buffer(buffer_index)
        .map_or(0, |buffer| buffer.bytes.len()) as u64;
    let resizable = engine
        .buffer(buffer_index)
        .is_some_and(|buffer| buffer.max_length.is_some());
    let length = if let Some(count) = asked {
        if offset + count * width > available {
            return engine
                .throw_range_error(Message::InvalidTypedArrayLength, &[&count.to_string()]);
        }
        Some(count)
    } else {
        // A tracking view over a resizable buffer holds however many whole elements fit now.
        if !resizable && !available.is_multiple_of(width) {
            return engine.throw_range_error(
                Message::InvalidTypedArrayAlignment,
                &["byte length", kind.name(), &width.to_string()],
            );
        }
        if offset > available {
            return engine.throw_range_error(Message::InvalidOffset, &[&offset.to_string()]);
        }
        None
    };
    // Both inside the buffer now, whose length is a `usize`.
    Ok(View {
        buffer: buffer_index,
        offset: offset as usize,
        length: length.map(|count| count as usize),
        kind,
    })
}

/// The prototype `new.target` gives a typed array of the realm's kind `WHICH`.
///
/// The kind's own without a read where `new.target` is the realm's constructor, as it is unless
/// subclassed, since that constructor's `prototype` can be neither written nor redefined.
///
/// # Errors
/// Whatever reading `prototype` off a subclass throws.
fn typed_array_prototype<const WHICH: usize>(engine: &mut Engine) -> JsResult<ObjectId> {
    let own = engine.realm.typed_array_prototypes[WHICH];
    let target = engine.native_new_target;
    if !target.is_object()
        || ObjectId::from_raw(target.as_handle()) == engine.realm.typed_array_constructors[WHICH]
    {
        return Ok(own);
    }
    engine.prototype_from_new_target(own)
}

/// A zeroed typed array of a kind and length with the kind's own prototype.
///
/// What `new Int8Array(length)` and the realm's own constructors make.
///
/// # Errors
/// A `RangeError` for a length past what one buffer may be made with.
pub(super) fn fresh_typed_array(
    engine: &mut Engine,
    kind: ElementKind,
    count: u64,
) -> JsResult<ObjectId> {
    let proto = engine.realm.typed_array_prototypes[kind as usize];
    fresh_with_prototype(engine, proto, kind, count as usize)
}

/// A zeroed typed array of a kind and length with `proto`, made with its buffer and view at once.
///
/// # Errors
/// A `RangeError` for a length past what one buffer may be made with.
fn fresh_with_prototype(
    engine: &mut Engine,
    proto: ObjectId,
    kind: ElementKind,
    count: usize,
) -> JsResult<ObjectId> {
    let width = kind.width();
    // Past what one buffer may be made with, the host's limit as much as the engine's, the length
    // itself is the error.
    if (count as f64) * (width as f64) > engine.buffer_allocation_limit as f64 {
        let shown = crate::numeric::to_string(count as f64);
        return engine.throw_range_error(Message::InvalidTypedArrayLength, &[&shown]);
    }
    let bytes = zeroed_bytes(engine, count * width)?;
    Ok(typed_over_own(engine, proto, kind, bytes))
}

/// A typed array with `proto` over bytes of its own, whose `ArrayBuffer` object is made only once
/// something asks for it ([`Engine::buffer_object`]).
///
/// Until then the array owns the bytes, which die with it ([`Engine::free_internal`]).
pub(crate) fn typed_over_own(
    engine: &mut Engine,
    proto: ObjectId,
    kind: ElementKind,
    bytes: Vec<u8>,
) -> ObjectId {
    // One slot for both, the kind completing the view over the whole of the bytes.
    let buffer = Buffer {
        bytes: Bytes::Own(bytes),
        detached: false,
        max_length: None,
        shared: false,
        immutable: false,
        wasm_memory: false,
        detach_key: Value::UNDEFINED,
        owner: ObjectId::NONE,
        realm: engine.realm_index,
        kind,
    };
    engine.new_view_object_in(proto, Internal::OwnView(buffer))
}

/// `new Int8Array(…)`, in its four forms, a length, a buffer, another typed array, or an iterable.
pub(super) fn construct<const WHICH: usize>(
    engine: &mut Engine,
    _: Value,
    args: &[Value],
) -> JsResult {
    let kind = ElementKind::all()[WHICH];
    let first = Engine::arg(args, 0);
    // A length, which is the ordinary case, coerced before the prototype is read, as the
    // specification orders it. The array is made at once with its view, in its own layout.
    if !first.is_object() {
        let count = typed_array_length(engine, first)?;
        let proto = typed_array_prototype::<WHICH>(engine)?;
        return fresh_with_prototype(engine, proto, kind, count)
            .map(|object| Value::object(object.raw()));
    }
    // Every other form reads the prototype first. One a subclass's getter made is held while
    // what follows runs JavaScript.
    let proto = typed_array_prototype::<WHICH>(engine)?;
    engine.root_object(proto);

    // Over a buffer, sharing its bytes rather than copying them, the array made once the window
    // is known, since nothing can see it before.
    if let Some(buffer_index) = buffer_index(engine, first) {
        let offset = engine.to_index(Engine::arg(args, 1), Message::InvalidOffset)?;
        let width = kind.width();
        if !offset.is_multiple_of(width as u64) {
            return engine.throw_range_error(
                Message::InvalidTypedArrayAlignment,
                &["start offset", kind.name(), &width.to_string()],
            );
        }
        // The length is coerced before the buffer is looked at, so a `valueOf` that detaches the
        // buffer still throws, after having been called, which is what can be seen.
        let asked = if Engine::arg(args, 2).is_undefined() {
            None
        } else {
            Some(engine.to_index(args[2], Message::InvalidTypedArrayLength)?)
        };
        let view = checked_view(engine, kind, buffer_index, offset, asked)?;
        let object = engine.new_view_object(proto, view);
        return Ok(Value::object(object.raw()));
    }

    // Over another object, its elements, copied.
    // A typed array source is copied from its bytes, never through its iterator.
    if let Some(from) = engine.typed_array_of(ObjectId::from_raw(first.as_handle())) {
        if engine.view_out_of_bounds(from) {
            return engine
                .throw_type_error(Message::TypedArrayValidateErrorOperation, &["Construct"]);
        }
        if from.kind.is_big() != kind.is_big() {
            return engine.throw_type_error(Message::BigIntMixedTypes, &[]);
        }
        let count = engine.view_length(from);
        let bytes = zeroed_bytes(engine, count * kind.width())?;
        let object = typed_over_own(engine, proto, kind, bytes);
        let view = engine.typed_array_of(object).expect("just made");
        engine.copy_between(view, 0, from, count);
        return Ok(Value::object(object.raw()));
    }
    // A plain array of numbers is read straight off its run, without a value list between.
    if !kind.is_big()
        && let Some(bytes) = run_as_bytes(engine, first, kind)?
    {
        let object = typed_over_own(engine, proto, kind, bytes);
        return Ok(Value::object(object.raw()));
    }
    let values = engine.iterate_like(first)?;
    // Numbers into a numeric kind are written as bytes before the buffer is made, so nothing
    // sees it half made.
    if !kind.is_big() && values.iter().all(|value| value.is_number()) {
        let mut bytes = zeroed_bytes(engine, values.len() * kind.width())?;
        crate::ops::typed::write_numbers(&mut bytes, kind, &values, &[]);
        let object = typed_over_own(engine, proto, kind, bytes);
        return Ok(Value::object(object.raw()));
    }
    // Drained into a `Vec`, then written, since a `BigInt64Array` write may run `valueOf`, while
    // the array lives only in a Rust local.
    engine.root_all(&values);
    let bytes = zeroed_bytes(engine, values.len() * kind.width())?;
    let object = typed_over_own(engine, proto, kind, bytes);
    engine.root_object(object);
    let view = engine.typed_array_of(object).expect("just made");
    for (n, &value) in values.iter().enumerate() {
        engine.write_element(view, n, value)?;
    }
    Ok(Value::object(object.raw()))
}

/// A plain array's elements as `kind`'s bytes, where iterating it is the realm's and every element
/// is a number. Reading `Symbol.iterator` first, as iterating does, would find the realm's method
/// and call nothing, so it is not read.
fn run_as_bytes(
    engine: &mut Engine,
    source: Value,
    kind: ElementKind,
) -> JsResult<Option<Vec<u8>>> {
    if !source.is_object() {
        return Ok(None);
    }
    let object = ObjectId::from_raw(source.as_handle());
    let Some(count) = engine
        .iterated_runs(object)
        .map(|(values, words)| values.len() + words.len())
    else {
        return Ok(None);
    };
    let mut bytes = zeroed_bytes(engine, count * kind.width())?;
    let Some((values, words)) = engine.iterated_runs(object) else {
        return Ok(None);
    };
    let written = crate::ops::typed::write_numbers(&mut bytes, kind, values, words);
    Ok((written == count).then_some(bytes))
}

pub(super) fn data_view(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.data_view_prototype = prototype;
    let constructor = engine.make_constructor("DataView", 1, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_self_building_construct(constructor, |engine, _, args| {
        // Everything the window has to be is checked before anything is built, so a `new.target`
        // whose `prototype` throws is never asked about a view that could not have existed.
        let Some(buffer_index) = buffer_index(engine, Engine::arg(args, 0)) else {
            return engine.throw_type_error(Message::DataViewNotArrayBuffer, &[]);
        };
        // Compared in `u64`, as `ToIndex` counts, and a `usize` only once inside the buffer.
        let offset = engine.to_index(Engine::arg(args, 1), Message::InvalidOffset)?;
        if engine
            .buffer(buffer_index)
            .is_none_or(|buffer| buffer.detached)
        {
            return engine.throw_type_error(
                Message::TypedArrayDetachedErrorOperation,
                &["DataView constructor"],
            );
        }
        let available = engine
            .buffer(buffer_index)
            .map_or(0, |buffer| buffer.bytes.len());
        if offset > available as u64 {
            return engine.throw_range_error(Message::InvalidOffset, &[&offset.to_string()]);
        }
        let offset = offset as usize;
        let length = if Engine::arg(args, 2).is_undefined() {
            None
        } else {
            let count = engine.to_index(args[2], Message::InvalidDataViewLength)?;
            if offset as u64 + count > available as u64 {
                return engine
                    .throw_range_error(Message::InvalidDataViewLength, &[&count.to_string()]);
            }
            Some(count as usize)
        };
        let object = engine.new_object(engine.realm.data_view_prototype);
        engine.retarget(object)?;
        // The buffer may have been detached or resized by the `prototype` getter that `retarget`
        // just ran, so the window is measured against what is left of it.
        if engine
            .buffer(buffer_index)
            .is_none_or(|buffer| buffer.detached)
        {
            return engine.throw_type_error(
                Message::TypedArrayDetachedErrorOperation,
                &["DataView constructor"],
            );
        }
        let now = engine
            .buffer(buffer_index)
            .map_or(0, |buffer| buffer.bytes.len());
        if offset > now {
            return engine.throw_range_error(Message::InvalidOffset, &[&offset.to_string()]);
        }
        if let Some(count) = length.filter(|count| offset + count > now) {
            return engine.throw_range_error(Message::InvalidDataViewLength, &[&count.to_string()]);
        }
        let view = View {
            buffer: buffer_index,
            offset,
            length,
            kind: ElementKind::Raw,
        };
        let index = engine.alloc_internal(Internal::View(view));
        engine.attach_internal(object, index);
        Ok(Value::object(object.raw()))
    });
    engine.to_string_tag(prototype, "DataView");

    engine.getter(prototype, "buffer", |engine, this, _| {
        let view = require_raw(engine, this, "get DataView.prototype.buffer")?;
        Ok(engine.buffer_object(view.buffer))
    });
    // A view past the end of a shrunk buffer is out of bounds, as a detached one is, and both
    // answer zero.
    engine.realm.data_view_byte_length =
        engine.getter(prototype, "byteLength", |engine, this, _| {
            let view = require_raw(engine, this, "get DataView.prototype.byteLength")?;
            if engine.view_out_of_bounds(view) {
                return Ok(Value::int(0));
            }
            Ok(Value::from(engine.view_length(view)))
        });
    engine.getter(prototype, "byteOffset", |engine, this, _| {
        let view = require_raw(engine, this, "get DataView.prototype.byteOffset")?;
        if engine.view_out_of_bounds(view) {
            return Ok(Value::int(0));
        }
        Ok(Value::from(view.offset))
    });

    for (at, (name, kind)) in ACCESSORS.into_iter().enumerate() {
        let getter =
            engine.free_method(prototype, &format!("get{name}"), 1, GET_FNS[kind as usize]);
        let setter = engine.method(prototype, &format!("set{name}"), 2, SET_FNS[kind as usize]);
        // The ones compiled code reads and writes itself, by identity.
        if at < engine.realm.data_view_get.len() {
            engine.realm.data_view_get[at] = getter;
            engine.realm.data_view_set[at] = setter;
        }
    }
}

/// The eleven element kinds a `DataView` can read, and what they are called.
pub(super) const ACCESSORS: [(&str, ElementKind); 11] = [
    ("Int8", ElementKind::Int8),
    ("Uint8", ElementKind::Uint8),
    ("Int16", ElementKind::Int16),
    ("Uint16", ElementKind::Uint16),
    ("Int32", ElementKind::Int32),
    ("Uint32", ElementKind::Uint32),
    ("Float32", ElementKind::Float32),
    ("Float64", ElementKind::Float64),
    ("BigInt64", ElementKind::BigInt64),
    ("BigUint64", ElementKind::BigUint64),
    ("Float16", ElementKind::Float16),
];

/// One `getX`.
pub(super) fn get_view<const WHICH: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    let kind = ElementKind::all()[WHICH];
    let view = raw_view(engine, this, "get", kind)?;
    let at = engine.to_index(Engine::arg(args, 0), Message::InvalidDataViewAccessorOffset)?;
    // A one-byte read has no byte order to argue about, so the argument is ignored rather than
    // consulted, which matters because reading it can have a side effect.
    let little = kind.width() > 1 && engine.to_boolean(Engine::arg(args, 1));
    // Out of bounds is a `TypeError`, the view is not usable at all, while an index past a view
    // that *is* usable is a `RangeError`. Two different complaints, and the suite tells them apart.
    if engine.view_out_of_bounds(view) {
        return engine.throw_type_error(
            Message::TypedArrayValidateErrorOperation,
            &[&data_view_method("get", kind)],
        );
    }
    let span = engine.view_length(view);
    if at + kind.width() as u64 > span as u64 {
        return engine.throw_range_error(Message::InvalidDataViewAccessorOffset, &[]);
    }
    let offset = view.offset + at as usize;
    if kind.is_big() {
        let Some(buffer) = engine.buffer(view.buffer) else {
            return Ok(Value::UNDEFINED);
        };
        let mut raw = buffer.bytes.word(offset, 8);
        if !little {
            raw.reverse();
        }
        let number = if kind == ElementKind::BigInt64 {
            crate::heap::bigint::BigInt::from_i64(i64::from_le_bytes(raw))
        } else {
            crate::heap::bigint::BigInt::from_u64(u64::from_le_bytes(raw))
        };
        return Ok(engine.new_bigint(&number));
    }
    let Some(buffer) = engine.buffer(view.buffer) else {
        return Ok(Value::UNDEFINED);
    };
    Ok(buffer
        .bytes
        .read_range(offset, offset + kind.width(), |bytes| {
            read_at(bytes, 0, kind, little)
        })
        .unwrap_or(Value::UNDEFINED))
}

/// One `setX`.
pub(super) fn set_view<const WHICH: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    let kind = ElementKind::all()[WHICH];
    let view = raw_view(engine, this, "set", kind)?;
    // Bytes that cannot change are refused before anything is even coerced.
    if engine.view_immutable(view) {
        return engine.throw_type("this view's buffer is immutable");
    }
    let at = engine.to_index(Engine::arg(args, 0), Message::InvalidDataViewAccessorOffset)?;
    // A `BigInt64Array`'s bytes take a `BigInt` and nothing else, so the conversion, which is what
    // throws for an ordinary number, happens before anything is checked.
    let bits = if kind.is_big() {
        // The low sixty-four bits, whatever the number's size or sign, the width is fixed, and
        // `ToBigInt64` is defined as wrapping rather than as failing.
        Some(engine.to_bigint(Engine::arg(args, 1))?.low_u64())
    } else {
        None
    };
    let number = if kind.is_big() {
        0.0
    } else {
        engine.to_number(Engine::arg(args, 1))?
    };
    let little = kind.width() > 1 && engine.to_boolean(Engine::arg(args, 2));
    if engine.view_out_of_bounds(view) {
        return engine.throw_type_error(
            Message::TypedArrayValidateErrorOperation,
            &[&data_view_method("set", kind)],
        );
    }
    let span = engine.view_length(view);
    if at + kind.width() as u64 > span as u64 {
        return engine.throw_range_error(Message::InvalidDataViewAccessorOffset, &[]);
    }
    let offset = view.offset + at as usize;
    if let Some(bits) = bits {
        let mut raw = bits.to_le_bytes();
        if !little {
            raw.reverse();
        }
        if let Some(buffer) = engine.buffer_mut(view.buffer) {
            buffer.bytes.put(offset, &raw);
        }
        return Ok(Value::UNDEFINED);
    }
    if let Some(buffer) = engine.buffer_mut(view.buffer) {
        buffer
            .bytes
            .write_range(offset, offset + kind.width(), |bytes| {
                write_at(bytes, 0, kind, number, little);
            });
    }
    Ok(Value::UNDEFINED)
}

/// The `DataView` a `getX` or `setX` is called on, naming it only to refuse.
pub(super) fn raw_view(
    engine: &mut Engine,
    this: Value,
    verb: &str,
    kind: ElementKind,
) -> JsResult<View> {
    raw_of(engine, this).ok_or_else(|| incompatible(engine, &data_view_method(verb, kind), this))
}

/// The name a `DataView` method goes by, `DataView.prototype.getInt8`, which a refusal names.
pub(super) fn data_view_method(verb: &str, kind: ElementKind) -> String {
    let name = kind.name().trim_end_matches("Array");
    format!("DataView.prototype.{verb}{name}")
}

/// The reader for each kind.
pub(super) const GET_FNS: [crate::function::NativeFn; 12] = [
    get_view::<0>,
    get_view::<1>,
    get_view::<2>,
    get_view::<3>,
    get_view::<4>,
    get_view::<5>,
    get_view::<6>,
    get_view::<7>,
    get_view::<8>,
    get_view::<9>,
    get_view::<10>,
    get_view::<11>,
];

/// The writer for each kind.
pub(super) const SET_FNS: [crate::function::NativeFn; 12] = [
    set_view::<0>,
    set_view::<1>,
    set_view::<2>,
    set_view::<3>,
    set_view::<4>,
    set_view::<5>,
    set_view::<6>,
    set_view::<7>,
    set_view::<8>,
    set_view::<9>,
    set_view::<10>,
    set_view::<11>,
];

// The eleven iteration methods

/// `forEach`, run the callback, answer nothing.
pub(super) const WALK_FOR_EACH: u8 = 0;
/// `map`, a new typed array of the same kind.
pub(super) const WALK_MAP: u8 = 1;
/// `filter`, a new one holding what the callback kept.
pub(super) const WALK_FILTER: u8 = 2;
/// `some`, whether any answer was true.
pub(super) const WALK_SOME: u8 = 3;
/// `every`, whether all were.
pub(super) const WALK_EVERY: u8 = 4;
/// `find`, the first element the callback liked.
pub(super) const WALK_FIND: u8 = 5;
/// `findIndex`, where it was.
pub(super) const WALK_FIND_INDEX: u8 = 6;
/// `findLast`, the same, from the end.
pub(super) const WALK_FIND_LAST: u8 = 7;
/// `findLastIndex`, the same again.
pub(super) const WALK_FIND_LAST_INDEX: u8 = 8;

/// What each of the nine is called, by its number.
pub(super) const WALK_NAMES: [&str; 9] = [
    "forEach",
    "map",
    "filter",
    "some",
    "every",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
];

/// The nine of them, which differ only in what they do with each answer.
pub(super) fn walk<const WHICH: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    engine.waiting_on_callbacks(|engine| walk_each::<WHICH>(engine, this, args))
}

/// [`walk`], noted as waiting on its callbacks.
pub(super) fn walk_each<const WHICH: u8>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    let view = require_view(engine, this, WALK_NAMES[WHICH as usize])?;
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        let shown = engine.describe(callback);
        return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
    }
    let callback = engine.prepare_callback(callback);
    // Held across every call into the callback, a `Value` in a Rust local is nowhere the collector
    // looks, and this one is passed again on the next turn.
    let this_arg = Engine::arg(args, 1);
    engine.root(this_arg);
    // The length is fixed before the walk, which carries on through a detach seeing `undefined`.
    let length = engine.view_length(view);
    let backwards = matches!(WHICH, WALK_FIND_LAST | WALK_FIND_LAST_INDEX);

    // `map` builds its destination *before* it visits anything, and writes each answer as it comes,
    // a species constructor that throws means the callback is never called at all.
    let destination = if WHICH == WALK_MAP {
        Some(species_create(
            engine,
            this,
            view.kind,
            &[Value::from(length)],
            true,
            "map",
        )?)
    } else {
        None
    };
    // The destination was made a line ago and is written into once per callback. `kept` is a plain
    // `Vec` of whatever the callback handed back. Neither is anywhere the collector looks.
    if let Some(destination) = destination {
        engine.root_object(destination);
    }
    let mut kept = Vec::new();
    // Counted rather than listed, a list of the indices of a four-gigabyte array is thirty-two
    // gigabytes, and a `find` that stops at the thousandth element needs none of it.
    for step in 0..length {
        let index = if backwards { length - 1 - step } else { step };
        engine.count_step()?;
        let value = engine.read_element(view, index).unwrap_or(Value::UNDEFINED);
        let answer = engine.call_prepared_callback(
            &callback,
            this_arg,
            &[value, Value::from(index), this],
        )?;
        match WHICH {
            WALK_MAP => {
                if let Some(object) = destination
                    && let Some(target) = engine.typed_array_of(object)
                {
                    engine.write_element(target, index, answer)?;
                }
            }
            WALK_FILTER => {
                if engine.to_boolean(answer) {
                    kept.push(value);
                    // `filter` keeps what the callback said yes to and writes them all at the end.
                    // Between the two is the rest of the walk.
                    engine.root(value);
                }
            }
            WALK_SOME => {
                if engine.to_boolean(answer) {
                    return Ok(Value::TRUE);
                }
            }
            WALK_EVERY => {
                if !engine.to_boolean(answer) {
                    return Ok(Value::FALSE);
                }
            }
            WALK_FIND | WALK_FIND_LAST => {
                if engine.to_boolean(answer) {
                    return Ok(value);
                }
            }
            WALK_FIND_INDEX | WALK_FIND_LAST_INDEX if engine.to_boolean(answer) => {
                return Ok(Value::from(index));
            }
            _ => {}
        }
    }
    match WHICH {
        WALK_SOME => Ok(Value::FALSE),
        WALK_EVERY => Ok(Value::TRUE),
        WALK_FIND | WALK_FIND_LAST => Ok(Value::UNDEFINED),
        WALK_FIND_INDEX | WALK_FIND_LAST_INDEX => Ok(Value::int(-1)),
        WALK_MAP => {
            let object = destination.expect("`map` built its destination first");
            Ok(Value::object(object.raw()))
        }
        WALK_FILTER => {
            let object = species_create(
                engine,
                this,
                view.kind,
                &[Value::from(kept.len())],
                true,
                "filter",
            )?;
            write_all(engine, object, &kept)?;
            Ok(Value::object(object.raw()))
        }
        _ => Ok(Value::UNDEFINED),
    }
}

/// `reduce` and `reduceRight`.
pub(super) fn fold<const BACKWARDS: bool>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    engine.waiting_on_callbacks(|engine| fold_each::<BACKWARDS>(engine, this, args))
}

/// [`fold`], noted as waiting on its callbacks.
pub(super) fn fold_each<const BACKWARDS: bool>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    let view = require_view(
        engine,
        this,
        if BACKWARDS { "reduceRight" } else { "reduce" },
    )?;
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        let site = engine.default_call_site(callback);
        return engine.throw_type_error(Message::CalledNonCallable, &[&site]);
    }
    let callback = engine.prepare_callback(callback);
    let length = engine.view_length(view);
    let order: Vec<usize> = if BACKWARDS {
        (0..length).rev().collect()
    } else {
        (0..length).collect()
    };
    let mut walking = order.into_iter();
    let mut total = if args.len() > 1 {
        args[1]
    } else {
        // With no seed the first element is the seed, and an empty array has neither.
        match walking.next() {
            Some(index) => engine.read_element(view, index).unwrap_or(Value::UNDEFINED),
            None => return engine.throw_type_error(Message::ReduceNoInitial, &[]),
        }
    };
    for index in walking {
        engine.count_step()?;
        let value = engine.read_element(view, index).unwrap_or(Value::UNDEFINED);
        total = engine.call_prepared_callback(
            &callback,
            Value::UNDEFINED,
            &[total, value, Value::from(index), this],
        )?;
    }
    Ok(total)
}

/// Every element of a view, read out before anything else runs.
///
/// A callback may detach the buffer and the walk carries on, so the elements are read first.
pub(super) fn snapshot(engine: &mut Engine, view: View) -> Vec<Value> {
    let length = engine.view_length(view);
    (0..length)
        .map(|index| engine.read_element(view, index).unwrap_or(Value::UNDEFINED))
        .collect()
}

/// One of the three iterators, over a typed array's elements. `method` is which.
pub(super) fn iterator_over(engine: &mut Engine, this: Value, kind: i32, method: &str) -> JsResult {
    require_view(engine, this, method)?;
    crate::builtins::array::make_array_iterator(engine, this, kind)
}

/// The view a typed-array method's receiver is, or `None` for anything else.
pub(super) fn this_view(engine: &Engine, this: Value) -> Option<View> {
    if !this.is_object() {
        return None;
    }
    engine.typed_array_of(ObjectId::from_raw(this.as_handle()))
}

/// The same, insisting the buffer is still there, `ValidateTypedArray`.
///
/// A program can detach a buffer at any moment, from inside a callback too. `method` words the
/// refusals.
pub(super) fn require_view(engine: &mut Engine, this: Value, method: &str) -> JsResult<View> {
    let Some(view) = this_view(engine, this) else {
        return Err(not_a_typed_array(engine, this, method));
    };
    if engine.view_out_of_bounds(view) {
        return Err(detached_view(engine, method));
    }
    Ok(view)
}

/// A `%TypedArray%.prototype` receiver that is no typed array, worded.
pub(super) fn not_a_typed_array(engine: &mut Engine, this: Value, method: &str) -> Value {
    if matches!(
        method,
        "at" | "subarray"
            | "slice"
            | "join"
            | "sort"
            | "toReversed"
            | "toSorted"
            | "toLocaleString"
    ) {
        return incompatible(engine, &format!("%TypedArray%.prototype.{method}"), this);
    }
    engine.new_type_error(Message::NotTypedArray, &[])
}

/// A typed array whose buffer is detached or shrunk, refused in `ValidateTypedArray`'s words.
pub(super) fn detached_view(engine: &mut Engine, method: &str) -> Value {
    let name = if method == "findLastIndex" {
        "findIndexLast"
    } else {
        method
    };
    let full = format!("%TypedArray%.prototype.{name}");
    let message = if matches!(method, "reduce" | "keys") {
        Message::TypedArrayDetachedErrorOperation
    } else {
        Message::TypedArrayValidateErrorOperation
    };
    engine.new_type_error(message, &[&full])
}

/// The same, for a method that is going to write.
///
/// `ValidateTypedArray(O, order, ~write~)`, an immutable buffer is refused up front rather than
/// swallowing the writes one at a time, so `fill` on one throws before it coerces its arguments.
pub(super) fn require_writable(engine: &mut Engine, this: Value, method: &str) -> JsResult<View> {
    let view = require_view(engine, this, method)?;
    if engine.view_immutable(view) {
        return engine.throw_type(&format!("`{method}` cannot write to an immutable buffer"));
    }
    Ok(view)
}

/// `%TypedArray%.prototype.byteOffset` of `this`, zero for a view out of bounds or detached.
///
/// Compiled code calls it in place of the getter ([`crate::jit`]).
///
/// # Errors
/// A `TypeError` for anything but a typed array.
pub(crate) fn typed_byte_offset(engine: &mut Engine, this: Value) -> JsResult {
    let view = require_typed(engine, this, "get TypedArray.prototype.byteOffset")?;
    if engine.view_out_of_bounds(view) {
        return Ok(Value::int(0));
    }
    Ok(Value::from(view.offset))
}

/// `%TypedArray%.prototype.buffer` of `this`, the same `ArrayBuffer` each time, made when first
/// asked for where the view held its own bytes.
///
/// Compiled code calls it in place of the getter ([`crate::jit`]).
///
/// # Errors
/// A `TypeError` for anything but a typed array.
pub(crate) fn typed_buffer(engine: &mut Engine, this: Value) -> JsResult {
    let view = require_typed(engine, this, "get %TypedArray%.prototype.buffer")?;
    Ok(engine.buffer_object(view.buffer))
}

/// A typed array, insisting, but not on its buffer still being there.
///
/// For the four window accessors and `subarray`. `method` is the full name a refusal says.
pub(super) fn require_typed(engine: &mut Engine, this: Value, method: &str) -> JsResult<View> {
    match this_view(engine, this) {
        Some(view) => Ok(view),
        None => Err(incompatible(engine, method, this)),
    }
}

/// The `DataView` a method's receiver is, insisting. `method` is the full name a refusal says.
pub(super) fn require_raw(engine: &mut Engine, this: Value, method: &str) -> JsResult<View> {
    raw_of(engine, this).ok_or_else(|| incompatible(engine, method, this))
}

/// The `DataView` `this` is, if it is one.
pub(super) fn raw_of(engine: &Engine, this: Value) -> Option<View> {
    this.is_object()
        .then(|| engine.view_of(ObjectId::from_raw(this.as_handle())))
        .flatten()
        .filter(|view| view.kind == ElementKind::Raw)
}

/// A fresh typed array of a kind and length, `TypedArraySpeciesCreate`.
///
/// What species hands back is checked, a typed array in bounds, long enough and of the same content
/// type.
pub(super) fn species_create(
    engine: &mut Engine,
    source: Value,
    kind: ElementKind,
    args: &[Value],
    write: bool,
    method: &str,
) -> JsResult<ObjectId> {
    let object = ObjectId::from_raw(source.as_handle());
    // An untouched plain constructor and species make the array directly.
    if engine.plain_typed_species(object, kind) {
        match *args {
            [count]
                if count.is_number()
                    && count.as_number() >= 0.0
                    && count.as_number() <= 4_294_967_295.0 =>
            {
                return fresh_typed_array(engine, kind, count.as_number() as u64);
            }
            [buffer, offset] | [buffer, offset, _] if offset.is_number() => {
                // `subarray` passes the length it worked out, or none for a view that tracks its
                // buffer. Anything else is for the constructor.
                let asked = match args.get(2) {
                    Some(count) if count.is_number() => Some(Some(count.as_number() as u64)),
                    Some(_) => None,
                    None => Some(None),
                };
                if let Some(asked) = asked
                    && let Some(buffer_index) = buffer_index(engine, buffer)
                {
                    let view =
                        checked_view(engine, kind, buffer_index, offset.as_number() as u64, asked)?;
                    let proto = engine.realm.typed_array_prototypes[kind as usize];
                    return Ok(engine.new_view_object(proto, view));
                }
            }
            _ => {}
        }
    }
    let default = Value::object(engine.realm.typed_array_constructors[kind as usize].raw());
    let key = engine.key("constructor");
    let found = engine.get(object, key)?;
    let constructor = if found.is_undefined() {
        default
    } else if found.is_object() {
        let species_key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Species));
        let species = engine.get(ObjectId::from_raw(found.as_handle()), species_key)?;
        if species.is_nullish() {
            default
        } else {
            species
        }
    } else {
        return engine.throw_type_error(Message::ConstructorNotReceiver, &[]);
    };
    if !engine.is_constructor(constructor) {
        return engine.throw_type_error(Message::SpeciesNotConstructor, &[]);
    }
    let made = engine.construct(constructor, args, constructor)?;
    let Some((out, view)) = made
        .is_object()
        .then(|| ObjectId::from_raw(made.as_handle()))
        .and_then(|out| engine.typed_array_of(out).map(|view| (out, view)))
    else {
        return Err(incompatible(
            engine,
            &format!("%TypedArray%.prototype.{method}"),
            made,
        ));
    };
    if engine.view_out_of_bounds(view) {
        return Err(detached_view(engine, method));
    }
    // A method that is going to fill what it was given cannot be given something unfillable.
    if write && engine.view_immutable(view) {
        return engine.throw_type("a typed array species constructor returned an immutable buffer");
    }
    if let [only] = args
        && only.is_number()
        && (engine.view_length(view) as f64) < only.as_number()
    {
        return engine.throw_type_error(Message::TypedArrayTooShort, &[]);
    }
    if view.kind.is_big() != kind.is_big() {
        return engine.throw_type_error(Message::BigIntMixedTypes, &[]);
    }
    Ok(out)
}

/// `TypedArrayCreateFromConstructor`, insisting on what the constructor gave back.
///
/// A longer or different array is allowed, a shorter one or a non-array refused, named by `method`.
pub(super) fn own_kind(engine: &Engine, constructor: Value) -> Option<ElementKind> {
    let id = constructor.is_object().then(|| constructor.as_handle())?;
    ElementKind::all()
        .into_iter()
        .find(|kind| engine.realm.typed_array_constructors[*kind as usize].raw() == id)
}

pub(super) fn build_from_constructor(
    engine: &mut Engine,
    constructor: Value,
    length: u64,
    method: &str,
) -> JsResult<ObjectId> {
    // One of the realm's own constructors builds what `new` of it would, which is a fresh array of
    // its kind, no species, no `new.target` to ask.
    if let Some(kind) = own_kind(engine, constructor)
        && (length as f64) <= 9_007_199_254_740_991.0
    {
        return fresh_typed_array(engine, kind, length);
    }
    if !engine.is_constructor(constructor) {
        let shown = engine.describe(constructor);
        return engine.throw_type_error(Message::NotConstructor, &[&shown]);
    }
    let made = engine.construct(constructor, &[Value::from(length)], constructor)?;
    let Some((object, view)) = made
        .is_object()
        .then(|| ObjectId::from_raw(made.as_handle()))
        .and_then(|object| engine.typed_array_of(object).map(|view| (object, view)))
    else {
        return Err(incompatible(engine, method, made));
    };
    if engine.view_out_of_bounds(view) {
        return engine.throw_type_error(Message::TypedArrayValidateErrorOperation, &[method]);
    }
    // `from` and `of` are going to fill what they were given, so they cannot be given a window
    // onto bytes that will never change.
    if engine.view_immutable(view) {
        return engine.throw_type("a typed array constructor returned an immutable buffer");
    }
    if (engine.view_length(view) as u64) < length {
        return engine.throw_type_error(Message::TypedArrayTooShort, &[]);
    }
    Ok(object)
}

pub(super) fn new_typed_array(engine: &mut Engine, kind: ElementKind, length: usize) -> ObjectId {
    typed_array_over(engine, kind, vec![0; length * kind.width()])
}

/// A typed array of `kind` over a buffer of exactly `bytes`, in the running realm.
///
/// A remainder shorter than one element stays in the buffer. [`Engine::new_typed_array`] refuses
/// such a length first.
pub(crate) fn typed_array_over(engine: &mut Engine, kind: ElementKind, bytes: Vec<u8>) -> ObjectId {
    let proto = engine.realm.typed_array_prototypes[kind as usize];
    typed_over_own(engine, proto, kind, bytes)
}

/// Fills a fresh typed array from a list of values.
pub(super) fn write_all(engine: &mut Engine, object: ObjectId, values: &[Value]) -> JsResult<()> {
    let Some(view) = engine.typed_array_of(object) else {
        return Ok(());
    };
    // Writing an element coerces it, and coercing runs `valueOf`, so the array being filled and the
    // values still waiting to go into it both have to outlive a call into JavaScript.
    engine.root_object(object);
    engine.root_all(values);
    for (index, &value) in values.iter().enumerate() {
        engine.write_element(view, index, value)?;
    }
    Ok(())
}

/// Sorts with a comparator that may throw, stably.
///
/// The `PowerSort` of [`array::merge_sort`], minimizing comparator calls.
///
/// # Errors
/// Whatever the comparator throws.
///
/// [`array::merge_sort`]: crate::builtins::array::merge_sort
pub(super) fn sort_with(
    engine: &mut Engine,
    values: &mut [Value],
    comparator: Value,
) -> JsResult<()> {
    crate::builtins::array::merge_sort(engine, values, comparator)
}
