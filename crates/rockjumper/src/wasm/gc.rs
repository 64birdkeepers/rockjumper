// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Structs, arrays and the casts that ask what a reference is.
//!
//! A value of these types is a JavaScript heap object, so it has the right lifetime and crosses
//! into JavaScript as itself. References and narrow numbers sit in the object's slots and wider
//! numbers in a raw run, a split decided once per type (`super::runtime::Place`).

use std::rc::Rc;

use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::table::Internal;
use crate::value::Value;

use super::instr::CastTarget;
use super::runtime::{Layout, Trap};
use super::types::{FieldType, HeapType, StorageType};

/// The largest small integer on any machine, 31 bits.
///
/// It bounds an array instruction's offset and length before anything else is asked.
const SMI_MAX: u32 = (1 << 30) - 1;

/// An `i31ref`, the low 31 bits of `value` as a signed number.
///
/// What JavaScript is handed and `i31.get_s` reads back.
#[must_use]
pub(crate) fn i31(value: u32) -> Value {
    Value::int(((value << 1) as i32) >> 1)
}

/// What JavaScript may do with a struct or array, compare and hand it back.
///
/// Defining, writing or deleting a property, or preventing extensions, is a `TypeError`.
struct Exported;

/// What is said of every change to a struct or an array.
const OPAQUE: &str = "WebAssembly objects are opaque";

impl crate::host::HostExotic for Exported {
    fn get_own_property(
        &self,
        _: &mut Engine,
        _: ObjectId,
        _: crate::heap::object::PropertyKey,
    ) -> crate::JsResult<crate::host::Exotic<Option<crate::ops::Property>>> {
        Ok(crate::host::Exotic::Answer(None))
    }

    fn define_own_property(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: crate::heap::object::PropertyKey,
        _: &crate::ops::property::Descriptor,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        engine.throw_type(OPAQUE)
    }

    fn get(
        &self,
        _: &mut Engine,
        _: ObjectId,
        _: crate::heap::object::PropertyKey,
        _: Value,
    ) -> crate::JsResult<crate::host::Exotic<Value>> {
        Ok(crate::host::Exotic::Answer(Value::UNDEFINED))
    }

    fn set(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        _: crate::heap::object::PropertyKey,
        _: Value,
        receiver: Value,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        if receiver == Value::object(object.raw()) {
            return engine.throw_type(OPAQUE);
        }
        Ok(crate::host::Exotic::Ordinary)
    }

    fn delete(
        &self,
        engine: &mut Engine,
        _: ObjectId,
        _: crate::heap::object::PropertyKey,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        engine.throw_type(OPAQUE)
    }

    fn prevent_extensions(
        &self,
        engine: &mut Engine,
        _: ObjectId,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        engine.throw_type(OPAQUE)
    }

    fn is_extensible(
        &self,
        _: &mut Engine,
        _: ObjectId,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        Ok(crate::host::Exotic::Answer(false))
    }

    fn get_prototype_of(
        &self,
        _: &mut Engine,
        _: ObjectId,
    ) -> crate::JsResult<crate::host::Exotic<ObjectId>> {
        Ok(crate::host::Exotic::Answer(ObjectId::NONE))
    }

    /// Refused without a throw of its own.
    ///
    /// `Object.setPrototypeOf` throws.
    fn set_prototype_of(
        &self,
        _: &mut Engine,
        _: ObjectId,
        _: ObjectId,
    ) -> crate::JsResult<crate::host::Exotic<bool>> {
        Ok(crate::host::Exotic::Answer(false))
    }
}

/// The most elements an array of this element type may have.
///
/// The whole object with its twelve-byte header must fit a 31-bit small integer on any machine.
fn max_length(field: FieldType) -> u32 {
    ((SMI_MAX - 12) / width(field) as u32) & !3
}

/// Checks a length before anything is allocated for it.
///
/// # Errors
/// A trap, which is what the specification says an allocation that cannot be made is.
pub(crate) fn checked_length(length: u32, field: FieldType) -> Result<usize, Trap> {
    if length > max_length(field) {
        return Err(Trap::OutOfMemory);
    }
    Ok(length as usize)
}

/// Narrows a value to what a packed field holds.
///
/// Only the field's own bits are kept, so a read can widen them again.
#[must_use]
pub(crate) fn pack(value: u64, field: FieldType) -> u64 {
    match field.storage {
        StorageType::I8 => value & 0xff,
        StorageType::I16 => value & 0xffff,
        StorageType::Val(_) => value,
    }
}

/// Widens one back, signed or not.
#[must_use]
pub(crate) fn unpack(value: u128, field: FieldType, signed: bool) -> u128 {
    match (field.storage, signed) {
        (StorageType::I8, true) => u128::from(i32::from(value as u8 as i8) as u32),
        (StorageType::I16, true) => u128::from(i32::from(value as u16 as i16) as u32),
        _ => value,
    }
}

/// How many numeric words one field or element takes, two for a vector, else one.
#[must_use]
pub(crate) fn words(field: FieldType) -> usize {
    if field.storage == StorageType::Val(super::types::ValType::V128) {
        2
    } else {
        1
    }
}

/// The compact cell a reference names, where it names one, then the work is [`cells`]'s.
///
/// [`cells`]: super::cells
fn cell(reference: Value) -> Option<crate::heap::aggregate::AggregateId> {
    reference
        .as_aggregate()
        .map(crate::heap::aggregate::AggregateId::from_raw)
}

/// Reads one struct field, whether it is a reference, and its value either way.
///
/// A number widened, or a vector's two words.
///
/// # Errors
/// A null reference, the only failure once validation has had its say.
pub(crate) fn field(
    engine: &Engine,
    reference: Value,
    layout: &Layout,
    index: u32,
    signed: bool,
) -> Result<(bool, u128, Value), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    Ok(super::cells::field(engine, id, layout, index, signed))
}

/// Writes one.
///
/// # Errors
/// A null reference.
pub(crate) fn set_field(
    engine: &mut Engine,
    reference: Value,
    layout: &Layout,
    index: u32,
    value: u128,
    held_value: Value,
) -> Result<(), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::set_field(engine, id, layout, index, value, held_value);
    Ok(())
}

/// Reads one element of an array, with the bounds check the specification asks for.
///
/// # Errors
/// A null reference, or an index past the end.
pub(crate) fn element(
    engine: &Engine,
    reference: Value,
    at: u32,
    layout: &Layout,
    signed: bool,
) -> Result<(bool, u128, Value), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::element(engine, id, at, layout, signed)
}

/// An array element's bits, for a builtin that knows the array is of `i16`.
///
/// # Errors
/// A null reference, or an index past the end.
pub(crate) fn element_bits(engine: &Engine, reference: Value, at: u32) -> Result<u64, Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::element_bits(engine, id, at)
}

/// The same, written, narrowed to what the element type keeps.
///
/// # Errors
/// A null reference, or an index past the end.
pub(crate) fn set_element_bits(
    engine: &mut Engine,
    reference: Value,
    at: u32,
    value: u64,
) -> Result<(), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::set_element_bits(engine, id, at, value)
}

/// Writes one element.
///
/// # Errors
/// As [`element`].
pub(crate) fn set_element(
    engine: &mut Engine,
    reference: Value,
    at: u32,
    layout: &Layout,
    value: u128,
    held_value: Value,
) -> Result<(), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::set_element(engine, id, at, layout, value, held_value)
}

/// How many elements an array has.
///
/// # Errors
/// A null reference.
pub(crate) fn length(engine: &Engine, reference: Value) -> Result<u32, Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    Ok(super::cells::length(engine, id))
}

/// `array.fill`.
///
/// # Errors
/// A null reference, or a range past the end.
pub(crate) fn fill(
    engine: &mut Engine,
    reference: Value,
    at: u32,
    count: u32,
    layout: &Layout,
    value: u128,
    held_value: Value,
) -> Result<(), Trap> {
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    super::cells::fill(engine, id, at, count, layout, value, held_value)
}

/// `array.copy`, which may be the same array and must behave as though it were not.
///
/// # Errors
/// A null reference on either side, or a range past either end.
pub(crate) fn copy(
    engine: &mut Engine,
    destination: Value,
    to: u32,
    source: Value,
    from: u32,
    count: u32,
) -> Result<(), Trap> {
    // The order of checks tests hold on every tier, the destination's null and range before the
    // source's.
    let Some(into) = cell(destination) else {
        return Err(Trap::NullReference);
    };
    if to
        .checked_add(count)
        .is_none_or(|end| end > super::cells::length(engine, into))
    {
        return Err(Trap::ArrayOutOfBounds);
    }
    let out_of = cell(source).ok_or(Trap::NullReference)?;
    super::cells::copy(engine, into, to, out_of, from, count)
}

/// How many bytes one array element takes, in its run, packed or in a segment.
#[must_use]
pub(crate) fn width(field: FieldType) -> u64 {
    match field.storage {
        StorageType::I8 => 1,
        StorageType::I16 => 2,
        StorageType::Val(kind) => match kind {
            super::types::ValType::I32 | super::types::ValType::F32 => 4,
            super::types::ValType::V128 => 16,
            _ => 8,
        },
    }
}

/// `array.new_data`, the segment's bytes as the run keeps them, packed and little-endian.
///
/// # Errors
/// A range past the end of the segment.
pub(crate) fn array_from_data(
    engine: &mut Engine,
    instance: u32,
    layout: &Layout,
    segment: u32,
    offset: u32,
    length: u32,
) -> Result<Value, Trap> {
    // An offset past what a small integer holds is past the segment, a length too large to make is
    // that trap, and only then the segment's range.
    if offset > SMI_MAX {
        return Err(Trap::DataSegmentOutOfBounds);
    }
    let count = checked_length(length, layout.fields[0])?;
    let bytes = count * layout.width as usize;
    {
        let held = engine.wasm().instances[instance as usize].datas[segment as usize]
            .as_deref()
            .unwrap_or_default();
        if u64::from(offset) + bytes as u64 > held.len() as u64 {
            return Err(Trap::DataSegmentOutOfBounds);
        }
    }
    let made = super::runtime::new_array(engine, layout, length);
    let held = engine.wasm().instances[instance as usize].datas[segment as usize]
        .as_deref()
        .unwrap_or_default();
    let Some(id) = cell(made) else {
        unreachable!("an array is made a compact cell")
    };
    let data = held[offset as usize..offset as usize + bytes].to_vec();
    super::cells::write_data(engine, id, 0, &data);
    Ok(made)
}

/// `array.new_elem`.
///
/// # Errors
/// An array too large to make, or a range past the end of the segment.
pub(crate) fn array_from_elem(
    engine: &mut Engine,
    instance: u32,
    layout: &Layout,
    segment: u32,
    offset: u32,
    length: u32,
) -> Result<Value, Trap> {
    if offset > SMI_MAX {
        return Err(Trap::ElementSegmentOutOfBounds);
    }
    let count = checked_length(length, layout.fields[0])?;
    {
        let items = engine.wasm().instances[instance as usize].elems[segment as usize]
            .as_deref()
            .unwrap_or_default();
        if u64::from(offset) + u64::from(length) > items.len() as u64 {
            return Err(Trap::ElementSegmentOutOfBounds);
        }
    }
    // The segment's values are held by the instance while the array is made.
    let made = super::runtime::new_array(engine, layout, length);
    let items = engine.wasm().instances[instance as usize].elems[segment as usize]
        .as_deref()
        .unwrap_or_default();
    let Some(id) = cell(made) else {
        unreachable!("an array is made a compact cell")
    };
    let values = items[offset as usize..offset as usize + count].to_vec();
    super::cells::write_refs(engine, id, 0, &values);
    Ok(made)
}

/// `array.init_data` and `array.init_elem`.
///
/// # Errors
/// A null reference, or a range past either end.
#[expect(
    clippy::too_many_arguments,
    reason = "the instruction's immediates and operands, as `array.init_data` and `array.init_elem` take them"
)]
pub(crate) fn init_from_segment(
    engine: &mut Engine,
    instance: u32,
    reference: Value,
    to: u32,
    segment: u32,
    from: u32,
    count: u32,
    data: bool,
) -> Result<(), Trap> {
    // The array's null and its range, then the segment's range.
    let Some(id) = cell(reference) else {
        return Err(Trap::NullReference);
    };
    if to
        .checked_add(count)
        .is_none_or(|end| end > super::cells::length(engine, id))
    {
        return Err(Trap::ArrayOutOfBounds);
    }
    let canonical = engine
        .aggregates
        .as_deref()
        .map_or(0, |cells| cells.get(id).canonical);
    let layout = engine
        .wasm()
        .gc_layouts
        .get(&canonical)
        .cloned()
        .ok_or(Trap::NullReference)?;
    let segments = &engine.wasm().instances[instance as usize];
    let (from, count) = (from as usize, count as usize);
    if data {
        let bytes = segments.datas[segment as usize]
            .as_deref()
            .unwrap_or_default();
        let width = layout.cell_bytes as usize;
        if from as u64 + count as u64 * width as u64 > bytes.len() as u64 {
            return Err(Trap::DataSegmentOutOfBounds);
        }
        let data = bytes[from..from + count * width].to_vec();
        super::cells::write_data(engine, id, to, &data);
    } else {
        let items = segments.elems[segment as usize]
            .as_deref()
            .unwrap_or_default();
        if from as u64 + count as u64 > items.len() as u64 {
            return Err(Trap::ElementSegmentOutOfBounds);
        }
        let values = items[from..from + count].to_vec();
        super::cells::write_refs(engine, id, to, &values);
    }
    Ok(())
}

/// An `externref` entering the internal world (`any.convert_extern`).
///
/// What `extern.convert_any` sent out comes back as itself, and a whole number in i31's range is an
/// `i31ref`, as `ToWebAssemblyValue` makes one. Anything else is boxed.
pub(crate) fn internalize(engine: &mut Engine, value: Value) -> Value {
    let value = from_javascript(engine, value);
    if value == Value::NULL || value.as_aggregate().is_some() {
        return value;
    }
    if let Some(small) = as_i31(value) {
        return small;
    }
    let object = engine.new_ordinary_object();
    let index = engine.alloc_internal(Internal::WasmHost(value));
    engine.attach_internal(object, index);
    Value::object(object.raw())
}

/// A number as the `i31ref` it stands for.
///
/// An integer in i31's range, but not minus zero, which an `i31ref` cannot hold.
pub(crate) fn as_i31(value: Value) -> Option<Value> {
    if !value.is_number() {
        return None;
    }
    let number = value.as_number();
    let whole = number.fract() == 0.0 && (-1_073_741_824.0..1_073_741_824.0).contains(&number);
    (whole && !(number == 0.0 && number.is_sign_negative())).then(|| i31(number as i32 as u32))
}

/// Whether a reference is a struct or an array, and which, with its canonical type.
pub(crate) fn shape_of(engine: &Engine, value: Value) -> Option<(bool, u32)> {
    super::cells::shape(engine, cell(value)?)
}

/// And one going back out, its box removed, or itself where it was made inside.
pub(crate) fn externalise(engine: &mut Engine, value: Value) -> Value {
    match boxed(engine, value) {
        Some(held) => held,
        None => to_javascript(engine, value),
    }
}

/// What JavaScript is handed for a compact aggregate, an opaque object of its own class.
///
/// Kept with it ([`Runtime::wrappers`]), so `===`, a `WeakMap` and a `WeakRef` see
/// one object for it.
///
/// [`Runtime::wrappers`]: super::runtime::Runtime::wrappers
pub(crate) fn to_javascript(engine: &mut Engine, value: Value) -> Value {
    let Some(handle) = value.as_aggregate() else {
        return value;
    };
    if let Some(&wrapper) = engine.wasm().wrappers.get(&handle) {
        return Value::object(wrapper.raw());
    }
    let class = wrapper_class(engine);
    let shape = super::runtime::gc_shape(engine, 0);
    let wrapper = engine.alloc_object(
        shape,
        crate::heap::object::ObjectData::HostExotic {
            class,
            word: u64::from(handle),
        },
    );
    let runtime = engine.wasm_mut();
    runtime.wrappers.insert(handle, wrapper);
    runtime.young_wrappers.push(handle);
    Value::object(wrapper.raw())
}

/// And back, a wrapper ([`to_javascript`]) as the aggregate it stands for, anything else itself.
pub(crate) fn from_javascript(engine: &Engine, value: Value) -> Value {
    if !value.is_object() {
        return value;
    }
    match *engine
        .objects
        .get(ObjectId::from_raw(value.as_handle()))
        .data()
    {
        crate::heap::object::ObjectData::HostExotic { class, word }
            if Some(class) == engine.wasm().wrapper_class =>
        {
            Value::aggregate(word as u32)
        }
        _ => value,
    }
}

/// The class of the wrappers, registered with the first.
///
/// What JavaScript may do with one is what it may do with any aggregate ([`Exported`]).
fn wrapper_class(engine: &mut Engine) -> crate::host::HostClass {
    if let Some(class) = engine.wasm().wrapper_class {
        return class;
    }
    let spec = crate::host::ClassSpec {
        name: "WebAssembly.GC",
        immutable_prototype: true,
        exotic: Some(Rc::new(Exported)),
        ..crate::host::ClassSpec::default()
    };
    let class = engine.register_host_class(spec);
    engine.wasm_mut().wrapper_class = Some(class);
    class
}

/// What a box holds, if this is one.
fn boxed(engine: &Engine, value: Value) -> Option<Value> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        return None;
    };
    match engine.internals.get(index as usize) {
        Some(Internal::WasmHost(held)) => Some(*held),
        _ => None,
    }
}

/// Whether a reference is of a type.
///
/// The three hierarchies are disjoint, so this mostly asks which one a value is in.
#[must_use]
pub(crate) fn type_test(engine: &Engine, reference: Value, target: CastTarget) -> bool {
    if reference == Value::NULL {
        return target.nullable;
    }
    // What it is, decided once, the borrow of the side table cannot be held while the function
    // table is asked.
    let shape = shape_of(engine, reference);
    // An `i31ref` is a small integer in `[-2^30, 2^30)`, as `as_i31` makes it, and testing the
    // range keeps the cast from trusting other numbers.
    let is_i31 = reference
        .as_int()
        .is_some_and(|number| (-(1 << 30)..(1 << 30)).contains(&number));
    let host = boxed(engine, reference).is_some();
    match target.heap {
        // A host value is in the internal world but is not one of its values, it is `any` and
        // nothing narrower.
        HeapType::Any => shape.is_some() || is_i31 || host,
        HeapType::Eq => shape.is_some() || is_i31,
        HeapType::I31 => is_i31,
        HeapType::Struct => shape.is_some_and(|(array, _)| !array),
        HeapType::Array => shape.is_some_and(|(array, _)| array),
        HeapType::None | HeapType::NoFunc | HeapType::NoExtern | HeapType::NoExn => false,
        HeapType::Func => super::runtime::func_of(engine, reference).is_some(),
        HeapType::Extern => true,
        // Only exception values are tested against it, and each non-null one is an `exnref`, a
        // `WebAssembly.Exception` or what a `catch_all_ref` caught.
        HeapType::Exn => true,
        HeapType::Concrete(canonical) => {
            if let Some((_, held)) = shape {
                return super::runtime::descends(engine, held, canonical);
            }
            match super::runtime::func_of(engine, reference) {
                Some(func) => {
                    let theirs = engine.wasm().funcs[func as usize].canonical;
                    super::runtime::descends(engine, theirs, canonical)
                }
                None => false,
            }
        }
    }
}

/// What an out-of-line struct, array or conversion instruction takes and leaves.
///
/// On both stacks ([`exec::gc_step`]), references and numbers in and out, deepest first.
/// What the compiled tier hands its shim.
///
/// [`exec::gc_step`]: super::exec::gc_step
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[derive(Debug, Default)]
pub(crate) struct Effect {
    pub(crate) refs_in: usize,
    pub(crate) nums_in: Vec<super::types::ValType>,
    pub(crate) refs_out: usize,
    pub(crate) nums_out: Vec<super::types::ValType>,
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
impl Effect {
    /// The words the numbers in take, a vector two.
    pub(crate) fn words_in(&self) -> usize {
        self.nums_in.iter().map(|kind| kind.slots() as usize).sum()
    }
}

/// [`Effect`] of `op` in `code` of `module`.
///
/// `None` for another instruction or a type the module does not lay out.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) fn effect(
    module: &super::runtime::Lowered,
    code: &super::instr::Code,
    op: super::instr::Op,
) -> Option<Effect> {
    use super::instr::Op;
    use super::types::ValType;
    let layout = |index: u32| module.layouts.get(index as usize).cloned().flatten();
    // A field's value, a reference, or a number of its unpacked type.
    let value = |field: FieldType| match field.storage.unpacked() {
        ValType::Ref(_) => None,
        kind => Some(kind),
    };
    let i32 = ValType::I32;
    let one = |refs_in, nums_in, refs_out, nums_out| {
        Some(Effect {
            refs_in,
            nums_in,
            refs_out,
            nums_out,
        })
    };
    match op {
        Op::StructNew(index) => {
            let layout = layout(index)?;
            let refs = layout
                .cell_places
                .iter()
                .filter(|place| place.is_ref())
                .count();
            let nums = layout
                .fields
                .iter()
                .filter_map(|&field| value(field))
                .collect();
            one(refs, nums, 1, Vec::new())
        }
        Op::StructNewDefault(_) => one(0, Vec::new(), 1, Vec::new()),
        Op::StructGet(pair) | Op::StructGetS(pair) | Op::StructGetU(pair) => {
            let both = code.pairs[pair as usize];
            match value(*layout(both.first)?.fields.get(both.second as usize)?) {
                None => one(1, Vec::new(), 1, Vec::new()),
                Some(kind) => one(1, Vec::new(), 0, vec![kind]),
            }
        }
        Op::StructSet(pair) => {
            let both = code.pairs[pair as usize];
            match value(*layout(both.first)?.fields.get(both.second as usize)?) {
                None => one(2, Vec::new(), 0, Vec::new()),
                Some(kind) => one(1, vec![kind], 0, Vec::new()),
            }
        }
        Op::ArrayNew(index) => match value(*layout(index)?.fields.first()?) {
            None => one(1, vec![i32], 1, Vec::new()),
            Some(kind) => one(0, vec![kind, i32], 1, Vec::new()),
        },
        Op::ArrayNewDefault(_) => one(0, vec![i32], 1, Vec::new()),
        Op::ArrayNewFixed(pair) => {
            let both = code.pairs[pair as usize];
            let count = both.second as usize;
            match value(*layout(both.first)?.fields.first()?) {
                None => one(count, Vec::new(), 1, Vec::new()),
                Some(kind) => one(0, vec![kind; count], 1, Vec::new()),
            }
        }
        Op::ArrayNewData(_) | Op::ArrayNewElem(_) => one(0, vec![i32, i32], 1, Vec::new()),
        Op::ArrayGet(index) | Op::ArrayGetS(index) | Op::ArrayGetU(index) => {
            match value(*layout(index)?.fields.first()?) {
                None => one(1, vec![i32], 1, Vec::new()),
                Some(kind) => one(1, vec![i32], 0, vec![kind]),
            }
        }
        Op::ArraySet(index) => match value(*layout(index)?.fields.first()?) {
            None => one(2, vec![i32], 0, Vec::new()),
            Some(kind) => one(1, vec![i32, kind], 0, Vec::new()),
        },
        Op::ArrayLen => one(1, Vec::new(), 0, vec![i32]),
        Op::ArrayFill(index) => match value(*layout(index)?.fields.first()?) {
            None => one(2, vec![i32, i32], 0, Vec::new()),
            Some(kind) => one(1, vec![i32, kind, i32], 0, Vec::new()),
        },
        Op::ArrayCopy => one(2, vec![i32, i32, i32], 0, Vec::new()),
        Op::ArrayInitData(_) | Op::ArrayInitElem(_) => one(1, vec![i32, i32, i32], 0, Vec::new()),
        Op::AnyConvertExtern | Op::ExternConvertAny => one(1, Vec::new(), 1, Vec::new()),
        _ => None,
    }
}
