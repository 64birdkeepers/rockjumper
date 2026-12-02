// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ArrayBuffer`s over memory the host owns, without a copy.
//!
//! The host keeps the memory valid until the engine calls its `free`, exactly once, when the buffer
//! is detached or collected. The engine holds the address only for one closure or one compiled
//! body's run, and a foreign buffer is never resizable.

use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::table::{Buffer, Bytes, ElementKind, Foreign, Internal};
use crate::value::Value;

/// What [`Engine::byte_holder`] found a value to be.
///
/// [`Engine::byte_holder`]: crate::Engine::byte_holder
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ByteHolder {
    /// A view of a buffer rather than the buffer itself.
    pub view: bool,
    /// A typed array, which is a view. A `DataView` is a view and not one.
    pub typed_array: bool,
    /// Whether the buffer it is, or views, was detached.
    pub detached: bool,
}

/// What [`Engine::buffer_source`] found a value to be, as Web IDL's `BufferSource` asks.
///
/// `(ArrayBufferView or ArrayBuffer)`, with its element kind, length, sharing, resizability and
/// writability, before converting.
///
/// [`Engine::buffer_source`]: crate::Engine::buffer_source
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BufferSource {
    /// What its elements are, `None` for an `ArrayBuffer`.
    ///
    /// [`ElementKind::Raw`] for a `DataView`, which has no element kind of its own.
    pub kind: Option<ElementKind>,
    /// How many elements it spans, bytes for a `DataView` or a buffer.
    ///
    /// Zero for a detached buffer and a view past a resized buffer's end, alike.
    pub elements: usize,
    /// How many bytes it spans.
    pub bytes: usize,
    /// Where those bytes start in the buffer underneath, which is zero for a buffer itself.
    pub offset: usize,
    /// Whether the bytes are shared between agents, as a `SharedArrayBuffer`'s are.
    ///
    /// Also a shared `WebAssembly.Memory`'s. An operation without `[AllowShared]` refuses it.
    pub shared: bool,
    /// Whether the buffer may still change size underneath.
    ///
    /// A resizable `ArrayBuffer`, a growable `SharedArrayBuffer`, or a wasm memory's
    /// `toResizableBuffer`.
    pub resizable: bool,
    /// Whether its bytes may not be written, an immutable `ArrayBuffer`.
    ///
    /// [`Engine::write_bytes`] refuses it.
    ///
    /// [`Engine::write_bytes`]: crate::Engine::write_bytes
    pub immutable: bool,
    /// Whether the buffer it is, or views, was detached.
    pub detached: bool,
}

/// `ArrayBuffer`s and typed arrays over the host's memory.
impl crate::Engine {
    /// An `ArrayBuffer` over `len` bytes at `ptr`, which the host still owns.
    ///
    /// `free` is called once, when the engine is finished, on detach, or on collection.
    ///
    /// # Safety
    /// `ptr` must be valid for reads and writes of `len` bytes until `free` has run, and no other
    /// Rust reference to that memory may be live while the engine holds it, as
    /// [`host::buffer`] says.
    ///
    /// [`host::buffer`]: crate::host::buffer
    #[must_use]
    pub unsafe fn new_external_array_buffer(
        &mut self,
        ptr: *mut u8,
        len: usize,
        free: Box<dyn FnOnce(*mut u8, usize)>,
    ) -> Value {
        // SAFETY: forwarded to the caller, who has just made the same promise to us.
        unsafe { self.external_array_buffer(ptr, len, free, true) }
    }

    /// [`Self::new_external_array_buffer`], its bytes counted as made where `fresh`.
    ///
    /// A wasm memory grown or given another kind of buffer is the same bytes under a new buffer,
    /// what it grew by counted already.
    ///
    /// # Safety
    /// As [`Self::new_external_array_buffer`].
    pub(crate) unsafe fn external_array_buffer(
        &mut self,
        ptr: *mut u8,
        len: usize,
        free: Box<dyn FnOnce(*mut u8, usize)>,
        fresh: bool,
    ) -> Value {
        // SAFETY: forwarded to the caller, who has just made the same promise to us.
        let foreign = unsafe { Foreign::new(ptr, len, free) };
        let object = self.new_object(self.realm.array_buffer_prototype);
        let buffer = Buffer {
            bytes: Bytes::Foreign(foreign),
            detached: false,
            // Never, growing means moving, and the host's memory is where the host put it.
            max_length: None,
            shared: false,
            immutable: false,
            wasm_memory: false,
            detach_key: Value::UNDEFINED,
            owner: object,
            realm: self.realm_index,
            kind: ElementKind::Raw,
        };
        let index = if fresh {
            self.alloc_internal(Internal::Buffer(buffer))
        } else {
            self.place_internal(Internal::Buffer(buffer))
        };
        self.attach_internal(object, index);
        Value::object(object.raw())
    }

    /// An `ArrayBuffer` over a host's bytes, handed back to `give_back` when the buffer goes.
    ///
    /// Safe, since the `Vec` is leaked into the engine and reclaimed by the closure.
    pub fn lend_array_buffer(
        &mut self,
        bytes: Vec<u8>,
        give_back: impl FnOnce(Vec<u8>) + 'static,
    ) -> Value {
        let mut bytes = std::mem::ManuallyDrop::new(bytes);
        let (ptr, len, capacity) = (bytes.as_mut_ptr(), bytes.len(), bytes.capacity());
        let give_back = move |ptr: *mut u8, len: usize| {
            // SAFETY: these are exactly the three numbers the `Vec` was taken apart into, same
            // pointer, same length, same capacity, which is the documented way to put one back
            // together. It happens once, because `Bytes::release` calls this once.
            give_back(unsafe { Vec::from_raw_parts(ptr, len, capacity) });
        };
        // SAFETY: the `Vec` has been forgotten, so this is the only pointer to its buffer and it
        // is valid for `len` bytes until the closure above rebuilds it.
        unsafe { self.new_external_array_buffer(ptr, len, Box::new(give_back)) }
    }

    /// The unchecked half of [`Api::with_bytes`](crate::Api::with_bytes), for the engine.
    pub(crate) fn with_bytes<R>(
        &self,
        object: ObjectId,
        body: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        let (index, at, len) = self.byte_span(object)?;
        let buffer = self.buffer(index)?;
        if at
            .checked_add(len)
            .is_none_or(|end| end > buffer.bytes.len())
        {
            return Some(body(&[]));
        }
        buffer.bytes.read_range(at, at + len, body)
    }

    /// The unchecked half of [`Api::with_bytes_mut`](crate::Api::with_bytes_mut), for the engine.
    pub(crate) fn with_bytes_mut<R>(
        &mut self,
        object: ObjectId,
        body: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        let (index, at, len) = self.byte_span(object)?;
        if self.buffer(index)?.immutable {
            return None;
        }
        let buffer = self.buffer_mut(index)?;
        if at
            .checked_add(len)
            .is_none_or(|end| end > buffer.bytes.len())
        {
            return Some(body(&mut []));
        }
        buffer.bytes.write_range(at, at + len, body)
    }

    /// Where the bytes of a typed array, `DataView` or `ArrayBuffer` lie, and how many.
    ///
    /// For native code that keeps the address, until the buffer is detached, resized or collected,
    /// `None` for shared or detached bytes. A write through it is not checked for immutability.
    #[must_use]
    pub fn bytes_address(&mut self, object: ObjectId) -> Option<(*mut u8, usize)> {
        self.door_object(object);
        let (index, at, len) = self.byte_span(object)?;
        let (base, total) = self.buffer_mut(index)?.bytes.own_span()?;
        if at.checked_add(len).is_none_or(|end| end > total) {
            return Some((base, 0));
        }
        Some((base.wrapping_add(at), len))
    }

    /// The buffer a typed array or `DataView` views, read from the view's slot.
    ///
    /// Not through the `buffer` property, which a program may have replaced. `None` for anything
    /// else.
    #[must_use]
    pub fn view_buffer(&mut self, value: Value) -> Option<Value> {
        self.door(value);
        let view = self.view_of(value.as_object()?)?;
        self.buffer(view.buffer)?;
        Some(self.buffer_object(view.buffer))
    }

    /// Keys a buffer.
    ///
    /// Only a detach naming the same key ([`Api::detach_array_buffer`]) takes its bytes, and
    /// `transfer` and structured clone refuse it, as WebGPU's mapped ranges need.
    ///
    /// [`Api::detach_array_buffer`]: crate::Api::detach_array_buffer
    pub fn set_detach_key(&mut self, buffer: Value, key: Value) -> bool {
        self.door(buffer);
        self.door(key);
        let Some(index) = crate::builtins::typed::buffer_index(self, buffer) else {
            return false;
        };
        match self.buffer_mut(index) {
            Some(held) if !held.shared => {
                held.detach_key = key;
                true
            }
            _ => false,
        }
    }

    /// The bytes of two views at once, for the length of one closure.
    ///
    /// [`Api::with_bytes`] borrows the engine, so it cannot open two. Both borrows are
    /// immutable, so the windows may overlap. `None` when either is not a view or a buffer.
    ///
    /// [`Api::with_bytes`]: crate::Api::with_bytes
    pub fn with_two_bytes<R>(
        &self,
        first: ObjectId,
        second: ObjectId,
        body: impl FnOnce(&[u8], &[u8]) -> R,
    ) -> Option<R> {
        self.door_object(first);
        self.door_object(second);
        let (left_index, left_at, left_len) = self.byte_span(first)?;
        let (right_index, right_at, right_len) = self.byte_span(second)?;
        let left = self.buffer(left_index)?;
        let right = self.buffer(right_index)?;
        // A range that is not all there is read as no bytes at all, as `with_bytes` reads it.
        let whole = |bytes: &Bytes, at: usize, len: usize| {
            if at.checked_add(len).is_some_and(|end| end <= bytes.len()) {
                (at, at + len)
            } else {
                (0, 0)
            }
        };
        let (left_from, left_to) = whole(&left.bytes, left_at, left_len);
        let (right_from, right_to) = whole(&right.bytes, right_at, right_len);
        // Nested, since `Bytes::read_range` lends a slice only for its closure, so both slices are
        // live together.
        left.bytes.read_range(left_from, left_to, |a| {
            right.bytes.read_range(right_from, right_to, |b| body(a, b))
        })?
    }

    /// Copies bytes from one view into another, and answers how many moved.
    ///
    /// Through a small stack window in blocks, so overlap is handled. `None` when either is not a
    /// view or the target is immutable.
    pub fn copy_bytes(
        &mut self,
        source: ObjectId,
        target: ObjectId,
        target_at: usize,
        source_at: usize,
        source_end: usize,
    ) -> Option<usize> {
        self.door_object(source);
        self.door_object(target);
        let (source_index, source_offset, source_len) = self.byte_span(source)?;
        let (target_index, target_offset, target_len) = self.byte_span(target)?;
        if self.buffer(target_index)?.immutable {
            return None;
        }

        let from = source_at.min(source_len);
        let to = source_end.min(source_len).max(from);
        let room = target_len.saturating_sub(target_at.min(target_len));
        let count = (to - from).min(room);
        if count == 0 {
            return Some(0);
        }

        // The same buffer on both sides, as a ring buffer compacting itself, is a `memmove` by
        // `copy_within`.
        let source_start = source_offset + from;
        let target_start = target_offset + target_at.min(target_len);
        if source_index == target_index {
            self.buffer_mut(source_index)?
                .bytes
                .copy_within(source_start, target_start, count);
            return Some(count);
        }

        // Different buffers read one side out and write the other, the `Vec` bounded by what was
        // asked, since the side table lends one borrow kind at a time.
        let chunk = self
            .buffer(source_index)?
            .bytes
            .slice(source_start, source_start + count);
        self.buffer_mut(target_index)?
            .bytes
            .put(target_start, &chunk);
        Some(count)
    }

    /// How many bytes it spans, or `None` for an object that spans none.
    ///
    /// Zero for a detached buffer or an out-of-bounds view, as [`Api::with_bytes`] gives
    /// an empty slice for them.
    ///
    /// [`Api::with_bytes`]: crate::Api::with_bytes
    #[must_use]
    pub fn byte_length(&self, object: ObjectId) -> Option<usize> {
        self.door_object(object);
        self.byte_span(object).map(|(_, _, len)| len)
    }

    /// A copy of the bytes, for a caller needing them past the call.
    ///
    /// A caller that does not should use [`Api::with_bytes`] and avoid the copy.
    ///
    /// [`Api::with_bytes`]: crate::Api::with_bytes
    #[must_use]
    pub fn read_bytes(&self, object: ObjectId) -> Option<Vec<u8>> {
        self.door_object(object);
        self.with_bytes(object, <[u8]>::to_vec)
    }

    /// Copies `source` in at `at`, and answers how many bytes were written.
    ///
    /// Short rather than failing where `source` does not fit, as a runtime's reads into a buffer
    /// want.
    pub fn write_bytes(&mut self, object: ObjectId, at: usize, source: &[u8]) -> Option<usize> {
        self.door_object(object);
        self.with_bytes_mut(object, |target| {
            let Some(window) = target.get_mut(at..) else {
                return 0;
            };
            let wrote = window.len().min(source.len());
            window[..wrote].copy_from_slice(&source[..wrote]);
            wrote
        })
    }

    /// Which buffer an object reads, where in it, and for how many bytes.
    fn byte_span(&self, object: ObjectId) -> Option<(u32, usize, usize)> {
        if let Some(view) = self.view_of(object) {
            // Zero for a detached buffer or a view hanging past the end of a resizable one, both
            // of which the specification treats as holding nothing.
            return Some((view.buffer, view.offset, self.view_byte_length(view)));
        }
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(Internal::Buffer(buffer)) => {
                let len = if buffer.detached {
                    0
                } else {
                    buffer.bytes.len()
                };
                Some((index, 0, len))
            }
            _ => None,
        }
    }

    /// Which kind of byte holder a value is, and whether its buffer was detached.
    ///
    /// What a host function checks before [`Self::read_bytes`]. [`Self::buffer_source`] answers
    /// more.
    #[must_use]
    pub fn byte_holder(&self, value: Value) -> Option<ByteHolder> {
        self.door(value);
        let object = value.as_object()?;
        if let Some(view) = self.view_of(object) {
            let detached = self
                .buffer(view.buffer)
                .is_none_or(|buffer| buffer.detached);
            return Some(ByteHolder {
                typed_array: view.kind != ElementKind::Raw,
                view: true,
                detached,
            });
        }
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize) {
            Some(Internal::Buffer(buffer)) => Some(ByteHolder {
                typed_array: false,
                view: false,
                detached: buffer.detached,
            }),
            _ => None,
        }
    }

    /// The whole of what a `BufferSource` is, as [`BufferSource`] explains.
    ///
    /// `None` for neither a view nor a buffer. [`Self::byte_holder`] is the cheap half.
    #[must_use]
    pub fn buffer_source(&self, value: Value) -> Option<BufferSource> {
        self.door(value);
        let object = value.as_object()?;
        let (index, offset, bytes) = self.byte_span(object)?;
        let buffer = self.buffer(index)?;
        let kind = self.view_of(object).map(|view| view.kind);
        Some(BufferSource {
            kind,
            elements: bytes / kind.map_or(1, ElementKind::width),
            bytes,
            offset,
            shared: buffer.shared,
            resizable: buffer.max_length.is_some(),
            immutable: buffer.immutable,
            detached: buffer.detached,
        })
    }

    /// A typed array of `kind` over the host's bytes, in the running realm.
    ///
    /// As `%Uint8Array%` would be read there, so `TextEncoder.encode` needs no constructor call.
    /// `None` for [`ElementKind::Raw`] and a byte count that is not whole elements.
    #[must_use]
    pub fn new_typed_array(&mut self, kind: ElementKind, bytes: Vec<u8>) -> Option<Value> {
        if kind == ElementKind::Raw || !bytes.len().is_multiple_of(kind.width()) {
            return None;
        }
        let object = crate::builtins::typed::typed_array_over(self, kind, bytes);
        Some(Value::object(object.raw()))
    }
}
