// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Wasm structs and arrays in compact cells of the aggregates' cage ([`heap::aggregate`]).
//!
//! A field is its bytes at its place ([`Layout::cell_places`]), a number its raw bits. A reference
//! that can only be an aggregate or null is a four-byte handle sharing its tag
//! ([`rockjumper_jit::layout::TAG_AGGREGATE`]), and any other reference a value's eight bytes.
//!
//! [`heap::aggregate`]: crate::heap::aggregate

use crate::engine::Engine;
use crate::heap::aggregate::{AggregateId, Aggregates};
use crate::value::Value;

use super::runtime::{CellPlace, Layout, Trap};

/// The cells, which are there once a reference to one is.
fn cells(engine: &Engine) -> &Aggregates {
    engine
        .aggregates
        .as_deref()
        .expect("a reference to a compact cell is one the cage made")
}

/// The same to write, the cell remembered by the write barrier where old.
fn cells_mut(engine: &mut Engine) -> &mut Aggregates {
    engine
        .aggregates
        .as_deref_mut()
        .expect("a reference to a compact cell is one the cage made")
}

/// `width` bytes of `bytes` at `at`, little-endian.
fn read(bytes: &[u8], at: usize, width: usize) -> u128 {
    let mut out = [0u8; 16];
    out[..width].copy_from_slice(&bytes[at..at + width]);
    u128::from_le_bytes(out)
}

/// The same, written.
fn write(bytes: &mut [u8], at: usize, width: usize, value: u128) {
    bytes[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
}

/// A reference's value, from its place.
fn read_ref(bytes: &[u8], place: CellPlace, offset: usize) -> Value {
    match place {
        CellPlace::Handle(at) => Value::from_bits(
            rockjumper_jit::layout::TAG_AGGREGATE | read(bytes, at as usize + offset, 4) as u64,
        ),
        CellPlace::Value(at) => Value::from_bits(read(bytes, at as usize + offset, 8) as u64),
        CellPlace::Num(_) => unreachable!("a number's place read as a reference's"),
    }
}

/// The same, written, a handle place keeps an aggregate's handle, zero for null.
fn write_ref(bytes: &mut [u8], place: CellPlace, offset: usize, value: Value) {
    match place {
        CellPlace::Handle(at) => {
            debug_assert!(
                value == Value::NULL || value.as_aggregate().is_some(),
                "validated: an aggregate or null"
            );
            // A handle place holds a real aggregate's handle or null, so a stray value cannot
            // become a forged handle the collector would trace.
            let handle = value.as_aggregate().unwrap_or(Value::NULL.bits() as u32);
            write(bytes, at as usize + offset, 4, u128::from(handle));
        }
        CellPlace::Value(at) => write(bytes, at as usize + offset, 8, u128::from(value.bits())),
        CellPlace::Num(_) => unreachable!("a reference written to a number's place"),
    }
}

/// The cage asked to charge the collection trigger, as for objects ([`Engine::charge_objects`]).
fn charge(engine: &mut Engine) {
    if engine.aggregates.as_deref().is_some_and(Aggregates::owes) {
        engine.charge_objects();
    }
}

/// A struct of `layout` with default fields, numbers zero and references null.
///
/// Eight zero bytes are the number zero, four a handle no cell has.
pub(crate) fn new_struct(engine: &mut Engine, layout: &Layout) -> Value {
    let cells = engine.aggregates_mut();
    let id = cells.make(layout.canonical, layout.cell_bytes as usize);
    let bytes = &mut cells.get_mut(id).bytes;
    for &place in &layout.cell_places {
        if !matches!(place, CellPlace::Num(_)) {
            write_ref(bytes, place, 0, Value::NULL);
        }
    }
    charge(engine);
    Value::aggregate(id.raw())
}

/// An array of `layout` of `length` elements, their defaults, as a struct's are.
pub(crate) fn new_array(engine: &mut Engine, layout: &Layout, length: u32) -> Value {
    let cells = engine.aggregates_mut();
    let id = cells.make_array(layout.canonical, length, layout.cell_bytes as usize);
    if let place @ (CellPlace::Value(_) | CellPlace::Handle(_)) = layout.cell_places[0] {
        let bytes = &mut cells.get_mut(id).bytes;
        let width = layout.cell_bytes as usize;
        for index in 0..length as usize {
            write_ref(bytes, place, index * width, Value::NULL);
        }
    }
    charge(engine);
    Value::aggregate(id.raw())
}

/// Whether one is an array, and its type's canonical number.
pub(crate) fn shape(engine: &Engine, id: AggregateId) -> Option<(bool, u32)> {
    let canonical = cells(engine).get(id).canonical;
    let refs = engine.wasm().gc_cells.get(canonical as usize)?.as_ref()?;
    Some((refs.array, canonical))
}

/// [`gc::field`] of one.
///
/// [`gc::field`]: super::gc::field
pub(crate) fn field(
    engine: &Engine,
    id: AggregateId,
    layout: &Layout,
    index: u32,
    signed: bool,
) -> (bool, u128, Value) {
    let bytes = &cells(engine).get(id).bytes;
    let field = layout.fields[index as usize];
    match layout.cell_places[index as usize] {
        CellPlace::Num(at) => (
            false,
            super::gc::unpack(
                read(bytes, at as usize, super::gc::width(field) as usize),
                field,
                signed,
            ),
            Value::NULL,
        ),
        place => (true, 0, read_ref(bytes, place, 0)),
    }
}

/// [`gc::set_field`] of one.
///
/// [`gc::set_field`]: super::gc::set_field
pub(crate) fn set_field(
    engine: &mut Engine,
    id: AggregateId,
    layout: &Layout,
    index: u32,
    value: u128,
    held: Value,
) {
    let field = layout.fields[index as usize];
    // A number written remembers the cell as a reference does. Quiet writes when compiled
    // code writes numbers itself.
    let bytes = &mut cells_mut(engine).get_mut(id).bytes;
    match layout.cell_places[index as usize] {
        CellPlace::Num(at) => write(bytes, at as usize, super::gc::width(field) as usize, value),
        place => write_ref(bytes, place, 0, held),
    }
}

/// An array's length.
pub(crate) fn length(engine: &Engine, id: AggregateId) -> u32 {
    cells(engine).get(id).length()
}

/// Element `at` of an array of `layout`, with the bounds check.
///
/// # Errors
/// An index past the end.
pub(crate) fn element(
    engine: &Engine,
    id: AggregateId,
    at: u32,
    layout: &Layout,
    signed: bool,
) -> Result<(bool, u128, Value), Trap> {
    let aggregate = cells(engine).get(id);
    if at >= aggregate.length() {
        return Err(Trap::ArrayOutOfBounds);
    }
    let width = layout.cell_bytes as usize;
    Ok(match layout.cell_places[0] {
        CellPlace::Num(base) => {
            let bits = read(&aggregate.bytes, base as usize + at as usize * width, width);
            (
                false,
                super::gc::unpack(bits, layout.fields[0], signed),
                Value::NULL,
            )
        }
        place => (
            true,
            0,
            read_ref(&aggregate.bytes, place, at as usize * width),
        ),
    })
}

/// Writes element `at`.
///
/// # Errors
/// An index past the end.
pub(crate) fn set_element(
    engine: &mut Engine,
    id: AggregateId,
    at: u32,
    layout: &Layout,
    value: u128,
    held: Value,
) -> Result<(), Trap> {
    fill(engine, id, at, 1, layout, value, held)
}

/// `array.fill`.
///
/// # Errors
/// A range past the end.
pub(crate) fn fill(
    engine: &mut Engine,
    id: AggregateId,
    at: u32,
    count: u32,
    layout: &Layout,
    value: u128,
    held: Value,
) -> Result<(), Trap> {
    let end = at.checked_add(count).ok_or(Trap::ArrayOutOfBounds)?;
    if end > length(engine, id) {
        return Err(Trap::ArrayOutOfBounds);
    }
    let width = layout.cell_bytes as usize;
    let place = layout.cell_places[0];
    let bytes = &mut cells_mut(engine).get_mut(id).bytes;
    for index in at as usize..end as usize {
        match place {
            CellPlace::Num(base) => write(bytes, base as usize + index * width, width, value),
            place => write_ref(bytes, place, index * width, held),
        }
    }
    Ok(())
}

/// `array.copy` between two arrays of the cells, possibly one.
///
/// A reference element is four bytes for an aggregate or null and eight otherwise
/// (`super::runtime::names_aggregates`), so a narrow source may copy into a wide destination.
///
/// # Errors
/// A range past either end.
pub(crate) fn copy(
    engine: &mut Engine,
    into: AggregateId,
    to: u32,
    out_of: AggregateId,
    from: u32,
    count: u32,
) -> Result<(), Trap> {
    if to
        .checked_add(count)
        .is_none_or(|end| end > length(engine, into))
    {
        return Err(Trap::ArrayOutOfBounds);
    }
    if from
        .checked_add(count)
        .is_none_or(|end| end > length(engine, out_of))
    {
        return Err(Trap::ArrayOutOfBounds);
    }
    if count == 0 {
        return Ok(());
    }
    let into_canonical = cells(engine).get(into).canonical;
    let out_canonical = cells(engine).get(out_of).canonical;
    let (dst_width, dst_place) = {
        let layout = engine
            .wasm()
            .gc_layouts
            .get(&into_canonical)
            .ok_or(Trap::NullReference)?;
        (layout.cell_bytes as usize, layout.cell_places[0])
    };
    let (src_width, src_place) = {
        let layout = engine
            .wasm()
            .gc_layouts
            .get(&out_canonical)
            .ok_or(Trap::NullReference)?;
        (layout.cell_bytes as usize, layout.cell_places[0])
    };
    if dst_width == src_width {
        // With one representation the bytes move as they are by `memmove`, overlap allowed, each
        // side at its own base.
        let (length, source, target) = (
            count as usize * dst_width,
            src_place.at() as usize + from as usize * dst_width,
            dst_place.at() as usize + to as usize * dst_width,
        );
        if into == out_of {
            cells_mut(engine)
                .get_mut(into)
                .bytes
                .copy_within(source..source + length, target);
        } else {
            let from = cells(engine).get(out_of).bytes[source..source + length].as_ptr();
            let to = &mut cells_mut(engine).get_mut(into).bytes[target..target + length];
            // SAFETY: two live cells, which do not overlap, and both ranges in bounds. The cage
            // keeps every cell's granules mapped, and nothing moves one between the two lines
            // above.
            unsafe { std::ptr::copy_nonoverlapping(from, to.as_mut_ptr(), length) };
        }
        return Ok(());
    }
    // A narrow source into a wide destination copies each element as a reference, forward, since
    // the arrays differ and never overlap.
    for index in 0..count as usize {
        let value = read_ref(
            &cells(engine).get(out_of).bytes,
            src_place,
            (from as usize + index) * src_width,
        );
        write_ref(
            &mut cells_mut(engine).get_mut(into).bytes,
            dst_place,
            (to as usize + index) * dst_width,
            value,
        );
    }
    Ok(())
}

/// Element `at`'s raw bits, whatever the element type, for a builtin that knows it.
///
/// # Errors
/// An index past the end.
pub(crate) fn element_bits(engine: &Engine, id: AggregateId, at: u32) -> Result<u64, Trap> {
    let aggregate = cells(engine).get(id);
    if at >= aggregate.length() {
        return Err(Trap::ArrayOutOfBounds);
    }
    let layout = engine
        .wasm()
        .gc_layouts
        .get(&aggregate.canonical)
        .ok_or(Trap::NullReference)?;
    let (width, base) = (
        layout.cell_bytes as usize,
        layout.cell_places[0].at() as usize,
    );
    Ok(read(&aggregate.bytes, base + at as usize * width, width) as u64)
}

/// The same, written, narrowed to what the element type keeps.
///
/// # Errors
/// An index past the end.
pub(crate) fn set_element_bits(
    engine: &mut Engine,
    id: AggregateId,
    at: u32,
    value: u64,
) -> Result<(), Trap> {
    let canonical = cells(engine).get(id).canonical;
    let layout = engine
        .wasm()
        .gc_layouts
        .get(&canonical)
        .cloned()
        .ok_or(Trap::NullReference)?;
    set_element(
        engine,
        id,
        at,
        &layout,
        u128::from(super::gc::pack(value, layout.fields[0])),
        Value::NULL,
    )
}

/// A data segment's bytes written into an array's elements.
///
/// A numeric element keeps them as the segment does, packed and little-endian.
pub(crate) fn write_data(engine: &mut Engine, id: AggregateId, to: u32, data: &[u8]) {
    let canonical = cells(engine).get(id).canonical;
    let Some(layout) = engine.wasm().gc_layouts.get(&canonical).cloned() else {
        return;
    };
    let (width, base) = (
        layout.cell_bytes as usize,
        layout.cell_places[0].at() as usize,
    );
    cells_mut(engine).get_mut(id).bytes[base + to as usize * width..][..data.len()]
        .copy_from_slice(data);
}

/// References written into an array's elements, one at a time from `to` on.
pub(crate) fn write_refs(engine: &mut Engine, id: AggregateId, to: u32, values: &[Value]) {
    let canonical = cells(engine).get(id).canonical;
    let Some(layout) = engine.wasm().gc_layouts.get(&canonical).cloned() else {
        return;
    };
    let (width, place) = (layout.cell_bytes as usize, layout.cell_places[0]);
    let bytes = &mut cells_mut(engine).get_mut(id).bytes;
    for (index, &value) in values.iter().enumerate() {
        write_ref(bytes, place, (to as usize + index) * width, value);
    }
}
