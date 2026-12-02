// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading and writing the bytes behind a typed array or a `DataView`.
//!
//! An element is bytes at an offset, present only while the index is in range, so
//! `1 in new Int8Array(1)` is false and a write past the end does nothing. A detached buffer's
//! views report length zero, every operation here checking for it.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ElementsRef, HOLE_NAN, ObjectData, ObjectId, PropertyKey};
use crate::heap::table::{Buffer, Bytes, ElementKind, Internal, View};
use crate::message::Message;
use crate::realm::WellKnown;
use crate::value::Value;

/// The view of a typed array whose own bytes are in slot `index` ([`Internal::OwnView`]).
///
/// All of them, from the start, as elements of the kind the buffer keeps.
///
/// Asked on every access, so the vector's length is read directly, an array's own bytes are always
/// one, and divided by a shift, every element width being a power of two.
#[inline(always)]
pub(crate) fn own_view(index: u32, buffer: &Buffer) -> View {
    let bytes = match &buffer.bytes {
        Bytes::Own(bytes) => bytes.len(),
        other => other.len(),
    };
    View {
        buffer: index,
        offset: 0,
        length: Some(bytes >> buffer.kind.width().trailing_zeros()),
        kind: buffer.kind,
    }
}

/// Turns round whole elements of `width` bytes in place, each one's bytes kept in their order.
///
/// Moved as blocks of their width, a byte reversal followed by one of every element was a loop the
/// compiler could not widen.
pub(crate) fn reverse_by_width(bytes: &mut [u8], width: usize) {
    match width {
        1 => bytes.reverse(),
        2 => bytes.as_chunks_mut::<2>().0.reverse(),
        4 => bytes.as_chunks_mut::<4>().0.reverse(),
        8 => bytes.as_chunks_mut::<8>().0.reverse(),
        _ => {
            bytes.reverse();
            bytes.chunks_exact_mut(width).for_each(<[u8]>::reverse);
        }
    }
}

impl Engine {
    /// The view an object is, if it is one.
    #[inline]
    pub(crate) fn view_of(&self, object: ObjectId) -> Option<View> {
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        self.view_slot(index)
    }

    /// Whether `TypedArraySpeciesCreate` on `object` would make a fresh array of `kind`.
    ///
    /// Decided from the layouts alone, the prototype, `constructor` and `Symbol.species` getter all
    /// the realm's, so a `slice`, `subarray`, `map` or `filter` is unobservable.
    pub(crate) fn plain_typed_species(&self, object: ObjectId, kind: ElementKind) -> bool {
        let realm = &self.realm;
        let (prototype, constructor) = (
            realm.typed_array_prototypes[kind as usize],
            realm.typed_array_constructors[kind as usize],
        );
        if prototype.is_none() || constructor.is_none() {
            return false;
        }
        let shape = self.objects.get(object).shape;
        // As last found, while the four layouts and every watched slot stand, with no lookup.
        let at = realm.typed_species_at[kind as usize].get();
        let settled = self.watches.with(|watches| watches.settled());
        if shape.is_some()
            && at.object == shape
            && at.settled == settled
            && self.objects.get(prototype).shape == at.prototype
            && self.objects.get(constructor).shape == at.constructor
            && self.objects.get(realm.typed_array_constructor).shape == at.base
        {
            return true;
        }
        self.typed_species_found(shape, kind, settled)
    }

    /// [`Engine::plain_typed_species`] looked up afresh, and remembered where it holds.
    #[inline(never)]
    fn typed_species_found(
        &self,
        shape: crate::heap::shape::ShapeId,
        kind: ElementKind,
        settled: u32,
    ) -> bool {
        let realm = &self.realm;
        let (prototype, constructor) = (
            realm.typed_array_prototypes[kind as usize],
            realm.typed_array_constructors[kind as usize],
        );
        if self.shapes.get(shape).proto != prototype
            || self.shapes.lookup(shape, realm.keys.constructor).is_some()
        {
            return false;
        }
        let holder = self.objects.get(prototype);
        let Some(at) = self.shapes.lookup(holder.shape, realm.keys.constructor) else {
            return false;
        };
        if !at.attributes.is_direct_data()
            || holder.slot(at.slot) != Value::object(constructor.raw())
        {
            return false;
        }
        let species = PropertyKey::Symbol(realm.symbol(WellKnown::Species));
        let own = self.objects.get(constructor);
        if self.shapes.get(own.shape).proto != realm.typed_array_constructor
            || self.shapes.lookup(own.shape, species).is_some()
        {
            return false;
        }
        let base = self.objects.get(realm.typed_array_constructor);
        let Some(getter) = self.shapes.lookup(base.shape, species) else {
            return false;
        };
        if !getter.attributes.is_accessor()
            || base.slot(getter.slot) != Value::object(realm.typed_array_species.raw())
        {
            return false;
        }
        // Remembered only while both values sit in watched slots, so a write to either is heard.
        let watched = self.watches.with(|watches| {
            watches.constant(prototype.raw(), at.slot)
                && watches.constant(realm.typed_array_constructor.raw(), getter.slot)
        });
        if watched && shape.is_some() {
            realm.typed_species_at[kind as usize].set(crate::realm::TypedSpeciesAt {
                object: shape,
                prototype: holder.shape,
                constructor: own.shape,
                base: base.shape,
                settled,
            });
        }
        true
    }

    /// The view a side-table slot holds, its own bytes beside it or not.
    #[inline]
    pub(crate) fn view_slot(&self, index: u32) -> Option<View> {
        match self.internals.get(index as usize) {
            Some(Internal::View(view)) => Some(*view),
            Some(Internal::OwnView(buffer)) => Some(own_view(index, buffer)),
            _ => None,
        }
    }

    /// The same, but only for a typed array, not a `DataView`.
    #[inline]
    pub(crate) fn typed_array_of(&self, object: ObjectId) -> Option<View> {
        self.view_of(object)
            .filter(|view| view.kind != ElementKind::Raw)
    }

    /// Borrows a buffer.
    pub(crate) fn buffer(&self, index: u32) -> Option<&Buffer> {
        match self.internals.get(index as usize) {
            Some(Internal::Buffer(buffer) | Internal::OwnView(buffer)) => Some(buffer),
            _ => None,
        }
    }

    /// Borrows one mutably.
    pub(crate) fn buffer_mut(&mut self, index: u32) -> Option<&mut Buffer> {
        match self.internal_mut(index) {
            Some(Internal::Buffer(buffer) | Internal::OwnView(buffer)) => Some(buffer),
            _ => None,
        }
    }

    /// How many elements a view currently holds.
    ///
    /// Zero for a detached buffer, and recomputed every time for a view that tracks its buffer's
    /// length, a resizable buffer may have changed size since the view was made.
    pub(crate) fn view_length(&self, view: View) -> usize {
        let Some(buffer) = self.buffer(view.buffer) else {
            return 0;
        };
        Self::length_over(view, buffer)
    }

    /// The same, for a caller that already has the buffer in its hand.
    ///
    /// So an element access answers length, writability and location in one side table walk.
    fn length_over(view: View, buffer: &Buffer) -> usize {
        if buffer.detached {
            return 0;
        }
        let width = view.kind.width();
        if let Some(length) = view.length {
            // Still in range? A resizable buffer that shrank leaves a fixed-length view out of
            // bounds, and an out-of-bounds view behaves exactly like a detached one.
            if view.offset + length * width <= buffer.bytes.len() {
                length
            } else {
                0
            }
        } else {
            if view.offset > buffer.bytes.len() {
                return 0;
            }
            (buffer.bytes.len() - view.offset) / width
        }
    }

    /// How many bytes it spans.
    pub(crate) fn view_byte_length(&self, view: View) -> usize {
        self.view_length(view) * view.kind.width()
    }

    /// Whether a view no longer fits in its buffer, a detached one counting too.
    ///
    /// The specification treats a fixed-length view over a shrunk buffer like a detached one. That
    /// differs from being empty.
    pub(crate) fn view_out_of_bounds(&self, view: View) -> bool {
        let Some(buffer) = self.buffer(view.buffer) else {
            return true;
        };
        if buffer.detached {
            return true;
        }
        match view.length {
            Some(length) => view.offset + length * view.kind.width() > buffer.bytes.len(),
            None => view.offset > buffer.bytes.len(),
        }
    }

    /// Reads one element of a typed array, or `None` out of range.
    pub(crate) fn read_element(&mut self, view: View, index: usize) -> Option<Value> {
        let at = view.offset + index * view.kind.width();
        if !view.kind.is_big() {
            // The ordinary case, in one look, how long the view is and what is in it.
            let buffer = self.buffer(view.buffer)?;
            if index >= Self::length_over(view, buffer) {
                return None;
            }
            let end = at + view.kind.width();
            return buffer
                .bytes
                .read_range(at, end, |bytes| read_at(bytes, 0, view.kind, true));
        }
        // A `BigInt64Array` makes an object of what it read, which needs the engine again.
        let raw = {
            let buffer = self.buffer(view.buffer)?;
            if index >= Self::length_over(view, buffer) {
                return None;
            }
            buffer.bytes.word(at, 8)
        };
        let number = if view.kind == ElementKind::BigInt64 {
            crate::heap::bigint::BigInt::from_i64(i64::from_le_bytes(raw))
        } else {
            crate::heap::bigint::BigInt::from_u64(u64::from_le_bytes(raw))
        };
        Some(self.new_bigint(&number))
    }

    /// The first `count` elements of a numeric typed array in one go.
    ///
    /// `undefined` past its length. `false`, writing nothing, for a `BigInt64Array` or a gone
    /// buffer, which [`Engine::read_element`] answers one at a time.
    pub(crate) fn read_elements(&self, view: View, count: usize, into: &mut Vec<Value>) -> bool {
        if view.kind.is_big() {
            return false;
        }
        let Some(buffer) = self.buffer(view.buffer) else {
            return false;
        };
        let (width, there) = (
            view.kind.width(),
            Self::length_over(view, buffer).min(count),
        );
        let read = buffer
            .bytes
            .read_range(view.offset, view.offset + there * width, |bytes| {
                into.extend(
                    bytes
                        .chunks_exact(width)
                        .map(|element| read_at(element, 0, view.kind, true)),
                );
            });
        if read.is_some() {
            into.resize(into.len() + (count - there), Value::UNDEFINED);
        }
        read.is_some()
    }

    /// Where `wanted` first is among elements `from..to` of a numeric typed array.
    ///
    /// `Some(None)` where absent. Elements compare as numbers, and `nan` says whether a `NaN`
    /// matches. `None` for a `BigInt64Array` or a run no longer all there.
    pub(crate) fn find_number(
        &self,
        view: View,
        from: usize,
        to: usize,
        wanted: f64,
        nan: bool,
    ) -> Option<Option<usize>> {
        if view.kind.is_big() {
            return None;
        }
        let buffer = self.buffer(view.buffer)?;
        if to > Self::length_over(view, buffer) {
            return None;
        }
        let width = view.kind.width();
        buffer.bytes.read_range(
            view.offset + from * width,
            view.offset + to * width,
            |bytes| {
                let found = match find_raw(bytes, view.kind, wanted, nan) {
                    Some(found) => found,
                    None => bytes.chunks_exact(width).position(|element| {
                        let held = read_at(element, 0, view.kind, true).as_number();
                        held == wanted || nan && held.is_nan()
                    }),
                };
                found.map(|at| from + at)
            },
        )
    }

    /// Whether the view's length follows its buffer's rather than being fixed.
    ///
    /// Only a view with no length of its own *over a resizable buffer* tracks, over an ordinary one
    /// there is nothing to follow, and the length was settled when the view was made.
    pub(crate) fn view_tracks(&self, view: View) -> bool {
        view.length.is_none()
            && self
                .buffer(view.buffer)
                .is_some_and(|b| b.max_length.is_some())
    }

    /// Whether a view's bytes can be written at all.
    ///
    /// An immutable buffer refuses writes silently, as a write past a typed array's end does.
    pub(crate) fn view_immutable(&self, view: View) -> bool {
        self.buffer(view.buffer)
            .is_some_and(|buffer| buffer.immutable)
    }

    /// Writes one element, silently doing nothing out of range, even in strict mode.
    ///
    /// # Errors
    /// Whatever converting the value throws.
    pub(crate) fn write_element(&mut self, view: View, index: usize, value: Value) -> JsResult<()> {
        // The conversion always happens first, even out of range, as it can throw or have side
        // effects. A `BigInt64Array` takes only `BigInt`s and an ordinary typed array refuses them.
        if view.kind.is_big() {
            let number = self.to_bigint(value)?;
            if index >= self.view_length(view) || self.view_immutable(view) {
                return Ok(());
            }
            let at = view.offset + index * view.kind.width();
            // The low sixty-four bits, whatever the number's size or sign, a typed array is a fixed
            // width, and `ToBigInt64` is defined as wrapping rather than as failing.
            let bits = number.low_u64();
            if let Some(buffer) = self.buffer_mut(view.buffer) {
                buffer.bytes.put(at, &bits.to_le_bytes());
            }
            return Ok(());
        }
        let number = self.to_number(value)?;
        // One look at the buffer, for the length, the writability and the bytes together.
        let kind = view.kind;
        let at = view.offset + index * kind.width();
        if let Some(buffer) = self.buffer_mut(view.buffer)
            && !buffer.immutable
            && index < Self::length_over(view, buffer)
        {
            buffer.bytes.write_range(at, at + kind.width(), |bytes| {
                write_at(bytes, 0, kind, number, true);
            });
        }
        Ok(())
    }

    /// Writes an array's leading numbers into a view from element `at`, and says how many.
    ///
    /// `set`'s element loop without property reads, as reading a number runs no program. It
    /// stops at a hole, a non-number or the run's end, where the caller takes the long way.
    pub(crate) fn set_leading_numbers(
        &mut self,
        view: View,
        at: usize,
        array: ObjectId,
        count: u64,
    ) -> u64 {
        let kind = view.kind;
        if kind.is_big() || !self.objects.get(array).data().is_array() {
            return 0;
        }
        let total = usize::try_from(count).unwrap_or(usize::MAX);
        // The barrier taken once, so that the bytes can be borrowed beside the elements.
        if self.internal_mut(view.buffer).is_none() {
            return 0;
        }
        let (values, words): (&[Value], &[u64]) = match self.objects.get(array).elements.view() {
            ElementsRef::Dense(values) => (&values[..values.len().min(total)], &[]),
            ElementsRef::Doubles(words) => (&[], &words[..words.len().min(total)]),
            ElementsRef::None | ElementsRef::Sparse(_) => return 0,
        };
        let Some(Internal::Buffer(buffer) | Internal::OwnView(buffer)) =
            self.internals.get_mut(view.buffer as usize)
        else {
            return 0;
        };
        write_leading(buffer, view, at, values, words) as u64
    }

    /// The leading numbers of `values` written into `view` from its start, answering how many.
    ///
    /// A number needs no coercion, so nothing runs between the writes. What follows the first other
    /// value, or what does not fit, is the general loop's.
    pub(crate) fn write_leading_values(&mut self, view: View, values: &[Value]) -> usize {
        if view.kind.is_big() {
            return 0;
        }
        let Some(buffer) = self.buffer_mut(view.buffer) else {
            return 0;
        };
        write_leading(buffer, view, 0, values, &[])
    }

    /// `SetTypedArrayFromTypedArray`, a run of elements from one typed array into another.
    ///
    /// Kinds of equal bits copy by one `memmove`, the rest convert through `f64`, the source always
    /// read before the destination is written.
    pub(crate) fn copy_between(&mut self, dst: View, at: usize, src: View, count: usize) {
        if count == 0 {
            return;
        }
        let width = dst.kind.width();
        let to = dst.offset + at * width;
        if dst.kind.same_bits_as(src.kind) {
            self.move_bytes(dst.buffer, to, src.buffer, src.offset, count * width);
            return;
        }
        // The kinds differ, so every element is converted.
        let (into, from) = (dst.kind, src.kind);
        let (start, span) = (src.offset, count * from.width());
        if dst.buffer != src.buffer {
            let Some((source, target)) = self.two_buffers(dst.buffer, src.buffer) else {
                return;
            };
            source.read_range(start, start + span, |taken| {
                target.write_range(to, to + count * into.width(), |bytes| {
                    convert(taken, bytes, 0, count, from, into);
                });
            });
            return;
        }
        // With one buffer under both views the source is taken first, since a conversion reading
        // what the loop wrote would differ from the specified copy.
        let Some(buffer) = self.buffer(src.buffer) else {
            return;
        };
        let taken = buffer.bytes.slice(start, start + span);
        let Some(buffer) = self.buffer_mut(dst.buffer) else {
            return;
        };
        if buffer.immutable {
            return;
        }
        buffer
            .bytes
            .write_range(to, to + count * into.width(), |bytes| {
                convert(&taken, bytes, 0, count, from, into);
            });
    }

    /// Writes one element's bytes over a run of a typed array.
    ///
    /// `fill` converts its argument once and stores the same bytes at every index.
    pub(crate) fn fill_elements(&mut self, view: View, from: usize, to: usize, one: [u8; 8]) {
        let (width, offset) = (view.kind.width(), view.offset);
        let Some(buffer) = self.buffer_mut(view.buffer) else {
            return;
        };
        if buffer.immutable {
            return;
        }
        let end = to.min(Self::length_over(view, buffer));
        if from >= end {
            return;
        }
        let (start, stop) = (offset + from * width, offset + end * width);
        buffer.bytes.fill(start, stop - start, &one[..width]);
    }

    /// A view's first `length` elements end for end, as bytes.
    ///
    /// Each element's own bytes keep their order.
    pub(crate) fn reverse_elements(&mut self, view: View, length: usize) {
        let (width, offset) = (view.kind.width(), view.offset);
        let Some(buffer) = self.buffer_mut(view.buffer) else {
            return;
        };
        if buffer.immutable {
            return;
        }
        let end = length.min(Self::length_over(view, buffer));
        buffer
            .bytes
            .write_range(offset, offset + end * width, |bytes| {
                reverse_by_width(bytes, width);
            });
    }

    /// Moves a run of bytes from one buffer into another, or within one.
    ///
    /// Silent about a range that is not there, every caller has already checked, and a typed array
    /// whose buffer went away is empty rather than an error.
    fn move_bytes(&mut self, into: u32, to: usize, out_of: u32, from: usize, span: usize) {
        if into == out_of {
            let Some(buffer) = self.buffer_mut(into) else {
                return;
            };
            if buffer.immutable {
                return;
            }
            // A `memmove`, which is what two views of one buffer need.
            buffer.bytes.copy_within(from, to, span);
            return;
        }
        let Some((source, target)) = self.two_buffers(into, out_of) else {
            return;
        };
        target.copy_from(to, source, from, span);
    }

    /// Borrows one buffer's bytes for reading and another's for writing, at once.
    ///
    /// The side table is split at the higher index so each half holds one. `None` when either index
    /// is no buffer, they are the same, or the destination cannot be written.
    fn two_buffers(&mut self, into: u32, out_of: u32) -> Option<(&Bytes, &mut Bytes)> {
        // The barrier, before the borrow is split, the destination's entry is about to change.
        self.internal_mut(into);
        let (low, high) = (into.min(out_of) as usize, into.max(out_of) as usize);
        if low == high || high >= self.internals.len() {
            return None;
        }
        let (first, second) = self.internals.split_at_mut(high);
        let (
            Internal::Buffer(one) | Internal::OwnView(one),
            Internal::Buffer(two) | Internal::OwnView(two),
        ) = (first.get_mut(low)?, second.first_mut()?)
        else {
            return None;
        };
        let (source, target) = if into as usize == high {
            (&*one, two)
        } else {
            (&*two, one)
        };
        if target.immutable {
            return None;
        }
        Some((&source.bytes, &mut target.bytes))
    }

    /// The `ArrayBuffer` object that owns a set of bytes, made now for a typed array's own.
    ///
    /// A typed array made with bytes of its own has none until something asks, `ta.buffer`, a
    /// `subarray`, a clone, as most never are.
    pub(crate) fn buffer_object(&mut self, index: u32) -> Value {
        match self.buffer(index) {
            Some(buffer) if buffer.owner.is_some() => Value::object(buffer.owner.raw()),
            Some(buffer) => {
                let realm = buffer.realm;
                Value::object(self.make_buffer_object(index, realm).raw())
            }
            None => Value::UNDEFINED,
        }
    }

    /// The `ArrayBuffer` object for bytes a typed array owned until now.
    #[cold]
    #[inline(never)]
    fn make_buffer_object(&mut self, index: u32, realm: u32) -> ObjectId {
        let prototype = self
            .realm_at(realm)
            .map_or(self.realm.array_buffer_prototype, |held| {
                held.array_buffer_prototype
            });
        let object = self.new_object(prototype);
        if matches!(
            self.internals.get(index as usize),
            Some(Internal::OwnView(_))
        ) {
            self.split_own_view(index);
        }
        // Through the barrier, which remembers the array that owned the record and now holds the
        // new object.
        if let Some(Internal::Buffer(buffer)) = self.internal_mut(index) {
            buffer.owner = object;
        }
        self.attach_internal(object, index);
        object
    }

    /// Leaves a typed array's own bytes in their slot as a buffer's and moves its view to another.
    ///
    /// The bytes stay where they are, so a view copied before still names its buffer and compiled
    /// code's window still points at them. The old slot's window goes as a dead view's does.
    #[cold]
    #[inline(never)]
    fn split_own_view(&mut self, index: u32) {
        let array = self.internal_owners[index as usize];
        let free = Internal::Free(u32::MAX);
        let Some(Internal::OwnView(mut buffer)) = self
            .internals
            .get_mut(index as usize)
            .map(|slot| std::mem::replace(slot, free))
        else {
            return;
        };
        let view = own_view(index, &buffer);
        buffer.kind = ElementKind::Raw;
        self.internals[index as usize] = Internal::Buffer(buffer);
        self.note_view_gone(index);
        let moved = self.alloc_internal(Internal::View(view));
        self.internal_owners[moved as usize] = array;
        if array.is_some() {
            self.objects
                .get_mut(array)
                .set_data(ObjectData::Internal(moved));
            // The array, perhaps old, now reaches the buffer's object made for it, perhaps young.
            self.objects.remember(array);
        }
    }

    /// The unchecked half of [`Api::detach_array_buffer`](crate::Api::detach_array_buffer).
    ///
    /// For the engine's own callers, `DetachArrayBuffer(buffer, key)`.
    pub(crate) fn detach_array_buffer(&mut self, value: Value, key: Value) -> JsResult<()> {
        let Some(index) = crate::builtins::typed::buffer_index(self, value) else {
            return Ok(());
        };
        let Some(buffer) = self.buffer(index) else {
            return Ok(());
        };
        let (held, immutable) = (buffer.detach_key, buffer.immutable);
        // The key is checked first, even on a detached buffer, compared strictly, and a wrong key
        // is refused as an immutable buffer is.
        if !self.strict_equals(held, key) {
            return self.throw_type_error(Message::ArrayBufferDetachKeyDoesntMatch, &[]);
        }
        if immutable {
            return self.throw_type_error(
                Message::TypedArrayImmutableBufferErrorOperation,
                &["DetachArrayBuffer"],
            );
        }
        self.detach_buffer(index);
        Ok(())
    }

    /// Detaches a buffer, which every view over it sees at once.
    pub(crate) fn detach_buffer(&mut self, index: u32) {
        if let Some(buffer) = self.buffer_mut(index) {
            buffer.bytes = Bytes::None;
            buffer.detached = true;
            self.buffer_changed(index);
        }
    }
}

/// The element kinds by a window's number, a `static` so a kind is one load.
static KINDS: [ElementKind; 12] = ElementKind::all();

impl Engine {
    /// A typed array's window (`Engine::window_of`), its first element, length, kind and fixity.
    ///
    /// Only for a numeric in-bounds view over bytes this engine owns. A `DataView`, `BigInt` or
    /// `Float16` kind, a detached or out-of-bounds view, or shared or foreign bytes has none.
    #[inline(always)]
    fn typed_window(&self, object: ObjectId) -> Option<(*mut u8, u32, ElementKind, bool)> {
        let ObjectData::Internal(slot) = *self.objects.get(object).data() else {
            return None;
        };
        let [base, word] = self.jit.window(slot)?;
        let kind = (word >> 32) as u8;
        if kind > ElementKind::Float64 as u8 {
            return None;
        }
        let fixed = (word >> 40) & 1 != 0;
        Some((base as *mut u8, word as u32, KINDS[kind as usize], fixed))
    }

    /// An element of a typed array, read through its window as compiled code reads it.
    ///
    /// `None` past its end and without a window, which the general path answers.
    #[inline]
    pub(crate) fn typed_element(&self, object: ObjectId, index: u32) -> Option<Value> {
        let (base, length, kind, _) = self.typed_window(object)?;
        if index >= length {
            return None;
        }
        let width = kind.width();
        // SAFETY: a window is the view's bytes exactly, `Engine::note_window` writes it where a
        // slot is filled or emptied and `Engine::buffer_changed` wherever the bytes move, grow,
        // shrink or go, and the engine is borrowed, so they do not change while they are read.
        let bytes = unsafe { std::slice::from_raw_parts(base, length as usize * width) };
        Some(read_at(bytes, index as usize * width, kind, true))
    }

    /// A number written into a typed array through its window, converted as the kind wants.
    ///
    /// Already a number, since `ToNumber` may detach the buffer. `false` past its end, for fixed
    /// bytes and without a window. No write barrier, since a buffer's bytes hold no handles.
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the write goes through the window's address, and the exclusive borrow is what says nothing reads the bytes meanwhile"
    )]
    pub(crate) fn set_typed_element(&mut self, object: ObjectId, index: u32, value: f64) -> bool {
        let Some((base, length, kind, fixed)) = self.typed_window(object) else {
            return false;
        };
        if fixed || index >= length {
            return false;
        }
        let width = kind.width();
        // SAFETY: as in `typed_element`. The engine is borrowed mutably, so nothing else reads or
        // writes the bytes meanwhile, and the window's address is the buffer's own allocation.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, length as usize * width) };
        write_at(bytes, index as usize * width, kind, value, true);
        true
    }
}

/// Where a number first is among a run of elements, compared as the elements are stored, `None`
/// where the kind has no such comparison and `Some(None)` where it is not there.
///
/// A number a kind cannot hold exactly is in no run of it. A float run compares by value, so both
/// zeros are a zero and a NaN is found only where `nan` asks for any.
fn find_raw(bytes: &[u8], kind: ElementKind, wanted: f64, nan: bool) -> Option<Option<usize>> {
    macro_rules! whole {
        ($t:ty, $n:expr) => {{
            let Some(target) = (wanted.fract() == 0.0
                && wanted >= f64::from(<$t>::MIN)
                && wanted <= f64::from(<$t>::MAX))
            .then(|| wanted as $t) else {
                return Some(None);
            };
            Some(
                bytes
                    .as_chunks::<$n>()
                    .0
                    .iter()
                    .position(|&element| <$t>::from_le_bytes(element) == target),
            )
        }};
    }
    // Both zeros are a zero, and a NaN is found only where any is asked for.
    let equal = |held: f64| held == wanted || nan && held.is_nan();
    if wanted.is_nan() && !nan && matches!(kind, ElementKind::Float32 | ElementKind::Float64) {
        return Some(None);
    }
    match kind {
        ElementKind::Int8 => whole!(i8, 1),
        ElementKind::Uint8 | ElementKind::Uint8Clamped | ElementKind::Raw => whole!(u8, 1),
        ElementKind::Int16 => whole!(i16, 2),
        ElementKind::Uint16 => whole!(u16, 2),
        ElementKind::Int32 => whole!(i32, 4),
        ElementKind::Uint32 => whole!(u32, 4),
        ElementKind::Float32 => {
            // A number of more precision than the kind keeps is no element of it.
            if !wanted.is_nan() && f64::from(wanted as f32) != wanted {
                return Some(None);
            }
            Some(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .position(|&element| equal(f64::from(f32::from_le_bytes(element)))),
            )
        }
        ElementKind::Float64 => Some(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .position(|&element| equal(f64::from_le_bytes(element))),
        ),
        ElementKind::Float16 | ElementKind::BigInt64 | ElementKind::BigUint64 => None,
    }
}

/// Reads one element from a byte slice.
///
/// `little` is the byte order, a `DataView`'s choice and the platform's for a typed array.
pub(crate) fn read_at(bytes: &[u8], at: usize, kind: ElementKind, little: bool) -> Value {
    /// The bytes of one element, as an array of the width the kind wants.
    ///
    /// The width is a constant in each arm, so the copy is no call to `memcpy`.
    macro_rules! raw {
        ($n:expr) => {{
            let Some(end) = at.checked_add($n) else {
                return Value::UNDEFINED;
            };
            if end > bytes.len() {
                return Value::UNDEFINED;
            }
            let mut held = [0u8; $n];
            held.copy_from_slice(&bytes[at..end]);
            if !little {
                held.reverse();
            }
            held
        }};
    }
    match kind {
        ElementKind::Int8 => Value::int(i32::from(raw!(1)[0] as i8)),
        ElementKind::Uint8 | ElementKind::Uint8Clamped | ElementKind::Raw => {
            Value::int(i32::from(raw!(1)[0]))
        }
        ElementKind::Int16 => Value::int(i32::from(i16::from_le_bytes(raw!(2)))),
        ElementKind::Uint16 => Value::int(i32::from(u16::from_le_bytes(raw!(2)))),
        ElementKind::Int32 => Value::int(i32::from_le_bytes(raw!(4))),
        ElementKind::Uint32 => Value::number(f64::from(u32::from_le_bytes(raw!(4)))),
        ElementKind::Float16 => Value::number(from_half(u16::from_le_bytes(raw!(2)))),
        ElementKind::Float32 => Value::number(f64::from(f32::from_le_bytes(raw!(4)))),
        ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => {
            Value::number(f64::from_le_bytes(raw!(8)))
        }
    }
}

/// Copies a run of elements between two typed arrays of different kinds, converting each.
///
/// In blocks of sixty-four, each read and written with a constant width, not by kind per element.
fn convert(
    taken: &[u8],
    bytes: &mut [u8],
    to: usize,
    count: usize,
    from: ElementKind,
    into: ElementKind,
) {
    const BLOCK: usize = 64;
    let (stride, width) = (from.width(), into.width());
    let mut scratch = [0f64; BLOCK];
    let mut done = 0;
    while done < count {
        let run = (count - done).min(BLOCK);
        let Some(source) = taken.get(done * stride..) else {
            return;
        };
        let Some(target) = bytes.get_mut(to + done * width..) else {
            return;
        };
        if !read_run(source, &mut scratch[..run], from) || !write_run(target, &scratch[..run], into)
        {
            return;
        }
        done += run;
    }
}

/// Reads a run of elements of one kind as numbers. False when the bytes run out.
fn read_run(bytes: &[u8], out: &mut [f64], kind: ElementKind) -> bool {
    /// One arm, the element width a constant, and the conversion from its bytes.
    macro_rules! run {
        ($width:expr, $of:expr) => {{
            if bytes.len() < out.len() * $width {
                return false;
            }
            for (index, slot) in out.iter_mut().enumerate() {
                let mut held = [0u8; $width];
                held.copy_from_slice(&bytes[index * $width..index * $width + $width]);
                *slot = $of(held);
            }
        }};
    }
    match kind {
        ElementKind::Int8 => run!(1, |h: [u8; 1]| f64::from(h[0] as i8)),
        ElementKind::Uint8 | ElementKind::Uint8Clamped | ElementKind::Raw => {
            run!(1, |h: [u8; 1]| f64::from(h[0]));
        }
        ElementKind::Int16 => run!(2, |h| f64::from(i16::from_le_bytes(h))),
        ElementKind::Uint16 => run!(2, |h| f64::from(u16::from_le_bytes(h))),
        ElementKind::Int32 => run!(4, |h| f64::from(i32::from_le_bytes(h))),
        ElementKind::Uint32 => run!(4, |h| f64::from(u32::from_le_bytes(h))),
        ElementKind::Float16 => run!(2, |h| from_half(u16::from_le_bytes(h))),
        ElementKind::Float32 => run!(4, |h| f64::from(f32::from_le_bytes(h))),
        ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => {
            run!(8, f64::from_le_bytes);
        }
    }
    true
}

/// Writes a run of numbers as elements of one kind. False when the room runs out.
fn write_run(bytes: &mut [u8], numbers: &[f64], kind: ElementKind) -> bool {
    /// One arm, the element width a constant, and the conversion into its bytes.
    macro_rules! run {
        ($width:expr, $of:expr) => {{
            if bytes.len() < numbers.len() * $width {
                return false;
            }
            for (index, &number) in numbers.iter().enumerate() {
                let held: [u8; $width] = $of(number);
                bytes[index * $width..index * $width + $width].copy_from_slice(&held);
            }
        }};
    }
    match kind {
        ElementKind::Int8 | ElementKind::Uint8 | ElementKind::Raw => {
            run!(1, |n| [wrap(n) as u8]);
        }
        ElementKind::Uint8Clamped => run!(1, |n| [clamp_byte(n)]),
        ElementKind::Int16 | ElementKind::Uint16 => run!(2, |n| (wrap(n) as u16).to_le_bytes()),
        ElementKind::Int32 | ElementKind::Uint32 => run!(4, |n| wrap(n).to_le_bytes()),
        ElementKind::Float16 => run!(2, |n| to_half(n).to_le_bytes()),
        ElementKind::Float32 => run!(4, |n: f64| (n as f32).to_le_bytes()),
        ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => {
            run!(8, f64::to_le_bytes);
        }
    }
    true
}

/// Writes one, converting the number the way the element kind demands.
pub(crate) fn write_at(bytes: &mut [u8], at: usize, kind: ElementKind, value: f64, little: bool) {
    /// Stores the bytes of one element, the width a constant in each arm. See [`read_at`].
    macro_rules! put {
        ($bytes:expr) => {{
            let mut held = $bytes;
            let Some(end) = at.checked_add(held.len()) else {
                return;
            };
            if end > bytes.len() {
                return;
            }
            if !little {
                held.reverse();
            }
            bytes[at..end].copy_from_slice(&held);
            return;
        }};
    }
    match kind {
        // `ToInt8` and friends, wrap, which is what `ToIntegerOrInfinity` modulo two to the width
        // comes to, and is why `new Int8Array(1)[0] = 300` is `44`.
        ElementKind::Int8 | ElementKind::Uint8 | ElementKind::Raw => put!([wrap(value) as u8]),
        // Clamped is the exception, it saturates and rounds half to even, for image data.
        ElementKind::Uint8Clamped => put!([clamp_byte(value)]),
        ElementKind::Int16 | ElementKind::Uint16 => put!((wrap(value) as u16).to_le_bytes()),
        ElementKind::Int32 | ElementKind::Uint32 => put!(wrap(value).to_le_bytes()),
        ElementKind::Float16 => put!(to_half(value).to_le_bytes()),
        ElementKind::Float32 => put!((value as f32).to_le_bytes()),
        ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => {
            put!(value.to_le_bytes())
        }
    }
}

/// The leading numbers of a run written into a buffer's view from element `at`, as many as fit,
/// answering how many.
fn write_leading(
    buffer: &mut Buffer,
    view: View,
    at: usize,
    values: &[Value],
    words: &[u64],
) -> usize {
    if buffer.immutable {
        return 0;
    }
    let room = Engine::length_over(view, buffer).saturating_sub(at);
    let values = &values[..values.len().min(room)];
    let words = &words[..words.len().min(room - values.len())];
    let width = view.kind.width();
    let from = view.offset + at * width;
    let to = from + (values.len() + words.len()) * width;
    buffer
        .bytes
        .write_range(from, to, |bytes| {
            write_numbers(bytes, view.kind, values, words)
        })
        .unwrap_or(0)
}

/// Writes a run of numbers as `kind`'s elements from the start of `bytes`, little endian, the kind
/// matched once for the run rather than once an element. Answers how many it wrote, stopping where
/// an element is no number, a hole included, for the caller to write the rest the general way.
pub(crate) fn write_numbers(
    bytes: &mut [u8],
    kind: ElementKind,
    values: &[Value],
    words: &[u64],
) -> usize {
    fn each<const W: usize>(
        bytes: &mut [u8],
        values: &[Value],
        words: &[u64],
        int: impl Fn(i32) -> [u8; W],
        double: impl Fn(f64) -> [u8; W],
    ) -> usize {
        // Split before either is walked, as a zip that runs out of values would take one slot
        // more from a shared iterator.
        let (head, tail) = bytes.split_at_mut(values.len().min(bytes.len() / W) * W);
        let values = &values[..head.len() / W];
        // Eight at a time while all eight are ints or all are doubles, a loop without a branch an
        // element, which the compiler can widen.
        let mut done = 0;
        while let Some(block) = values.get(done..done + 8) {
            let slots = head[done * W..(done + 8) * W].as_chunks_mut::<W>().0;
            if block.iter().all(|value| value.is_int()) {
                for (slot, value) in slots.iter_mut().zip(block) {
                    *slot = int(value.as_int_unchecked());
                }
            } else if block.iter().all(|value| value.is_double()) {
                for (slot, value) in slots.iter_mut().zip(block) {
                    *slot = double(value.as_number());
                }
            } else {
                break;
            }
            done += 8;
        }
        for (slot, &value) in head[done * W..]
            .as_chunks_mut::<W>()
            .0
            .iter_mut()
            .zip(&values[done..])
        {
            *slot = if value.is_int() {
                int(value.as_int_unchecked())
            } else if value.is_double() {
                double(value.as_number())
            } else {
                return done;
            };
            done += 1;
        }
        if done < values.len() {
            return done;
        }
        let words = &words[..words.len().min(tail.len() / W)];
        let mut taken = 0;
        while let Some(block) = words.get(taken..taken + 8)
            && !block.contains(&HOLE_NAN)
        {
            let slots = tail[taken * W..(taken + 8) * W].as_chunks_mut::<W>().0;
            for (slot, &word) in slots.iter_mut().zip(block) {
                *slot = double(f64::from_bits(word));
            }
            taken += 8;
        }
        for (slot, &word) in tail[taken * W..]
            .as_chunks_mut::<W>()
            .0
            .iter_mut()
            .zip(&words[taken..])
        {
            if word == HOLE_NAN {
                return done + taken;
            }
            *slot = double(f64::from_bits(word));
            taken += 1;
        }
        done + taken
    }
    // An integer narrows to its low bytes as `ToInt8` and friends wrap it.
    match kind {
        ElementKind::Int8 | ElementKind::Uint8 | ElementKind::Raw => each::<1>(
            bytes,
            values,
            words,
            |int| [int as u8],
            |double| [wrap(double) as u8],
        ),
        ElementKind::Uint8Clamped => each::<1>(
            bytes,
            values,
            words,
            |int| [int.clamp(0, 255) as u8],
            |double| [clamp_byte(double)],
        ),
        ElementKind::Int16 | ElementKind::Uint16 => each::<2>(
            bytes,
            values,
            words,
            |int| (int as u16).to_le_bytes(),
            |double| (wrap(double) as u16).to_le_bytes(),
        ),
        ElementKind::Int32 | ElementKind::Uint32 => each::<4>(
            bytes,
            values,
            words,
            |int| (int as u32).to_le_bytes(),
            |double| wrap(double).to_le_bytes(),
        ),
        ElementKind::Float16 => each::<2>(
            bytes,
            values,
            words,
            |int| to_half(f64::from(int)).to_le_bytes(),
            |double| to_half(double).to_le_bytes(),
        ),
        ElementKind::Float32 => each::<4>(
            bytes,
            values,
            words,
            |int| (f64::from(int) as f32).to_le_bytes(),
            |double| (double as f32).to_le_bytes(),
        ),
        ElementKind::Float64 => each::<8>(
            bytes,
            values,
            words,
            |int| f64::from(int).to_le_bytes(),
            f64::to_le_bytes,
        ),
        ElementKind::BigInt64 | ElementKind::BigUint64 => 0,
    }
}

/// `ToInt32`, which every integer element kind is a narrowing of.
fn wrap(value: f64) -> u32 {
    // An integer an `i32` holds, by far the most common, is its own bits. NaN fails the compare.
    let int = value as i32;
    if f64::from(int) == value {
        return int as u32;
    }
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let truncated = value.trunc();
    // An `f64 -> i64 -> u32` cast truncates as this modulo does, in two instructions, and only a
    // magnitude past `2^53` needs the general form.
    if truncated.abs() < 9_007_199_254_740_992.0 {
        return truncated as i64 as u32;
    }
    truncated.rem_euclid(4_294_967_296.0) as u32
}

/// `ToUint8Clamp`, saturating, and rounding a half to the even neighbor.
fn clamp_byte(value: f64) -> u8 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    if value >= 255.0 {
        return 255;
    }
    let floor = value.floor();
    let fraction = value - floor;
    let rounded = if fraction < 0.5 {
        floor
    } else if fraction > 0.5 {
        floor + 1.0
    } else if (floor as u64).is_multiple_of(2) {
        floor
    } else {
        floor + 1.0
    };
    rounded as u8
}

/// The `binary16` nearest to a double, as bits, rounding a tie to the even neighbor.
///
/// Done from the double's own bits rather than by way of an `f32`, because rounding twice is not
/// the same as rounding once and the difference is a value the specification names exactly.
#[must_use]
pub(crate) fn to_half(value: f64) -> u16 {
    if value.is_nan() {
        return 0x7e00;
    }
    let bits = value.to_bits();
    let sign = ((bits >> 48) as u16) & 0x8000;
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let mantissa = bits & 0x000f_ffff_ffff_ffff;
    if exponent == 0x7ff {
        return sign | 0x7c00;
    }
    // A double's own subnormals are far below the smallest half, and so is zero.
    if exponent == 0 {
        return sign;
    }
    let half_exponent = exponent - 1023 + 15;
    if half_exponent >= 0x1f {
        return sign | 0x7c00;
    }
    // The significand with its implicit bit, as a 53-bit integer scaled by 2^52.
    let significand = mantissa | (1u64 << 52);
    // A normal half keeps ten mantissa bits and its own implicit one, so eleven of the fifty-three
    // survive. A subnormal one loses another bit for every step below the smallest exponent.
    let shift = if half_exponent <= 0 {
        43 - half_exponent
    } else {
        42
    };
    if shift > 63 {
        return sign;
    }
    let shift = shift as u32;
    let kept = significand >> shift;
    let dropped = significand & ((1u64 << shift) - 1);
    let halfway = 1u64 << (shift - 1);
    let mut result = kept as u32;
    if dropped > halfway || (dropped == halfway && (result & 1) == 1) {
        result += 1;
    }
    if half_exponent <= 0 {
        // `result` is the mantissa alone, and a carry out of it lands on the smallest normal, which
        // is the right answer and needs no special case.
        return sign | result as u16;
    }
    // `result` holds the implicit bit at position ten, so the exponent field is one less than it
    // looks, a carry into bit eleven then adds one to the exponent by itself.
    sign | (((half_exponent as u32 - 1) << 10) + result) as u16
}

/// The double a `binary16` names exactly.
#[must_use]
pub(crate) fn from_half(bits: u16) -> f64 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = i32::from((bits >> 10) & 0x1f);
    let mantissa = f64::from(bits & 0x03ff);
    if exponent == 0x1f {
        return if mantissa == 0.0 {
            sign * f64::INFINITY
        } else {
            f64::NAN
        };
    }
    if exponent == 0 {
        return sign * mantissa * f64::from_bits(0x3e70_0000_0000_0000); // 2^-24
    }
    sign * (1.0 + mantissa / 1024.0) * crate::numeric::pow2(exponent - 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_of_numbers_writes_what_each_element_write_would() {
        let numbers = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            127.0,
            128.0,
            255.0,
            256.0,
            -129.0,
            65535.0,
            65536.0,
            2.5,
            -0.5,
            254.5,
            255.5,
            1.1,
            2_147_483_648.0,
            -2_147_483_649.0,
            1e21,
            f64::NAN,
            f64::INFINITY,
        ];
        let values: Vec<Value> = numbers
            .iter()
            .map(|&number| Value::number(number))
            .collect();
        let words: Vec<u64> = numbers.iter().map(|number| number.to_bits()).collect();
        for kind in ElementKind::all().into_iter().filter(|kind| !kind.is_big()) {
            let width = kind.width();
            let mut want = vec![0u8; numbers.len() * width];
            for (index, &number) in numbers.iter().enumerate() {
                write_at(&mut want, index * width, kind, number, true);
            }
            // A run held as values, ints among them, and one held as the words of a double run.
            for (values, words) in [(values.as_slice(), &[][..]), (&[][..], words.as_slice())] {
                let mut bytes = vec![0u8; numbers.len() * width];
                assert_eq!(
                    write_numbers(&mut bytes, kind, values, words),
                    numbers.len()
                );
                assert_eq!(bytes, want, "{kind:?} from {} values", values.len());
            }
        }
    }

    #[test]
    fn blocks_of_ints_or_of_doubles_write_what_each_element_write_would() {
        // Nineteen, two blocks of eight and a rest, each block all ints or all doubles.
        let ints: Vec<Value> = (0..19).map(|n| Value::int(n * 97 - 900)).collect();
        let doubles: Vec<Value> = (0..19)
            .map(|n| Value::number(f64::from(n) * 33.7 - 300.25))
            .collect();
        let words: Vec<u64> = doubles
            .iter()
            .map(|value| value.as_number().to_bits())
            .collect();
        for kind in ElementKind::all().into_iter().filter(|kind| !kind.is_big()) {
            let width = kind.width();
            for (values, words) in [
                (ints.as_slice(), &[][..]),
                (doubles.as_slice(), &[][..]),
                (&[][..], words.as_slice()),
            ] {
                let mut want = vec![0u8; 19 * width];
                let numbers = values
                    .iter()
                    .map(|value| value.as_number())
                    .chain(words.iter().map(|&word| f64::from_bits(word)));
                for (index, number) in numbers.enumerate() {
                    write_at(&mut want, index * width, kind, number, true);
                }
                let mut bytes = vec![0u8; 19 * width];
                assert_eq!(write_numbers(&mut bytes, kind, values, words), 19);
                assert_eq!(bytes, want, "{kind:?}");
            }
        }
    }

    #[test]
    fn a_run_stops_at_its_first_element_that_is_no_number() {
        let mut bytes = [0u8; 4];
        let values = [
            Value::int(3),
            Value::number(4.5),
            Value::UNDEFINED,
            Value::int(9),
        ];
        assert_eq!(
            write_numbers(&mut bytes, ElementKind::Uint8, &values, &[]),
            2
        );
        assert_eq!(bytes, [3, 4, 0, 0]);
        let words = [2.0f64.to_bits(), HOLE_NAN, 5.0f64.to_bits()];
        assert_eq!(
            write_numbers(&mut bytes, ElementKind::Uint8, &[], &words),
            1
        );
        assert_eq!(bytes[0], 2);
        // A hole inside what would be a block of eight stops the run there too.
        let mut words: Vec<u64> = (0..10).map(|n| f64::from(n).to_bits()).collect();
        words[5] = HOLE_NAN;
        let mut wide = [0xaau8; 10];
        assert_eq!(write_numbers(&mut wide, ElementKind::Uint8, &[], &words), 5);
        assert_eq!(wide, [0, 1, 2, 3, 4, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa]);
        // As many as the bytes hold, and no more.
        assert_eq!(
            write_numbers(&mut bytes[..2], ElementKind::Uint8, &[], &words[..1]),
            1
        );
        assert_eq!(
            write_numbers(&mut bytes[..1], ElementKind::Uint8, &values, &[]),
            1
        );
    }
}
