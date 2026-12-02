// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The optimizing Wasm tier's builder, a validated body ([`Code`]) as a Peak graph.
//!
//! The graph is SSA from the start, with a phi at every loop header for every position that the phi
//! pass later prunes, and values are never boxed. A guarded memory ([`guard`]) is accessed
//! unchecked, and a loop polls the doorbell (`Builder::hear_doorbell`) so
//! [`Engine::interrupt`] can stop it. Anything it does not take keeps its baseline code.
//!
//! [`guard`]: super::guard
//! [`Engine::interrupt`]: crate::Engine::interrupt

use rustc_hash::FxHashMap as HashMap;

use rockjumper_jit::opt::graph::{
    BlockId, End, Graph, NodeId, Op, Repr, Type, WasmAccess, WasmBody, WasmCallRefs, WasmCond,
    WasmConvert as ConvertOp, WasmFloat as FloatOp, WasmGc, WasmInline, WasmInt as IntOp,
    WasmTables, WasmVector as VectorOp,
};

use super::compile::{Shims, cache, field, slot, trap, view};
use super::emit::Shape;
use super::instr::{Code, LoadKind, Op as W, StoreKind};
use super::runtime::feedback;
use super::types::ValType;
use rockjumper_jit::vector::VUn;

/// The optimizing tier's machine code for a body, or why the tier refuses it.
pub(super) fn generate(
    code: &Code,
    module: &super::runtime::Compiled,
    shims: &Shims,
    body: u32,
) -> Result<super::emit::Made, String> {
    let mut graph = graph(code, module, shims, body, planned(code, module, body))?;
    let made =
        rockjumper_jit::backend::compile(&mut graph, &rockjumper_jit::backend::Runtime::default());
    if dumped(body) {
        crate::jit::dump(&graph, &format!("wasm body {body}, compiled"));
    }
    Ok(made_of(code, module, made?))
}

/// A body's graph, for compiling here or on the pool's thread, from the lowered module.
pub(super) fn graph(
    code: &Code,
    module: &super::runtime::Lowered,
    shims: &Shims,
    body: u32,
    plan: Option<super::plan::Plan>,
) -> Result<Graph, String> {
    let graph = Builder::new(code, module, shims, body, plan)?.run()?;
    if dumped(body) {
        crate::jit::dump(&graph, &format!("wasm body {body}, built"));
    }
    Ok(graph)
}

/// Which callees a body's graph inlines, from its baseline code's counts.
pub(super) fn planned(
    code: &Code,
    module: &super::runtime::Compiled,
    body: u32,
) -> Option<super::plan::Plan> {
    (inlining() && code.ops.len() < 1 << 24)
        .then(|| {
            super::plan::plan(module, body, |callee| {
                callee.handlers.is_empty() && takes(callee, module)
            })
        })
        .flatten()
}

/// `ROCKJUMPER_WASM_DUMP_OPT=<body>`, that body's graph as built and compiled.
fn dumped(body: u32) -> bool {
    static WANTED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_WASM_DUMP_OPT")
            .ok()?
            .parse()
            .ok()
    }) == Some(body)
}

/// A body's loops by first instruction, and whether each turns by a plain jump.
fn heads_of(code: &Code) -> HashMap<u32, bool> {
    let mut heads: HashMap<u32, bool> = HashMap::default();
    super::emit::ways_round(code, |_, target, plain| {
        heads
            .entry(target)
            .and_modify(|alone| *alone = false)
            .or_insert(plain);
    });
    heads
}

/// What the lowering made, as the baseline's generator answers.
pub(super) fn made_of(
    code: &Code,
    module: &super::runtime::Lowered,
    made: rockjumper_jit::backend::Compiled,
) -> super::emit::Made {
    let offset = |code: &Code, pc: u32| code.positions.at(pc).unwrap_or(code.start);
    let mut sites = Vec::with_capacity(made.wasm_sites.len());
    let mut inlined = Vec::new();
    for &(native, at) in &made.wasm_sites {
        let (mut pc, mut site) = (at & 0x00ff_ffff, at >> 24);
        let mut frames = Vec::new();
        while site != 0 {
            let held = made.wasm_inlined[site as usize - 1];
            let callee = &module.codes[held.body as usize];
            frames.push((module.imported_funcs() + held.body, offset(callee, pc)));
            (pc, site) = (held.call & 0x00ff_ffff, held.call >> 24);
        }
        sites.push((native, offset(code, pc)));
        if !frames.is_empty() {
            inlined.push((native, frames.into_boxed_slice()));
        }
    }
    // The optimizing tier's ops by name, where `ROCKJUMPER_PROF_OPS` asked the backend for them.
    let ops = made
        .op_ranges
        .into_iter()
        .map(|(from, to, name)| {
            (
                from,
                to,
                name.strip_prefix("op ")
                    .map_or_else(|| name.clone(), str::to_string)
                    .into(),
            )
        })
        .collect();
    super::emit::Made {
        bytes: made.bytes,
        way_in: made.wasm_way_in as usize,
        sites,
        inlined,
        unchecked: made.wasm_unchecked,
        ops,
        direct: made.wasm_direct,
    }
}

/// Whether the tier will take a body, asked when its baseline code is made.
pub(super) fn takes(code: &Code, module: &super::runtime::Lowered) -> bool {
    not_taken(code, module).is_none()
}

/// Why the tier refuses a body, the first [`takes`] condition it fails (`ROCKJUMPER_WASM_TRACE_TIER`).
pub(super) fn not_taken(code: &Code, module: &super::runtime::Lowered) -> Option<&'static str> {
    // Integers past the registers are passed in the caller's words. Floats are not.
    let fits = |types: &[ValType]| {
        types.iter().all(|&kind| repr_of(kind).is_ok())
            && types
                .iter()
                .filter(|&&kind| repr_of(kind).is_ok_and(Repr::is_float))
                .count()
                <= rockjumper_jit::backend::WASM_PARAMS.1
    };
    if code
        .handlers
        .iter()
        .flat_map(|handler| &handler.catches)
        .any(|catch| catch.tag != u32::MAX && !carries(module, catch.tag))
    {
        return Some("an exception that carries a vector");
    }
    if !fits(&code.signature.params) {
        return Some("its parameters");
    }
    if code.signature.results.len() > 1
        || !code
            .signature
            .results
            .iter()
            .all(|&kind| repr_of(kind).is_ok())
    {
        return Some("its results");
    }
    if !code
        .num_local_types
        .iter()
        .all(|&kind| local_repr(kind).is_ok())
    {
        return Some("a local's type");
    }
    if !code
        .memargs
        .iter()
        .all(|arg| arg.memory == 0 && u32::try_from(arg.offset).is_ok())
    {
        return Some("a memory other than the first, or a wide offset");
    }
    refused_op(code, module).map(op_family)
}

/// Whether a tag's exception carries only numbers and references.
fn carries(module: &super::runtime::Lowered, tag: u32) -> bool {
    module.tag_params(tag).is_some_and(|params| {
        params
            .iter()
            .all(|&kind| kind.is_ref() || repr_of(kind).is_ok_and(|repr| repr != Repr::V128))
    })
}

/// The first instruction the tier will not build, printed by `ROCKJUMPER_WASM_TRACE_TIER`.
pub(super) fn refused_op<'c>(code: &'c Code, module: &super::runtime::Lowered) -> Option<&'c W> {
    let memory = super::guard::enabled() && module.memory_is_wide(0) == Some(false);
    let global = |index: u32| {
        module
            .global_type(index)
            .is_some_and(|kind| repr_of(kind).is_ok())
    };
    code.ops.iter().find(|op| !match **op {
        W::Load(..) | W::Store(..) => memory,
        W::GlobalGet(index) | W::GlobalSet(index) => global(index),
        W::Call(index) => module
            .signature_of_func(index)
            .is_some_and(|signature| callable(signature).is_ok()),
        W::CallIndirect(pair) => {
            let both = code.pairs[pair as usize];
            module.table_is_wide(both.second) == Some(false)
                && module
                    .signature_of_type(both.first)
                    .is_some_and(|signature| callable(signature).is_ok())
        }
        W::MemorySize(0) | W::MemoryGrow(0) | W::MemoryFill(0) => memory,
        W::Simd(code) => {
            super::emit::shape(code).is_some()
                || matches!(
                    code,
                    15..=20 | 82 | 83 | 99 | 131 | 163 | 195 | 100 | 132 | 164 | 196
                )
        }
        W::SimdLane(code, _) => (21..=34).contains(&code),
        W::SimdShuffle(_)
        | W::ConstV128(_)
        | W::LocalGetV128(_)
        | W::LocalSetV128(_)
        | W::LocalTeeV128(_)
        | W::DropV128
        | W::SelectV128 => true,
        W::SimdMem(code, _) => memory && matches!(code, 0..=11 | 92 | 93),
        W::SimdMemLane(code, _) => memory && (88..=91).contains(&code),
        W::MemoryCopy(pair) => {
            memory && code.pairs[pair as usize].first == 0 && code.pairs[pair as usize].second == 0
        }
        W::StructGet(pair) | W::StructGetS(pair) | W::StructGetU(pair) | W::StructSet(pair) => {
            let both = code.pairs[pair as usize];
            field_of(module, both.first, both.second).is_ok()
        }
        W::ArrayGet(index) | W::ArrayGetS(index) | W::ArrayGetU(index) | W::ArraySet(index) => {
            field_of(module, index, 0).is_ok()
        }
        W::GlobalGetRef(index) | W::GlobalSetRef(index) => {
            module.global_type(index).is_some_and(ValType::is_ref)
        }
        W::CallRef(kind) => module
            .signature_of_type(kind)
            .is_some_and(|signature| callable(signature).is_ok()),
        W::RefFunc(_) => true,
        W::Throw(tag) => carries(module, tag),
        W::ThrowRef | W::Rethrow(_) => true,
        W::StructNew(_)
        | W::StructNewDefault(_)
        | W::ArrayNew(_)
        | W::ArrayNewDefault(_)
        | W::ArrayNewFixed(_)
        | W::ArrayNewData(_)
        | W::ArrayNewElem(_)
        | W::ArrayFill(_)
        | W::ArrayCopy
        | W::ArrayInitData(_)
        | W::ArrayInitElem(_)
        | W::AnyConvertExtern
        | W::ExternConvertAny => out_of_line(module, code, **op).is_ok(),
        _ => computes(op),
    })
}

/// A refused instruction's family, as [`not_taken`] says it.
pub(super) fn op_family(op: &W) -> &'static str {
    match op {
        W::Load(..)
        | W::Store(..)
        | W::MemorySize(_)
        | W::MemoryGrow(_)
        | W::MemoryFill(_)
        | W::MemoryCopy(_)
        | W::SimdMem(..)
        | W::SimdMemLane(..) => "memory",
        W::Call(_) | W::CallIndirect(_) | W::CallRef(_) => "a call's signature",
        W::ReturnCall(_) | W::ReturnCallIndirect(_) | W::ReturnCallRef => "tail calls",
        W::Throw(_) | W::ThrowRef | W::Rethrow(_) => "a throw",
        W::GlobalGet(_) | W::GlobalSet(_) | W::GlobalGetRef(_) | W::GlobalSetRef(_) => "a global",
        W::StructGet(_)
        | W::StructGetS(_)
        | W::StructGetU(_)
        | W::StructSet(_)
        | W::ArrayGet(_)
        | W::ArrayGetS(_)
        | W::ArrayGetU(_)
        | W::ArraySet(_) => "a field",
        _ => "an instruction the tier does not build",
    }
}

/// The instructions [`Builder::instruction`] takes whatever their operands, what [`takes`] asks.
fn computes(op: &W) -> bool {
    use W::{
        ArrayLen, Br, BrCopy, BrIf, BrIfCopy, BrIfNot, BrOnCast, BrOnCastFail, BrOnNonNull,
        BrOnNonNullCopy, BrOnNull, BrOnNullCopy, BrTable, Const32, Const64, ConstF32, ConstF64,
        Drop, DropRef, F32Abs, F32Add, F32Ceil, F32ConvertI32S, F32ConvertI32U, F32ConvertI64S,
        F32ConvertI64U, F32Copysign, F32DemoteF64, F32Div, F32Eq, F32Floor, F32Ge, F32Gt, F32Le,
        F32Lt, F32Max, F32Min, F32Mul, F32Ne, F32Nearest, F32Neg, F32ReinterpretI32, F32Sqrt,
        F32Sub, F32Trunc, F64Abs, F64Add, F64Ceil, F64ConvertI32S, F64ConvertI32U, F64ConvertI64S,
        F64ConvertI64U, F64Copysign, F64Div, F64Eq, F64Floor, F64Ge, F64Gt, F64Le, F64Lt, F64Max,
        F64Min, F64Mul, F64Ne, F64Nearest, F64Neg, F64PromoteF32, F64ReinterpretI64, F64Sqrt,
        F64Sub, F64Trunc, I31GetS, I31GetU, I32Add, I32And, I32Clz, I32Ctz, I32DivS, I32DivU,
        I32Eq, I32Eqz, I32Extend8S, I32Extend16S, I32GeS, I32GeU, I32GtS, I32GtU, I32LeS, I32LeU,
        I32LtS, I32LtU, I32Mul, I32Ne, I32Or, I32Popcnt, I32ReinterpretF32, I32RemS, I32RemU,
        I32Rotl, I32Rotr, I32Shl, I32ShrS, I32ShrU, I32Sub, I32TruncF32S, I32TruncF32U,
        I32TruncF64S, I32TruncF64U, I32TruncSatF32S, I32TruncSatF32U, I32TruncSatF64S,
        I32TruncSatF64U, I32WrapI64, I32Xor, I64Add, I64And, I64Clz, I64Ctz, I64DivS, I64DivU,
        I64Eq, I64Eqz, I64Extend8S, I64Extend16S, I64Extend32S, I64ExtendI32S, I64ExtendI32U,
        I64GeS, I64GeU, I64GtS, I64GtU, I64LeS, I64LeU, I64LtS, I64LtU, I64Mul, I64Ne, I64Or,
        I64Popcnt, I64ReinterpretF64, I64RemS, I64RemU, I64Rotl, I64Rotr, I64Shl, I64ShrS, I64ShrU,
        I64Sub, I64TruncF32S, I64TruncF32U, I64TruncF64S, I64TruncF64U, I64TruncSatF32S,
        I64TruncSatF32U, I64TruncSatF64S, I64TruncSatF64U, I64Xor, LocalGet, LocalGetRef, LocalSet,
        LocalSetRef, LocalTee, LocalTeeRef, RefAsNonNull, RefCast, RefEq, RefI31, RefIsNull,
        RefNull, RefTest, Return, Select, SelectRef, Unreachable,
    };
    matches!(
        op,
        Unreachable
            | Br(_)
            | BrCopy(_)
            | BrIf(_)
            | BrIfNot(_)
            | BrIfCopy(_)
            | BrTable { .. }
            | Return
            | Drop
            | Select
            | LocalGet(_)
            | LocalSet(_)
            | LocalTee(_)
            | Const32(_)
            | ConstF64(_)
            | I32Eqz
            | I32Eq
            | I32Ne
            | I32LtS
            | I32GtS
            | I32LeS
            | I32GeS
            | I32LtU
            | I32GtU
            | I32LeU
            | I32GeU
            | I32DivS
            | I32DivU
            | I32RemS
            | I32RemU
            | I32Clz
            | I32Ctz
            | I32Popcnt
            | I32Rotl
            | I32Rotr
            | I32Extend8S
            | I32Extend16S
            | I32Add
            | I32Sub
            | I32Mul
            | I32And
            | I32Or
            | I32Xor
            | I32Shl
            | I32ShrS
            | I32ShrU
            | F64Eq
            | F64Ne
            | F64Lt
            | F64Gt
            | F64Le
            | F64Ge
            | F64Add
            | F64Sub
            | F64Mul
            | F64Div
            | F64Min
            | F64Max
            | F64Sqrt
            | F64Abs
            | F64Floor
            | F64Ceil
            | F64Trunc
            | F64Neg
            | F64Nearest
            | F64ConvertI32S
            | F64ConvertI32U
            | Const64(_)
            | I64Eqz
            | I64Eq
            | I64Ne
            | I64LtS
            | I64LtU
            | I64GtS
            | I64GtU
            | I64LeS
            | I64LeU
            | I64GeS
            | I64GeU
            | I64Add
            | I64Sub
            | I64Mul
            | I64And
            | I64Or
            | I64Xor
            | I64Shl
            | I64ShrS
            | I64ShrU
            | I64Rotl
            | I64Rotr
            | I64Clz
            | I64Ctz
            | I64Popcnt
            | I64DivS
            | I64DivU
            | I64RemS
            | I64RemU
            | I64Extend8S
            | I64Extend16S
            | I64Extend32S
            | I32WrapI64
            | I64ExtendI32S
            | I64ExtendI32U
            | F64ConvertI64S
            | F64ConvertI64U
            | I64ReinterpretF64
            | F64ReinterpretI64
            | ConstF32(_)
            | F64Copysign
            | F32Add
            | F32Sub
            | F32Mul
            | F32Div
            | F32Min
            | F32Max
            | F32Copysign
            | F32Abs
            | F32Neg
            | F32Sqrt
            | F32Ceil
            | F32Floor
            | F32Trunc
            | F32Nearest
            | F32Eq
            | F32Ne
            | F32Lt
            | F32Gt
            | F32Le
            | F32Ge
            | F32DemoteF64
            | F64PromoteF32
            | F32ConvertI32S
            | F32ConvertI32U
            | F32ConvertI64S
            | F32ConvertI64U
            | I32ReinterpretF32
            | F32ReinterpretI32
            | I32TruncSatF32S
            | I32TruncSatF32U
            | I32TruncSatF64S
            | I32TruncSatF64U
            | I64TruncSatF32S
            | I64TruncSatF32U
            | I64TruncSatF64S
            | I64TruncSatF64U
            | I32TruncF32S
            | I32TruncF32U
            | I32TruncF64S
            | I32TruncF64U
            | I64TruncF32S
            | I64TruncF32U
            | I64TruncF64S
            | I64TruncF64U
            | LocalGetRef(_)
            | LocalSetRef(_)
            | LocalTeeRef(_)
            | DropRef
            | SelectRef
            | RefNull
            | RefIsNull
            | RefEq
            | RefAsNonNull
            | ArrayLen
            | RefI31
            | I31GetS
            | I31GetU
            | BrOnNull(_)
            | BrOnNullCopy(_)
            | BrOnNonNull(_)
            | BrOnNonNullCopy(_)
            | RefTest(_)
            | RefCast(_)
            | BrOnCast(_)
            | BrOnCastFail(_)
    )
}

/// What an engine-run instruction takes and answers ([`gc::effect`]).
///
/// [`gc::effect`]: super::gc::effect
fn out_of_line(
    module: &super::runtime::Lowered,
    code: &Code,
    op: W,
) -> Result<(usize, Vec<Repr>, Repr), String> {
    let effect =
        super::gc::effect(module, code, op).ok_or("an instruction the engine says nothing of")?;
    let numbers = effect
        .nums_in
        .iter()
        .map(|&kind| repr_of(kind))
        .collect::<Result<Vec<_>, _>>()?;
    let answer = match (effect.refs_out, effect.nums_out.as_slice()) {
        (0, []) => Repr::None,
        (1, []) => Repr::Tagged,
        (0, [kind]) => repr_of(*kind)?,
        _ => return Err("an instruction that leaves more than one value".into()),
    };
    if effect.refs_in >= 1 << 16 || numbers.len() >= 1 << 15 {
        return Err("an instruction of more operands than its words hold".into());
    }
    Ok((effect.refs_in, numbers, answer))
}

/// Where a struct field or array element is, and how it is read.
fn field_of(module: &super::runtime::Lowered, kind: u32, field: u32) -> Result<Field, String> {
    let layout = module
        .layouts
        .get(kind as usize)
        .and_then(Option::as_ref)
        .ok_or("a struct or array type")?;
    cell_field_of(layout, field)
}

/// [`field_of`] of a compact cell, its byte from the cell's address.
fn cell_field_of(layout: &super::runtime::Layout, field: u32) -> Result<Field, String> {
    use super::runtime::CellPlace;
    use super::types::StorageType;
    let place = *layout.cell_places.get(field as usize).ok_or("a field")?;
    if layout.array && !layout.cell_bytes.is_power_of_two() {
        return Err("an element of a width no power of two".into());
    }
    let declared = layout.fields[field as usize];
    let number = match place {
        CellPlace::Num(_) => Some(match declared.storage {
            StorageType::I8 => (WasmAccess::SignedByte, WasmAccess::Byte, Repr::Int32),
            StorageType::I16 => (WasmAccess::SignedHalf, WasmAccess::Half, Repr::Int32),
            StorageType::Val(ValType::I32) => (WasmAccess::Word, WasmAccess::Word, Repr::Int32),
            StorageType::Val(ValType::I64) => (WasmAccess::Long, WasmAccess::Long, Repr::Int64),
            StorageType::Val(ValType::F32) => {
                (WasmAccess::Single, WasmAccess::Single, Repr::Float32)
            }
            StorageType::Val(ValType::F64) => {
                (WasmAccess::Double, WasmAccess::Double, Repr::Float64)
            }
            other @ StorageType::Val(_) => return Err(format!("a field of {other:?}")),
        }),
        CellPlace::Value(_) | CellPlace::Handle(_) => None,
    };
    Ok(Field {
        number,
        byte: crate::heap::aggregate::HEAD as u32 + place.at(),
        mutable: declared.mutable,
        shift: layout.cell_bytes.trailing_zeros() as u8,
        handle: matches!(place, CellPlace::Handle(_)),
        non_null: matches!(declared.storage, StorageType::Val(kind) if never_null(kind)),
    })
}

/// Where a struct field is from its object's address.
fn field_offset(field: &Field) -> u32 {
    field.byte
}

/// Where an array element is from its address ([`Builder::element`]).
fn element_offset(field: &Field) -> u32 {
    field.byte
}

/// See [`field_of`], the access when read signed, unsigned, and the representation.
struct Field {
    number: Option<(WasmAccess, WasmAccess, Repr)>,
    /// A struct's field's first byte past the record's head.
    byte: u32,
    mutable: bool,
    shift: u8,
    /// A compact cell's reference to an aggregate, kept as its four-byte handle.
    handle: bool,
    /// A reference of a type that is never null.
    non_null: bool,
}

/// Whether a value of `kind` is a reference that is never null.
fn never_null(kind: ValType) -> bool {
    matches!(
        kind,
        ValType::Ref(super::types::RefType {
            nullable: false,
            ..
        })
    )
}

/// A callee's signature where the tier takes it, its parameter count and result.
fn callable(signature: &super::types::FuncType) -> Result<(usize, Repr), String> {
    let params = signature
        .params
        .iter()
        .map(|&kind| repr_of(kind))
        .collect::<Result<Vec<_>, _>>()?;
    if params.iter().filter(|repr| repr.is_float()).count() > rockjumper_jit::backend::WASM_PARAMS.1
    {
        return Err("a callee's float parameters past the registers".into());
    }
    let result = match *signature.results {
        [] => Repr::None,
        [kind] => repr_of(kind)?,
        _ => return Err("a callee with more than one result".into()),
    };
    Ok((params.len(), result))
}

/// What a load of a kind reads, and the representation of what it answers.
fn load_of(kind: LoadKind) -> (WasmAccess, Repr) {
    let (int, long, float) = (Repr::Int32, Repr::Int64, Repr::Float64);
    match kind {
        LoadKind::I32 => (WasmAccess::Word, int),
        LoadKind::I64 => (WasmAccess::Long, long),
        LoadKind::F64 => (WasmAccess::Double, float),
        LoadKind::I32S8 => (WasmAccess::SignedByte, int),
        LoadKind::I32U8 => (WasmAccess::Byte, int),
        LoadKind::I32S16 => (WasmAccess::SignedHalf, int),
        LoadKind::I32U16 => (WasmAccess::Half, int),
        LoadKind::I64S8 => (WasmAccess::SignedByteLong, long),
        LoadKind::I64U8 => (WasmAccess::Byte, long),
        LoadKind::I64S16 => (WasmAccess::SignedHalfLong, long),
        LoadKind::I64U16 => (WasmAccess::Half, long),
        LoadKind::I64S32 => (WasmAccess::SignedWordLong, long),
        LoadKind::I64U32 => (WasmAccess::Word, long),
        LoadKind::F32 => (WasmAccess::Single, Repr::Float32),
    }
}

/// What a store of a kind writes.
fn store_of(kind: StoreKind) -> WasmAccess {
    match kind {
        StoreKind::I32 | StoreKind::I64As32 => WasmAccess::Word,
        StoreKind::I64 => WasmAccess::Long,
        StoreKind::F64 => WasmAccess::Double,
        StoreKind::I32As8 | StoreKind::I64As8 => WasmAccess::Byte,
        StoreKind::I32As16 | StoreKind::I64As16 => WasmAccess::Half,
        StoreKind::F32 => WasmAccess::Single,
    }
}

/// The representation a value of a type is kept in.
fn repr_of(kind: ValType) -> Result<Repr, String> {
    match kind {
        _ if kind.is_ref() => Ok(Repr::Tagged),
        ValType::I32 => Ok(Repr::Int32),
        ValType::I64 => Ok(Repr::Int64),
        ValType::F32 => Ok(Repr::Float32),
        ValType::F64 => Ok(Repr::Float64),
        other => Err(format!("a value of {other:?}")),
    }
}

/// The representation a local of a type is kept in, a `v128` taking two slots.
fn local_repr(kind: ValType) -> Result<Repr, String> {
    match kind {
        ValType::V128 => Ok(Repr::V128),
        other => repr_of(other),
    }
}

/// What the optimizer's JavaScript-minded passes see of a representation.
fn type_of(repr: Repr) -> Type {
    match repr {
        Repr::Int32 => Type::Int32,
        Repr::Bool => Type::Bool,
        Repr::Float64 | Repr::Float32 => Type::Number,
        _ => Type::Any,
    }
}

/// What a way into a block brings, locals then operands, numbers and references.
type Frames = (Vec<NodeId>, Vec<NodeId>);

/// Where an inlined callee's returns go, the block after the call, and each return.
type Returns = (Option<BlockId>, Vec<(BlockId, NodeId)>);

struct Builder<'a> {
    code: &'a Code,
    module: &'a super::runtime::Lowered,
    graph: Graph,
    /// The guarded memory's base, the globals' table and the doorbell, made on first use.
    base: Option<NodeId>,
    globals: Option<NodeId>,
    doorbell: Option<NodeId>,
    /// Where each region's watched calls go on failure, one block per region.
    pads: HashMap<u32, (BlockId, u32)>,
    /// The block each instruction begins, once something goes there.
    blocks: Vec<Option<BlockId>>,
    /// The loop headers, and whether each one way round is a plain jump ([`heads_of`]).
    heads: HashMap<u32, bool>,
    /// What each way into an unbegun block brings.
    arriving: HashMap<BlockId, Vec<Frames>>,
    /// A loop header's phis, one per position of either stack.
    headers: HashMap<BlockId, (Vec<NodeId>, Vec<NodeId>)>,
    current: Option<BlockId>,
    /// The locals, then the operand stack.
    frame: Vec<NodeId>,
    locals: usize,
    /// The reference locals then operands, [`Repr::Tagged`] values.
    refs: Vec<NodeId>,
    ref_locals: usize,
    /// The objects' cage, read in the entry block once.
    objects: Option<NodeId>,
    /// The body's index in its module.
    body: u32,
    /// How many `call_ref`s come before this instruction ([`Lowered::call_sites`]).
    ///
    /// [`Lowered::call_sites`]: super::runtime::Lowered::call_sites
    call_refs: u32,
    pc: u32,
    /// Which inlined callee this is ([`WasmBody::inlined`]), and where its returns go.
    site: u32,
    returns: Option<Returns>,
    /// How many more instructions inlined callees may take without a plan.
    inline_budget: usize,
    /// The callees to inline ([`plan`]), and the plan's node of this body.
    ///
    /// [`plan`]: super::plan
    plan: Option<super::plan::Plan>,
    node: u32,
    /// The references validation knows are never null, so reads through them go unchecked.
    non_null: rustc_hash::FxHashSet<NodeId>,
}

/// What the builder keeps of the body being read ([`Builder::swap`]).
struct Reading<'a> {
    code: &'a Code,
    body: u32,
    frame: Vec<NodeId>,
    locals: usize,
    refs: Vec<NodeId>,
    ref_locals: usize,
    blocks: Vec<Option<BlockId>>,
    heads: HashMap<u32, bool>,
    call_refs: u32,
    pc: u32,
    site: u32,
    returns: Option<Returns>,
    node: u32,
}

/// The most instructions an inlined callee has, and the body's total budget.
const INLINE_MOST: usize = 20;
const HOT_MOST: usize = 60;
const INLINE_BUDGET: usize = 240;

/// `ROCKJUMPER_WASM_INLINE=0` turns inlining off.
fn inlining() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !crate::switches::env_text("ROCKJUMPER_WASM_INLINE").is_ok_and(|held| held == "0")
    })
}

impl<'a> Builder<'a> {
    fn new(
        code: &'a Code,
        module: &'a super::runtime::Lowered,
        shims: &Shims,
        body: u32,
        plan: Option<super::plan::Plan>,
    ) -> Result<Self, String> {
        let params = code
            .signature
            .params
            .iter()
            .map(|&kind| repr_of(kind))
            .collect::<Result<Vec<_>, _>>()?;
        let result = match *code.signature.results {
            [] => None,
            [kind] => Some(repr_of(kind)?),
            _ => return Err("more than one result".into()),
        };
        if params.iter().filter(|repr| repr.is_float()).count()
            > rockjumper_jit::backend::WASM_PARAMS.1
        {
            return Err("float parameters past the registers".into());
        }
        // A trap is observable where it is, nothing lifts one out of a loop but a null trap first
        // in its first block, and the field reads behind it (`opt::hoist::WasmLifts`).
        let mut graph = Graph {
            tier: rockjumper_jit::CompilationTier::Wasm,
            checks_stay: true,
            ..Graph::default()
        };
        graph.wasm = Some(WasmBody {
            floor: field::FLOOR,
            exit_pc: field::EXIT_PC,
            exit_fp: field::EXIT_FP,
            trapped: shims.trapped as u64,
            stack_overflow: trap::STACK_OVERFLOW,
            terminated: trap::TERMINATED,
            out_of_bounds: trap::OUT_OF_BOUNDS,
            entries: field::ENTRIES,
            itself: module.imported_funcs() + body,
            call: shims.call as u64,
            tables: WasmTables {
                views: field::TABLES,
                first: field::FIRST_TABLE,
                instance: field::INSTANCE,
                view_slots: view::SLOTS,
                view_len: view::LEN,
                slot_shift: slot::SHIFT,
                slot_code: slot::CODE,
                slot_key: slot::KEY,
                slot_body: slot::BODY,
                slot_context: slot::CONTEXT,
                resolve: shims.resolve as u64,
                call_indirect: shims.call_indirect as u64,
            },
            params,
            result,
            gc: WasmGc {
                objects: field::AGGREGATES,
                display: field::DISPLAY,
                refill: shims.refill as u64,
            },
            call_refs: WasmCallRefs {
                cache: field::CALL_CACHE,
                callee: cache::CALLEE,
                code: cache::CODE,
                shift: cache::SHIFT,
                function: shims.call_ref as u64,
                hashed: u64::from(*module.call_sites.last().unwrap_or(&0)) << cache::SHIFT,
                mask: cache::MASK,
            },
            inlined: Vec::new(),
            direct: rustc_hash::FxHashMap::default(),
            proven: Vec::new(),
            caught: Vec::new(),
            caught_at: field::CAUGHT,
        });
        Ok(Self {
            code,
            module,
            graph,
            base: None,
            globals: None,
            doorbell: None,
            pads: HashMap::default(),
            blocks: vec![None; code.ops.len() + 1],
            heads: heads_of(code),
            arriving: HashMap::default(),
            headers: HashMap::default(),
            current: None,
            frame: Vec::new(),
            locals: code.num_local_types.len(),
            refs: Vec::new(),
            ref_locals: code.ref_locals as usize,
            objects: None,
            body,
            call_refs: 0,
            pc: 0,
            site: 0,
            returns: None,
            // A site is above the twenty-four bits of a node's place, which a larger body fills.
            inline_budget: if code.ops.len() < 1 << 24 {
                INLINE_BUDGET
            } else {
                0
            },
            plan,
            node: 0,
            non_null: rustc_hash::FxHashSet::default(),
        })
    }

    fn run(mut self) -> Result<Graph, String> {
        // The entry block, the parameters out of their registers, the other locals zero, and then
        // the body, whose first instruction may be a loop's header.
        let entry = self.graph.block(0);
        self.current = Some(entry);
        // The parameters in the signature's order, a reference taking the next integer register as
        // the baseline passes one. Then the other locals, numbers zero and references null.
        let (mut ints, mut floats) = (0, 0);
        for &kind in &self.code.signature.params {
            let repr = repr_of(kind)?;
            let float = repr.is_float();
            let index = if float { &mut floats } else { &mut ints };
            *index += 1;
            let value = self.add(
                Op::WasmParam {
                    index: *index - 1,
                    float,
                },
                Vec::new(),
                repr,
            );
            if never_null(kind) {
                self.non_null.insert(value);
            }
            if kind.is_ref() {
                self.refs.push(value);
            } else {
                self.frame.push(value);
            }
        }
        if self.frame.len() != self.code.num_params as usize
            || self.refs.len() != self.code.ref_params as usize
        {
            return Err("parameters the locals do not begin with".into());
        }
        let mut frame = std::mem::take(&mut self.frame);
        self.zero_locals(self.code, &mut frame)?;
        self.frame = frame;
        while self.refs.len() < self.ref_locals {
            let null = self.zero(Repr::Tagged);
            self.refs.push(null);
        }
        self.read_body()?;
        Ok(self.graph)
    }

    /// Reads the body's instructions from the current block.
    fn read_body(&mut self) -> Result<(), String> {
        for pc in 0..self.code.ops.len() as u32 {
            self.pc = pc;
            self.catch_in(pc)?;
            if self.blocks[pc as usize].is_some() || self.heads.contains_key(&pc) {
                if self.current.is_some() {
                    let to = self.edge(pc, self.here());
                    self.end(End::Goto(to));
                }
                self.begin(pc)?;
            }
            if self.current.is_some() {
                self.instruction(self.code.ops[pc as usize])?;
            }
            if matches!(self.code.ops[pc as usize], W::CallRef(_)) {
                self.call_refs += 1;
            }
        }
        self.catch_in(self.code.ops.len() as u32)?;
        if self.current.is_some() {
            return Err("the body falls off its end".into());
        }
        Ok(())
    }

    /// The instruction a node stands for, the inlined callee above the low 24 bits.
    fn at(&self) -> u32 {
        self.pc | self.site << 24
    }

    /// Exchanges what the builder keeps of the body it reads with `reading`.
    fn swap(&mut self, reading: &mut Reading<'a>) {
        std::mem::swap(&mut self.code, &mut reading.code);
        std::mem::swap(&mut self.body, &mut reading.body);
        std::mem::swap(&mut self.frame, &mut reading.frame);
        std::mem::swap(&mut self.locals, &mut reading.locals);
        std::mem::swap(&mut self.refs, &mut reading.refs);
        std::mem::swap(&mut self.ref_locals, &mut reading.ref_locals);
        std::mem::swap(&mut self.blocks, &mut reading.blocks);
        std::mem::swap(&mut self.heads, &mut reading.heads);
        std::mem::swap(&mut self.call_refs, &mut reading.call_refs);
        std::mem::swap(&mut self.pc, &mut reading.pc);
        std::mem::swap(&mut self.site, &mut reading.site);
        std::mem::swap(&mut self.returns, &mut reading.returns);
        std::mem::swap(&mut self.node, &mut reading.node);
    }

    /// A direct call of a module body with code ([`WasmBody::direct`]).
    fn direct(&mut self, index: u32) {
        let Some(body) = index.checked_sub(self.module.imported_funcs()) else {
            return;
        };
        let placed = self
            .module
            .placed
            .get(body as usize)
            .map_or(0, |held| held.load(std::sync::atomic::Ordering::Relaxed));
        let code = placed & !super::tier::SETTLED;
        // Where a site is not pointed again, only at code no tier-up replaces.
        if code != 0
            && (super::tier::DIRECT_FOLLOWS || placed & super::tier::SETTLED != 0)
            && let Some(wasm) = self.graph.wasm.as_mut()
        {
            wasm.direct.insert(index, code);
        }
    }

    /// A direct call inlined where the plan says so ([`plan`]).
    ///
    /// [`plan`]: super::plan
    fn inlined(&mut self, index: u32, signature: &super::types::FuncType) -> Result<bool, String> {
        let Some(callee) = index.checked_sub(self.module.imported_funcs()) else {
            return Ok(false);
        };
        let Some(code) = self.module.codes.get(callee as usize) else {
            return Ok(false);
        };
        let inlined = self
            .graph
            .wasm
            .as_ref()
            .map_or(0, |held| held.inlined.len());
        // A callee's calls leave with their status, past the clause watching this call.
        if self.watching() || inlined >= u8::MAX as usize {
            return Ok(false);
        }
        let node = if let Some(plan) = &self.plan {
            match plan.at(self.node, self.pc).first() {
                Some(&(target, node)) if target == callee => node,
                _ => return Ok(false),
            }
        } else {
            let hot = self
                .module
                .hot
                .get(callee as usize)
                .is_some_and(|held| held.load(std::sync::atomic::Ordering::Relaxed));
            if !inlining()
                || code.ops.len() > if hot { HOT_MOST } else { INLINE_MOST }
                || code.ops.len() > self.inline_budget
                || !code.handlers.is_empty()
                || self.chain().contains(&callee)
                || !takes(code, self.module)
            {
                return Ok(false);
            }
            self.inline_budget -= code.ops.len();
            0
        };
        let (_, result) = callable(signature)?;
        let args = self.arguments(signature)?;
        if let Some(value) = self.write_out(callee, code, args, node)? {
            self.answer(value, result);
            self.typed_answer(signature);
        }
        Ok(true)
    }

    /// Writes a callee out where its call is, its parameters the arguments.
    fn write_out(
        &mut self,
        callee: u32,
        code: &'a Code,
        args: Vec<NodeId>,
        node: u32,
    ) -> Result<Option<NodeId>, String> {
        let (_, result) = callable(&code.signature)?;
        let mut args = args.into_iter();
        let call = self.at();
        let wasm = self.graph.wasm.as_mut().expect("built for a body");
        wasm.inlined.push(WasmInline {
            body: callee,
            call,
            parent: self.site,
        });
        let site = wasm.inlined.len() as u32;
        // The callee's frame, its parameters the arguments, its other locals zero or null.
        let (mut frame, mut refs) = (Vec::new(), Vec::new());
        for &kind in &code.signature.params {
            let value = args.next().ok_or("arguments")?;
            if kind.is_ref() {
                refs.push(value);
            } else {
                frame.push(value);
            }
        }
        self.zero_locals(code, &mut frame)?;
        while refs.len() < code.ref_locals as usize {
            refs.push(self.zero(Repr::Tagged));
        }
        let mut reading = Reading {
            code,
            body: callee,
            frame,
            locals: code.num_local_types.len(),
            refs,
            ref_locals: code.ref_locals as usize,
            blocks: vec![None; code.ops.len() + 1],
            heads: heads_of(code),
            call_refs: 0,
            pc: 0,
            site,
            returns: Some((None, Vec::new())),
            node,
        };
        self.swap(&mut reading);
        let read = self.read_body();
        self.swap(&mut reading);
        read?;
        // A callee that never returns leaves nothing after the call reached, and no block for it.
        let (Some(block), returned) = reading.returns.take().expect("set above") else {
            self.current = None;
            return Ok(None);
        };
        let first = returned[0].1;
        self.current = Some(block);
        if result == Repr::None {
            return Ok(None);
        }
        if returned.iter().all(|&(_, value)| value == first) {
            return Ok(Some(first));
        }
        let phi = self.graph.add(
            Op::Phi,
            returned.iter().map(|&(_, value)| value).collect(),
            result,
            type_of(result),
            self.at(),
        );
        self.graph.at_mut(block).phis.push(phi);
        Ok(Some(phi))
    }

    /// A `call_indirect` whose targets the plan inlines.
    #[expect(
        clippy::too_many_arguments,
        reason = "the call's table, type, words and arguments beside the targets and the slot's element"
    )]
    fn speculated(
        &mut self,
        targets: &[(u32, u32)],
        table: u32,
        canonical: u32,
        words: u32,
        result: Repr,
        args: Vec<NodeId>,
        element: NodeId,
    ) -> Result<(), String> {
        let join = self.graph.block(self.at());
        let mut arrived = Vec::new();
        // The slot's body asked once, each target compared with it, the view, the bounds and the
        // slot read again for every target were most of a polymorphic site's tests.
        let body = self.add(
            Op::WasmSlotBody { table, canonical },
            vec![element],
            Repr::Int32,
        );
        for &(target, node) in targets {
            let code = self.module.codes.get(target as usize).ok_or("a target")?;
            let wanted = self.add(Op::Int32Constant(target as i32), Vec::new(), Repr::Int32);
            let test = self.add(Op::Int32Equal, vec![body, wanted], Repr::Bool);
            let from = self.current.ok_or("a call in no block")?;
            let (then_to, else_to) = (self.graph.block(self.at()), self.graph.block(self.at()));
            self.graph.at_mut(then_to).predecessors.push(from);
            self.graph.at_mut(else_to).predecessors.push(from);
            self.end(End::Branch {
                condition: test,
                then_to,
                else_to,
            });
            self.current = Some(then_to);
            let value = self.write_out(target, code, args.clone(), node)?;
            if let Some(after) = self.current {
                self.end(End::Goto(join));
                self.graph.at_mut(join).predecessors.push(after);
                arrived.push(value);
            }
            self.current = Some(else_to);
        }
        let mut inputs = args;
        inputs.push(element);
        let answer = self.add(
            Op::WasmCallIndirect {
                table,
                canonical,
                words,
            },
            inputs,
            result,
        );
        let from = self.current.ok_or("a call in no block")?;
        self.end(End::Goto(join));
        self.graph.at_mut(join).predecessors.push(from);
        arrived.push(Some(answer));
        self.current = Some(join);
        if result != Repr::None {
            let values = arrived
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or("a way with no result")?;
            let phi = self
                .graph
                .add(Op::Phi, values, result, type_of(result), self.at());
            self.graph.at_mut(join).phis.push(phi);
            self.answer(phi, result);
        }
        Ok(())
    }

    /// The locals past the parameters, zero.
    fn zero_locals(&mut self, code: &Code, frame: &mut Vec<NodeId>) -> Result<(), String> {
        while frame.len() < code.num_local_types.len() {
            let repr = local_repr(code.num_local_types[frame.len()])?;
            let value = self.zero(repr);
            frame.push(value);
            if repr == Repr::V128 {
                frame.push(value);
            }
        }
        Ok(())
    }

    /// The bodies the instruction being read is inside.
    fn chain(&self) -> Vec<u32> {
        let wasm = self.graph.wasm.as_ref().expect("built for a body");
        let mut bodies = vec![self.body, wasm.itself - self.module.imported_funcs()];
        let mut site = self.site;
        while site != 0 {
            let held = wasm.inlined[site as usize - 1];
            bodies.push(held.body);
            site = held.parent;
        }
        bodies
    }

    fn add(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr) -> NodeId {
        let node = self.graph.add(op, inputs, repr, type_of(repr), self.at());
        let block = self.current.expect("a node in a block");
        self.graph.at_mut(block).nodes.push(node);
        node
    }

    /// A node in the entry block, for what does not change while the body runs.
    fn in_entry(&mut self, op: Op, inputs: Vec<NodeId>) -> NodeId {
        let node = self.graph.add(op, inputs, Repr::Address, Type::Any, 0);
        self.graph.at_mut(BlockId(0)).nodes.push(node);
        node
    }

    /// A word of the context, read in the entry block once.
    fn context(&mut self, held: fn(&mut Self) -> &mut Option<NodeId>, offset: i32) -> NodeId {
        if let Some(node) = *held(self) {
            return node;
        }
        let node = self.in_entry(Op::WasmContext { offset }, Vec::new());
        *held(self) = Some(node);
        node
    }

    /// The guarded memory's base, which never moves.
    fn base(&mut self) -> Result<NodeId, String> {
        if let Some(base) = self.base {
            return Ok(base);
        }
        if !super::guard::enabled() || self.module.memory_is_wide(0) != Some(false) {
            return Err("a memory that is not guarded".into());
        }
        let base = self.in_entry(
            Op::WasmContext {
                offset: field::MEMORY_BASE,
            },
            Vec::new(),
        );
        self.base = Some(base);
        Ok(base)
    }

    /// A global's cell, and what it holds.
    fn cell(&mut self, index: u32) -> Result<(NodeId, WasmAccess, Repr), String> {
        let (access, repr) = match self.module.global_type(index).ok_or("a global")? {
            ValType::I32 => (WasmAccess::Word, Repr::Int32),
            ValType::I64 => (WasmAccess::Long, Repr::Int64),
            ValType::F32 => (WasmAccess::Single, Repr::Float32),
            ValType::F64 => (WasmAccess::Double, Repr::Float64),
            other => return Err(format!("a global of {other:?}")),
        };
        Ok((self.cell_at(index), access, repr))
    }

    /// A global's cell, read where used, shared and hoisted by later passes.
    fn cell_at(&mut self, index: u32) -> NodeId {
        let globals = self.context(|this| &mut this.globals, field::GLOBALS);
        self.add(
            Op::WasmWord {
                offset: 8 * index as i32,
            },
            vec![globals],
            Repr::Address,
        )
    }

    /// A trap where `test` holds.
    fn trap_if(&mut self, status: u32, test: NodeId) {
        self.add(Op::TrapIf { status }, vec![test], Repr::None);
    }

    /// The traps of a trapping truncation.
    fn trap_unrepresentable(&mut self, value: NodeId, signed: bool, wide: bool, single: bool) {
        let double = if single {
            self.add(
                Op::WasmConvert(ConvertOp::F64FromF32),
                vec![value],
                Repr::Float64,
            )
        } else {
            value
        };
        let (low, high, closed) = match (signed, wide) {
            (true, false) => (-2_147_483_649.0, 2_147_483_648.0, false),
            (false, false) => (-1.0, 4_294_967_296.0, false),
            (true, true) => (
                -9_223_372_036_854_775_808.0,
                9_223_372_036_854_775_808.0,
                true,
            ),
            (false, true) => (-1.0, 18_446_744_073_709_551_616.0, false),
        };
        let low = self.add(Op::Float64Constant(low), Vec::new(), Repr::Float64);
        let above = self.add(
            if closed {
                Op::Float64LessThanOrEqual
            } else {
                Op::Float64LessThan
            },
            vec![low, double],
            Repr::Bool,
        );
        let under = self.add(Op::BoolNot, vec![above], Repr::Bool);
        self.trap_if(trap::INVALID_CONVERSION, under);
        let high = self.add(Op::Float64Constant(high), Vec::new(), Repr::Float64);
        let below = self.add(Op::Float64LessThan, vec![double, high], Repr::Bool);
        let over = self.add(Op::BoolNot, vec![below], Repr::Bool);
        self.trap_if(trap::INVALID_CONVERSION, over);
    }

    /// `select`, a diamond and the phi where it meets.
    fn select(&mut self, value: NodeId, first: NodeId, second: NodeId) -> NodeId {
        let (test, holds) = self.condition(value);
        let (then_value, else_value) = if holds {
            (first, second)
        } else {
            (second, first)
        };
        // An integer's is a `csel`, both values are made already, and a branch on the data,
        // as `fa[i] < fb[i] ? x : y`, is one the predictor misses.
        let repr = self.graph.node(first).repr;
        if matches!(repr, Repr::Int32 | Repr::Int64) {
            return self.add(Op::Select, vec![test, then_value, else_value], repr);
        }
        let from = self.current.expect("a block");
        let (then_to, else_to, join) = (
            self.graph.block(self.at()),
            self.graph.block(self.at()),
            self.graph.block(self.at()),
        );
        self.graph.at_mut(then_to).predecessors.push(from);
        self.graph.at_mut(else_to).predecessors.push(from);
        self.end(End::Branch {
            condition: test,
            then_to,
            else_to,
        });
        for side in [then_to, else_to] {
            self.graph.at_mut(side).end = End::Goto(join);
            self.graph.at_mut(join).predecessors.push(side);
        }
        let repr = self.graph.node(first).repr;
        let phi = self.graph.add(
            Op::Phi,
            vec![then_value, else_value],
            repr,
            type_of(repr),
            self.at(),
        );
        self.graph.at_mut(join).phis.push(phi);
        self.current = Some(join);
        phi
    }

    /// A vector off the stack, two slots, the same node in both.
    fn pop_v(&mut self) -> Result<NodeId, String> {
        let value = self.pop()?;
        self.pop()?;
        Ok(value)
    }

    fn push_v(&mut self, value: NodeId) {
        self.frame.push(value);
        self.frame.push(value);
    }

    /// A constant or a mask in [`Graph::vectors`], once.
    fn vector(&mut self, bits: u128) -> u32 {
        if let Some(at) = self.graph.vectors.iter().position(|&held| held == bits) {
            at as u32
        } else {
            self.graph.vectors.push(bits);
            (self.graph.vectors.len() - 1) as u32
        }
    }

    /// A rotation of 64-bit lanes by constant counts summing to 64.
    fn rotation(
        &self,
        op: rockjumper_jit::vector::VBin,
        first: NodeId,
        second: NodeId,
    ) -> Option<(u8, Vec<NodeId>)> {
        if op != rockjumper_jit::vector::VBin::Or {
            return None;
        }
        let shift = |node: NodeId| match self.graph.node(node).op {
            Op::WasmVector(VectorOp::ShiftBy {
                size: 3,
                arithmetic: false,
                right,
                count,
            }) if count != 0 => Some((right, count, self.graph.node(node).inputs[0])),
            _ => None,
        };
        let ((left, up, of), (right, down, from)) = (shift(first)?, shift(second)?);
        if left == right || of != from || u32::from(up) + u32::from(down) != 64 {
            return None;
        }
        let count = if right { down } else { up };
        Some(match self.graph.node(of).op {
            Op::WasmVector(VectorOp::Bin(rockjumper_jit::vector::VBin::Xor, _)) => {
                (count, self.graph.node(of).inputs.clone())
            }
            _ => (count, vec![of]),
        })
    }

    /// A vector instruction without an immediate ([`emit::shape`]).
    ///
    /// [`emit::shape`]: super::emit::shape
    fn simd(&mut self, code: u16) -> Result<(), String> {
        let shape = super::emit::shape(code);
        match shape {
            Some(Shape::Bin(op, size)) => {
                let second = self.pop_v()?;
                let first = self.pop_v()?;
                let node = match self.rotation(op, first, second) {
                    Some((count, inputs)) => self.add(
                        Op::WasmVector(VectorOp::RotateRight {
                            count,
                            xor: inputs.len() == 2,
                        }),
                        inputs,
                        Repr::V128,
                    ),
                    None => self.add(
                        Op::WasmVector(VectorOp::Bin(op, size as u8)),
                        vec![first, second],
                        Repr::V128,
                    ),
                };
                self.push_v(node);
            }
            Some(Shape::Un(op, size)) => {
                let value = self.pop_v()?;
                let node = self.add(
                    Op::WasmVector(VectorOp::Un(op, size as u8)),
                    vec![value],
                    Repr::V128,
                );
                self.push_v(node);
            }
            // By a constant count, one instruction with it.
            Some(Shape::Shift {
                size,
                arithmetic,
                right,
            }) => {
                let count = self.pop()?;
                let vector = self.pop_v()?;
                let size = size as u8;
                let op = match self.graph.node(count).op {
                    Op::Int32Constant(k) => VectorOp::ShiftBy {
                        size,
                        arithmetic,
                        right,
                        count: (k as u32 & ((8 << size) - 1)) as u8,
                    },
                    _ => VectorOp::Shift {
                        size,
                        arithmetic,
                        right,
                    },
                };
                let inputs = if matches!(op, VectorOp::Shift { .. }) {
                    vec![vector, count]
                } else {
                    vec![vector]
                };
                let node = self.add(Op::WasmVector(op), inputs, Repr::V128);
                self.push_v(node);
            }
            None if (15..=18).contains(&code) => {
                let value = self.pop()?;
                let node = self.add(
                    Op::WasmVector(VectorOp::Splat((code - 15) as u8)),
                    vec![value],
                    Repr::V128,
                );
                self.push_v(node);
            }
            // `f32x4.splat`, `f64x2.splat`.
            None if code == 19 || code == 20 => {
                let value = self.pop()?;
                let node = self.add(
                    Op::WasmVector(VectorOp::FloatSplat((code - 17) as u8)),
                    vec![value],
                    Repr::V128,
                );
                self.push_v(node);
            }
            None if code == 82 => {
                let mask = self.pop_v()?;
                let second = self.pop_v()?;
                let first = self.pop_v()?;
                let node = self.add(
                    Op::WasmVector(VectorOp::BitSelect),
                    vec![first, second, mask],
                    Repr::V128,
                );
                self.push_v(node);
            }
            None if matches!(code, 83 | 99 | 131 | 163 | 195 | 100 | 132 | 164 | 196) => {
                let op = match code {
                    83 => VectorOp::AnyTrue,
                    99 | 131 | 163 | 195 => VectorOp::AllTrue(((code - 99) / 32) as u8),
                    _ => VectorOp::Bitmask(((code - 100) / 32) as u8),
                };
                let value = self.pop_v()?;
                self.push(Op::WasmVector(op), vec![value], Repr::Int32);
            }
            None => return Err(format!("Simd({code})")),
        }
        Ok(())
    }

    /// A memory operand's offset, where the access is to the first memory.
    fn offset(&self, arg: u32) -> Result<u32, String> {
        let held = self.code.memargs[arg as usize];
        if held.memory != 0 {
            return Err("a memory other than the first".into());
        }
        u32::try_from(held.offset)
            .map_err(|error| format!("an offset past four gigabytes ({error})"))
    }

    fn zero(&mut self, repr: Repr) -> NodeId {
        match repr {
            Repr::Float64 => self.add(Op::Float64Constant(0.0), Vec::new(), repr),
            Repr::Int64 => self.add(Op::Int64Constant(0), Vec::new(), repr),
            Repr::Float32 => self.add(Op::Float32Constant(0.0), Vec::new(), repr),
            Repr::Tagged => self.add(Op::Constant(rockjumper_jit::layout::NULL), Vec::new(), repr),
            Repr::V128 => {
                let at = self.vector(0);
                self.add(Op::V128Constant(at), Vec::new(), repr)
            }
            _ => self.add(Op::Int32Constant(0), Vec::new(), Repr::Int32),
        }
    }

    fn pop(&mut self) -> Result<NodeId, String> {
        if self.frame.len() <= self.locals {
            return Err("an operand the stack does not have".into());
        }
        Ok(self.frame.pop().expect("checked"))
    }

    fn push(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr) {
        let node = self.add(op, inputs, repr);
        self.frame.push(node);
    }

    /// A binary operator's two operands, the second on top.
    fn two(&mut self) -> Result<(NodeId, NodeId), String> {
        let second = self.pop()?;
        Ok((self.pop()?, second))
    }

    /// A comparison's answer as the `i32` WebAssembly has it, zero or one.
    fn push_bool(&mut self, op: Op, inputs: Vec<NodeId>, negate: bool) {
        let mut test = self.add(op, inputs, Repr::Bool);
        if negate {
            test = self.add(Op::BoolNot, vec![test], Repr::Bool);
        }
        self.push(Op::BoolToInt32, vec![test], Repr::Int32);
    }

    /// What a condition operand tests, and whether it holds where the test does.
    fn condition(&mut self, value: NodeId) -> (NodeId, bool) {
        let node = self.graph.node(value);
        if matches!(node.op, Op::BoolToInt32) {
            return (node.inputs[0], true);
        }
        let zero = self.zero(Repr::Int32);
        (
            self.add(Op::Int32Equal, vec![value, zero], Repr::Bool),
            false,
        )
    }

    fn block_at(&mut self, pc: u32) -> BlockId {
        if let Some(block) = self.blocks[pc as usize] {
            return block;
        }
        let block = self.graph.block(pc);
        self.blocks[pc as usize] = Some(block);
        block
    }

    /// Both frames as they are.
    fn here(&self) -> (Vec<NodeId>, Vec<NodeId>) {
        (self.frame.clone(), self.refs.clone())
    }

    /// An edge from the current block to the instruction `pc`, carrying both frames.
    fn edge(&mut self, pc: u32, frames: (Vec<NodeId>, Vec<NodeId>)) -> BlockId {
        let to = self.block_at(pc);
        self.edge_to(to, frames);
        to
    }

    fn edge_to(&mut self, to: BlockId, frames: (Vec<NodeId>, Vec<NodeId>)) {
        let from = self.current.expect("an edge from a block");
        self.graph.at_mut(to).predecessors.push(from);
        match self.headers.get(&to) {
            // A way round, the header's phis take its values.
            Some((numbers, references)) => {
                for (phi, value) in numbers
                    .iter()
                    .chain(references)
                    .copied()
                    .zip(frames.0.into_iter().chain(frames.1))
                {
                    self.graph.node_mut(phi).inputs.push(value);
                }
            }
            None => self.arriving.entry(to).or_default().push(frames),
        }
    }

    fn end(&mut self, end: End) {
        let block = self.current.take().expect("a block to end");
        self.graph.at_mut(block).end = end;
    }

    /// Begins the block at `pc`, meeting the frames arriving there.
    fn begin(&mut self, pc: u32) -> Result<(), String> {
        let block = self.block_at(pc);
        let arriving = self.arriving.remove(&block).unwrap_or_default();
        if arriving.is_empty() {
            // Reached by nothing, the code after an unconditional branch, up to the next label.
            return Ok(());
        }
        let header = self.heads.contains_key(&pc);
        let numbers: Vec<&Vec<NodeId>> = arriving.iter().map(|(numbers, _)| numbers).collect();
        let references: Vec<&Vec<NodeId>> =
            arriving.iter().map(|(_, references)| references).collect();
        let (frame, number_phis) = self.meet(block, pc, header, &numbers)?;
        let (refs, reference_phis) = self.meet(block, pc, header, &references)?;
        if header {
            self.headers.insert(block, (number_phis, reference_phis));
        }
        self.frame = frame;
        self.refs = refs;
        self.current = Some(block);
        if self.heads.get(&pc) == Some(&false) {
            self.hear_doorbell();
        }
        Ok(())
    }

    /// A plain jump to `target`, asking the doorbell where it is a loop's way round.
    fn round(&mut self, target: u32) {
        if target <= self.pc && self.heads.get(&target) == Some(&true) {
            self.hear_doorbell();
        }
    }

    /// The doorbell, asked every loop turn, in the header or at the plain jump ([`heads_of`]).
    fn hear_doorbell(&mut self) {
        let doorbell = self.context(|this| &mut this.doorbell, field::INTERRUPT);
        let rung = self.add(
            Op::WasmLoad {
                access: WasmAccess::Word,
                offset: 0,
            },
            vec![doorbell],
            Repr::Int32,
        );
        let zero = self.zero(Repr::Int32);
        let quiet = self.add(Op::Int32Equal, vec![rung, zero], Repr::Bool);
        let ringing = self.add(Op::BoolNot, vec![quiet], Repr::Bool);
        self.trap_if(trap::TERMINATED, ringing);
    }

    /// What a block's ways in bring of one frame, met, a phi where they differ.
    fn meet(
        &mut self,
        block: BlockId,
        pc: u32,
        header: bool,
        arriving: &[&Vec<NodeId>],
    ) -> Result<(Vec<NodeId>, Vec<NodeId>), String> {
        let width = arriving[0].len();
        if arriving.iter().any(|frame| frame.len() != width) {
            return Err(format!("ways into {pc} with different stacks"));
        }
        let mut frame = Vec::with_capacity(width);
        let mut phis = Vec::new();
        for position in 0..width {
            let value = arriving[0][position];
            if !header && arriving.iter().all(|frame| frame[position] == value) {
                frame.push(value);
                continue;
            }
            let repr = self.graph.node(value).repr;
            let inputs = arriving.iter().map(|frame| frame[position]).collect();
            let phi = self.graph.add(Op::Phi, inputs, repr, type_of(repr), pc);
            self.graph.at_mut(block).phis.push(phi);
            phis.push(phi);
            frame.push(phi);
        }
        Ok((frame, phis))
    }

    /// The frames a branch brings to a label, as its jump record says.
    fn carried(&self, jump: &super::instr::Jump) -> (Vec<NodeId>, Vec<NodeId>) {
        let keep = |frame: &[NodeId], locals: usize, height: u32, arity: u16| {
            let mut kept = frame[..locals + height as usize].to_vec();
            kept.extend_from_slice(&frame[frame.len() - arity as usize..]);
            kept
        };
        (
            keep(&self.frame, self.locals, jump.num_height, jump.num_arity),
            keep(&self.refs, self.ref_locals, jump.ref_height, jump.ref_arity),
        )
    }

    /// A branch to `target` where `taken` holds, and on otherwise.
    fn branch(
        &mut self,
        value: NodeId,
        taken: bool,
        target: u32,
        there: (Vec<NodeId>, Vec<NodeId>),
    ) {
        let (test, holds) = self.condition(value);
        let next = self.pc + 1;
        // A conditional way round goes through a block of its own, as the JavaScript builder's
        // does.
        let away = if target <= self.pc {
            let from = self.current.expect("a block");
            let round = self.graph.block(self.at());
            self.graph.at_mut(round).predecessors.push(from);
            self.current = Some(round);
            let header = self.edge(target, there);
            self.end(End::Goto(header));
            self.current = Some(from);
            round
        } else {
            self.edge(target, there)
        };
        let on = self.edge(next, self.here());
        let (then_to, else_to) = if taken == holds {
            (away, on)
        } else {
            (on, away)
        };
        self.end(End::Branch {
            condition: test,
            then_to,
            else_to,
        });
    }

    /// Leaves with status zero and the result, or goes to an inlined callee's returns.
    fn leave(&mut self) -> Result<(), String> {
        let value = match self.code.signature.results.first() {
            Some(kind) if kind.is_ref() => self.pop_ref()?,
            Some(_) => self.pop()?,
            None => self.zero(Repr::Int32),
        };
        if self.returns.is_some() {
            let at = self.at();
            let (to, returned) = self.returns.as_mut().expect("asked");
            // Where the returns go, made at the first, a callee that never returns has none.
            let to = *to.get_or_insert_with(|| self.graph.block(at));
            let from = self.current.expect("a return from a block");
            returned.push((from, value));
            self.graph.at_mut(to).predecessors.push(from);
            self.end(End::Goto(to));
            return Ok(());
        }
        self.end(End::Return(value));
        Ok(())
    }

    fn instruction(&mut self, op: W) -> Result<(), String> {
        use Op::{
            BoolNot, BoolToInt32, Float32Constant, Float64Abs, Float64Add, Float64Ceil,
            Float64Constant, Float64Div, Float64Equal, Float64Floor, Float64LessThan,
            Float64LessThanOrEqual, Float64Max, Float64Min, Float64Mul, Float64Sqrt, Float64Sub,
            Float64Trunc, Int32AddWrapped, Int32And, Int32Below, Int32Constant, Int32Equal,
            Int32LessThan, Int32MulWrapped, Int32Or, Int32Shl, Int32Shr, Int32ShrLogical,
            Int32SubWrapped, Int32ToFloat64, Int32Xor, Int64Constant, SameBits, TrapIf,
            Uint32ToFloat64, V128Constant, WasmBarrier, WasmCall, WasmCallIndirect, WasmCallRef,
            WasmCompare, WasmConvert, WasmFloat, WasmFloatCompare, WasmGc, WasmInt, WasmLoad,
            WasmShim, WasmStore, WasmVector, WasmWord,
        };
        let (int, long, single, float) = (Repr::Int32, Repr::Int64, Repr::Float32, Repr::Float64);
        match op {
            W::Unreachable => {
                // Traps where zero is zero. What follows is reached by nothing.
                let zero = self.zero(int);
                let always = self.add(Int32Equal, vec![zero, zero], Repr::Bool);
                self.add(
                    TrapIf {
                        status: trap::UNREACHABLE,
                    },
                    vec![always],
                    Repr::None,
                );
                self.reached_by_nothing();
            }
            // The engine makes the exception, or takes the one handed over, and answers as a failed
            // call does, a clause here takes it, or the body leaves with it.
            W::Throw(tag) => {
                let params = self.module.tag_params(tag).ok_or("a tag")?;
                let (mut numbers, mut references) = (Vec::new(), Vec::new());
                for kind in params.iter().rev() {
                    if kind.is_ref() {
                        references.push(self.pop_ref()?);
                    } else {
                        numbers.push(self.pop()?);
                    }
                }
                let refs = references.len() as u16;
                let inputs = references
                    .into_iter()
                    .rev()
                    .chain(numbers.into_iter().rev())
                    .collect();
                self.throw(inputs, refs)?;
            }
            W::ThrowRef => {
                let thrown = self.pop_ref()?;
                self.throw(vec![thrown], 1)?;
            }
            W::Rethrow(at) => {
                let thrown = *self
                    .refs
                    .get(self.ref_locals + at as usize)
                    .ok_or("the exception a rethrow names")?;
                self.throw(vec![thrown], 1)?;
            }
            W::Br(target) => {
                self.round(target);
                let to = self.edge(target, self.here());
                self.end(End::Goto(to));
            }
            W::BrCopy(index) => {
                let jump = self.code.jumps[index as usize];
                self.round(jump.pc);
                let to = self.edge(jump.pc, self.carried(&jump));
                self.end(End::Goto(to));
            }
            W::BrIf(target) | W::BrIfNot(target) => {
                let value = self.pop()?;
                // To the next instruction either way, nothing to decide.
                if target != self.pc + 1 {
                    self.branch(value, matches!(op, W::BrIf(_)), target, self.here());
                }
            }
            W::BrIfCopy(index) => {
                let jump = self.code.jumps[index as usize];
                let value = self.pop()?;
                if jump.pc == self.pc + 1 {
                    return Err("a branch with a copy to the next instruction".into());
                }
                let there = self.carried(&jump);
                self.branch(value, true, jump.pc, there);
            }
            W::BrTable { base, count } => {
                let value = self.pop()?;
                // A block for every target the table names, cases sharing a target sharing it.
                let from = self.current.expect("a block");
                let mut way_of: rustc_hash::FxHashMap<u32, BlockId> =
                    rustc_hash::FxHashMap::default();
                let mut ways: Vec<(BlockId, super::instr::Jump)> = Vec::new();
                let chosen: Vec<BlockId> = (0..=count)
                    .map(|k| {
                        let target = self.code.targets[(base + k) as usize];
                        *way_of.entry(target).or_insert_with(|| {
                            let way = self.graph.block(self.at());
                            self.graph.at_mut(way).predecessors.push(from);
                            ways.push((way, self.code.jumps[target as usize]));
                            way
                        })
                    })
                    .collect();
                let (default, cases) = chosen.split_last().expect("a default");
                self.end(End::Switch {
                    value,
                    base: 0,
                    cases: cases.into(),
                    default: *default,
                });
                for (way, jump) in &ways {
                    let there = self.carried(jump);
                    self.current = Some(*way);
                    let to = self.edge(jump.pc, there);
                    self.end(End::Goto(to));
                }
            }
            W::Return => self.leave()?,
            W::Drop => {
                self.pop()?;
            }
            W::Select => {
                let value = self.pop()?;
                let (first, second) = self.two()?;
                let phi = self.select(value, first, second);
                self.frame.push(phi);
            }
            W::SelectV128 => {
                let value = self.pop()?;
                let second = self.pop_v()?;
                let first = self.pop_v()?;
                let phi = self.select(value, first, second);
                self.push_v(phi);
            }
            W::DropV128 => {
                self.pop_v()?;
            }
            W::LocalGetV128(slot) => {
                let value = self.frame[slot as usize];
                self.push_v(value);
            }
            W::LocalSetV128(slot) | W::LocalTeeV128(slot) => {
                let value = self.pop_v()?;
                if matches!(op, W::LocalTeeV128(_)) {
                    self.push_v(value);
                }
                self.frame[slot as usize] = value;
                self.frame[slot as usize + 1] = value;
            }
            W::ConstV128(index) => {
                let at = self.vector(self.code.vectors[index as usize]);
                let node = self.add(V128Constant(at), Vec::new(), Repr::V128);
                self.push_v(node);
            }
            W::SimdShuffle(index) => {
                let second = self.pop_v()?;
                let first = self.pop_v()?;
                let at = self.vector(u128::from_le_bytes(self.code.shuffles[index as usize]));
                let node = self.add(
                    WasmVector(VectorOp::Shuffle(at)),
                    vec![first, second],
                    Repr::V128,
                );
                self.push_v(node);
            }
            W::Simd(code) => self.simd(code)?,
            // `replace_lane`, the value on top, the vector under it.
            W::SimdLane(code @ (23 | 26 | 28 | 30 | 32 | 34), lane) => {
                let (size, float) = match code {
                    23 => (0, false),
                    26 => (1, false),
                    28 => (2, false),
                    30 => (3, false),
                    32 => (2, true),
                    _ => (3, true),
                };
                let value = self.pop()?;
                let vector = self.pop_v()?;
                let node = self.add(
                    WasmVector(VectorOp::Replace { size, lane, float }),
                    vec![vector, value],
                    Repr::V128,
                );
                self.push_v(node);
            }
            W::SimdLane(code @ (31 | 33), lane) => {
                let vector = self.pop_v()?;
                let (size, repr) = if code == 31 { (2, single) } else { (3, float) };
                self.push(
                    WasmVector(VectorOp::FloatExtract { size, lane }),
                    vec![vector],
                    repr,
                );
            }
            W::SimdLane(code, lane) => {
                let (size, signed, repr) = match code {
                    21 => (0, true, int),
                    22 => (0, false, int),
                    24 => (1, true, int),
                    25 => (1, false, int),
                    27 => (2, false, int),
                    29 => (3, false, long),
                    _ => return Err(format!("{op:?}")),
                };
                let vector = self.pop_v()?;
                self.push(
                    WasmVector(VectorOp::Extract { size, signed, lane }),
                    vec![vector],
                    repr,
                );
            }
            W::SimdMem(code, arg) => {
                let offset = self.offset(arg)?;
                match code {
                    0 | 92 | 93 => {
                        let access = match code {
                            0 => WasmAccess::Vector,
                            92 => WasmAccess::VectorLow32,
                            _ => WasmAccess::VectorLow64,
                        };
                        let index = self.pop()?;
                        let base = self.base()?;
                        let node =
                            self.add(WasmLoad { access, offset }, vec![base, index], Repr::V128);
                        self.push_v(node);
                    }
                    11 => {
                        let value = self.pop_v()?;
                        let index = self.pop()?;
                        let base = self.base()?;
                        self.add(
                            WasmStore {
                                access: WasmAccess::Vector,
                                offset,
                            },
                            vec![base, index, value],
                            Repr::None,
                        );
                    }
                    // `v128.loadNxM_s/_u`, eight bytes, each lane widened.
                    1..=6 => {
                        let (size, unsigned) = (((code - 1) / 2) as u8, code % 2 == 0);
                        let index = self.pop()?;
                        let base = self.base()?;
                        let low = self.add(
                            WasmLoad {
                                access: WasmAccess::VectorLow64,
                                offset,
                            },
                            vec![base, index],
                            Repr::V128,
                        );
                        let widen = if unsigned {
                            VUn::ExtendLowU
                        } else {
                            VUn::ExtendLowS
                        };
                        let node =
                            self.add(WasmVector(VectorOp::Un(widen, size)), vec![low], Repr::V128);
                        self.push_v(node);
                    }
                    // `v128.loadN_splat`, the integer, in every lane.
                    7..=10 => {
                        let size = (code - 7) as u8;
                        let (access, repr) = [
                            (WasmAccess::Byte, int),
                            (WasmAccess::Half, int),
                            (WasmAccess::Word, int),
                            (WasmAccess::Long, long),
                        ][size as usize];
                        let index = self.pop()?;
                        let base = self.base()?;
                        let value = self.add(WasmLoad { access, offset }, vec![base, index], repr);
                        let node =
                            self.add(WasmVector(VectorOp::Splat(size)), vec![value], Repr::V128);
                        self.push_v(node);
                    }
                    _ => return Err(format!("{op:?}")),
                }
            }
            // `v128.storeN_lane`, the lane, as the integer it is, stored.
            W::SimdMemLane(code @ 88..=91, at) => {
                let (arg, lane) = self.code.lanes[at as usize];
                let offset = self.offset(arg)?;
                let size = (code - 88) as u8;
                let (access, repr) = [
                    (WasmAccess::Byte, int),
                    (WasmAccess::Half, int),
                    (WasmAccess::Word, int),
                    (WasmAccess::Long, long),
                ][size as usize];
                let vector = self.pop_v()?;
                let index = self.pop()?;
                let base = self.base()?;
                let value = self.add(
                    WasmVector(VectorOp::Extract {
                        size,
                        signed: false,
                        lane,
                    }),
                    vec![vector],
                    repr,
                );
                self.add(
                    WasmStore { access, offset },
                    vec![base, index, value],
                    Repr::None,
                );
            }
            W::CallIndirect(pair) => {
                let both = self.code.pairs[pair as usize];
                let (kind, table) = (both.first, both.second);
                if self.module.table_is_wide(table) != Some(false) {
                    return Err("a 64-bit table".into());
                }
                let canonical = *self.module.canonical.get(kind as usize).ok_or("a type")?;
                let signature = self.module.signature_of_type(kind).ok_or("a type")?;
                let (params, result) = callable(signature)?;
                let element = self.pop()?;
                let mut args = self.arguments(signature)?;
                let inlined = self
                    .graph
                    .wasm
                    .as_ref()
                    .map_or(0, |held| held.inlined.len());
                let targets = match &self.plan {
                    Some(plan)
                        if !self.watching()
                            && u8::try_from(inlined + feedback::TARGETS as usize).is_ok() =>
                    {
                        plan.at(self.node, self.pc).to_vec()
                    }
                    _ => Vec::new(),
                };
                if !targets.is_empty() {
                    self.speculated(
                        &targets,
                        table,
                        canonical,
                        params as u32,
                        result,
                        args,
                        element,
                    )?;
                    self.typed_answer(signature);
                    return Ok(());
                }
                args.push(element);
                let answer = self.add(
                    WasmCallIndirect {
                        table,
                        canonical,
                        words: params as u32,
                    },
                    args,
                    result,
                );
                self.answer(answer, result);
                self.typed_answer(signature);
                self.watch(answer)?;
            }
            W::MemorySize(0) | W::MemoryGrow(0) | W::MemoryFill(0) | W::MemoryCopy(_) => {
                // Asked so that a memory the tier cannot take is refused here as everywhere.
                self.base()?;
                if let W::MemoryCopy(pair) = op
                    && (self.code.pairs[pair as usize].first != 0
                        || self.code.pairs[pair as usize].second != 0)
                {
                    return Err("a memory other than the first".into());
                }
                let shims = super::tier::shims();
                let (function, operands, result, checked) = match op {
                    W::MemorySize(_) => (shims.memory_size, 0, int, false),
                    W::MemoryGrow(_) => (shims.memory_grow, 1, int, false),
                    W::MemoryFill(_) => (shims.memory_fill, 3, Repr::None, true),
                    _ => (shims.memory_copy, 3, Repr::None, true),
                };
                let at = self
                    .frame
                    .len()
                    .checked_sub(operands)
                    .filter(|&at| at >= self.locals)
                    .ok_or("operands")?;
                let operands = self.frame.split_off(at);
                let answer = self.add(
                    WasmShim {
                        function: function as u64,
                        checked,
                    },
                    operands,
                    result,
                );
                if result != Repr::None {
                    self.frame.push(answer);
                }
            }
            W::CallRef(kind) => {
                let signature = self.module.signature_of_type(kind).ok_or("a type")?;
                let (params, result) = callable(signature)?;
                let callee = self.pop_ref()?;
                let mut args = self.arguments(signature)?;
                let site = self
                    .module
                    .call_sites
                    .get(self.body as usize)
                    .copied()
                    .ok_or("a body's sites")?
                    + self.call_refs;
                args.push(callee);
                let answer = self.add(
                    WasmCallRef {
                        site,
                        words: params as u32,
                    },
                    args,
                    result,
                );
                self.answer(answer, result);
                self.typed_answer(signature);
                self.watch(answer)?;
            }
            W::RefFunc(index) => {
                let function = super::tier::shims().ref_func as u64;
                let index = self.add(Int32Constant(index as i32), Vec::new(), int);
                let made = self.add(
                    WasmShim {
                        function,
                        checked: false,
                    },
                    vec![index],
                    Repr::Tagged,
                );
                self.refs.push(made);
            }
            W::Call(index) => {
                let signature = self.module.signature_of_func(index).ok_or("a callee")?;
                if self.inlined(index, signature)? {
                    return Ok(());
                }
                let (params, result) = callable(signature)?;
                let args = self.arguments(signature)?;
                let answer = self.add(
                    WasmCall {
                        index,
                        words: params as u32,
                    },
                    args,
                    result,
                );
                self.direct(index);
                self.answer(answer, result);
                self.typed_answer(signature);
                self.watch(answer)?;
            }
            W::GlobalGet(index) => {
                let (cell, access, repr) = self.cell(index)?;
                self.push(WasmLoad { access, offset: 0 }, vec![cell], repr);
            }
            W::GlobalSet(index) => {
                let (cell, access, _) = self.cell(index)?;
                let value = self.pop()?;
                self.add(
                    WasmStore { access, offset: 0 },
                    vec![cell, value],
                    Repr::None,
                );
            }
            W::Load(kind, arg) => {
                let (access, repr) = load_of(kind);
                let offset = self.offset(arg)?;
                let index = self.pop()?;
                let base = self.base()?;
                self.push(WasmLoad { access, offset }, vec![base, index], repr);
            }
            W::Store(kind, arg) => {
                let access = store_of(kind);
                let offset = self.offset(arg)?;
                let value = self.pop()?;
                let index = self.pop()?;
                let base = self.base()?;
                self.add(
                    WasmStore { access, offset },
                    vec![base, index, value],
                    Repr::None,
                );
            }
            W::LocalGet(slot) => self.frame.push(self.frame[slot as usize]),
            W::LocalSet(slot) => self.frame[slot as usize] = self.pop()?,
            W::LocalTee(slot) => {
                self.frame[slot as usize] = *self.frame.last().ok_or("a tee of nothing")?;
            }
            W::Const32(bits) => self.push(Int32Constant(bits as i32), Vec::new(), int),
            W::Const64(index) => self.push(
                Int64Constant(self.code.consts[index as usize] as i64),
                Vec::new(),
                long,
            ),
            W::ConstF32(bits) => {
                self.push(Float32Constant(f32::from_bits(bits)), Vec::new(), single);
            }
            W::ConstF64(index) => self.push(
                Float64Constant(f64::from_bits(self.code.consts[index as usize])),
                Vec::new(),
                float,
            ),

            W::I32Eqz => {
                let value = self.pop()?;
                // A comparison's `eqz` is its negation.
                if self.graph.node(value).op == BoolToInt32 {
                    let test = self.graph.node(value).inputs[0];
                    self.push_bool(BoolNot, vec![test], false);
                } else {
                    let zero = self.zero(int);
                    self.push_bool(Int32Equal, vec![value, zero], false);
                }
            }
            W::I32Eq | W::I32Ne | W::I32LtS | W::I32GtS | W::I32LeS | W::I32GeS => {
                let (a, b) = self.two()?;
                match op {
                    W::I32Eq => self.push_bool(Int32Equal, vec![a, b], false),
                    W::I32Ne => self.push_bool(Int32Equal, vec![a, b], true),
                    W::I32LtS => self.push_bool(Int32LessThan, vec![a, b], false),
                    W::I32GtS => self.push_bool(Int32LessThan, vec![b, a], false),
                    W::I32LeS => self.push_bool(Int32LessThan, vec![b, a], true),
                    _ => self.push_bool(Int32LessThan, vec![a, b], true),
                }
            }
            W::I32LtU | W::I32GtU | W::I32LeU | W::I32GeU => {
                let (a, b) = self.two()?;
                match op {
                    W::I32LtU => self.push_bool(Int32Below, vec![a, b], false),
                    W::I32GtU => self.push_bool(Int32Below, vec![b, a], false),
                    W::I32LeU => self.push_bool(Int32Below, vec![b, a], true),
                    _ => self.push_bool(Int32Below, vec![a, b], true),
                }
            }
            W::I32DivS | W::I32DivU | W::I32RemS | W::I32RemU => {
                let (a, b) = self.two()?;
                let (by_zero, op) = match op {
                    W::I32DivS => (trap::DIVIDE_BY_ZERO, IntOp::DivS),
                    W::I32DivU => (trap::DIVIDE_BY_ZERO, IntOp::DivU),
                    W::I32RemS => (trap::REMAINDER_BY_ZERO, IntOp::RemS),
                    _ => (trap::REMAINDER_BY_ZERO, IntOp::RemU),
                };
                let divisor = self.graph.node(b).op.clone();
                if !matches!(divisor, Int32Constant(k) if k != 0) {
                    let zero = self.zero(int);
                    let none = self.add(Int32Equal, vec![b, zero], Repr::Bool);
                    self.trap_if(by_zero, none);
                }
                // The one quotient past the integers, the smallest over minus one.
                if op == IntOp::DivS && !matches!(divisor, Int32Constant(k) if k != -1) {
                    let smallest = self.add(Int32Constant(i32::MIN), Vec::new(), int);
                    let minus_one = self.add(Int32Constant(-1), Vec::new(), int);
                    let (x, y) = (
                        self.add(Int32Xor, vec![a, smallest], int),
                        self.add(Int32Xor, vec![b, minus_one], int),
                    );
                    let either = self.add(Int32Or, vec![x, y], int);
                    let zero = self.zero(int);
                    let both = self.add(Int32Equal, vec![either, zero], Repr::Bool);
                    self.trap_if(trap::OVERFLOW, both);
                }
                self.push(WasmInt { op, wide: false }, vec![a, b], int);
            }
            W::I32Clz | W::I32Ctz | W::I32Popcnt => {
                let value = self.pop()?;
                let op = match op {
                    W::I32Clz => IntOp::Clz,
                    W::I32Ctz => IntOp::Ctz,
                    _ => IntOp::Popcnt,
                };
                self.push(WasmInt { op, wide: false }, vec![value], int);
            }
            W::I32Rotl | W::I32Rotr => {
                let (a, b) = self.two()?;
                self.push(
                    WasmInt {
                        op: if matches!(op, W::I32Rotl) {
                            IntOp::Rotl
                        } else {
                            IntOp::Rotr
                        },
                        wide: false,
                    },
                    vec![a, b],
                    int,
                );
            }
            W::I32Extend8S | W::I32Extend16S => {
                let value = self.pop()?;
                let by = self.add(
                    Int32Constant(if matches!(op, W::I32Extend8S) { 24 } else { 16 }),
                    Vec::new(),
                    int,
                );
                let up = self.add(Int32Shl, vec![value, by], int);
                self.push(Int32Shr, vec![up, by], int);
            }
            W::I32Add
            | W::I32Sub
            | W::I32Mul
            | W::I32And
            | W::I32Or
            | W::I32Xor
            | W::I32Shl
            | W::I32ShrS
            | W::I32ShrU => {
                let (a, b) = self.two()?;
                let op = match op {
                    W::I32Add => Int32AddWrapped,
                    W::I32Sub => Int32SubWrapped,
                    W::I32Mul => Int32MulWrapped,
                    W::I32And => Int32And,
                    W::I32Or => Int32Or,
                    W::I32Xor => Int32Xor,
                    W::I32Shl => Int32Shl,
                    W::I32ShrS => Int32Shr,
                    _ => Int32ShrLogical,
                };
                self.push(op, vec![a, b], int);
            }

            W::F64Eq | W::F64Ne | W::F64Lt | W::F64Gt | W::F64Le | W::F64Ge => {
                let (a, b) = self.two()?;
                match op {
                    W::F64Eq => self.push_bool(Float64Equal, vec![a, b], false),
                    W::F64Ne => self.push_bool(Float64Equal, vec![a, b], true),
                    W::F64Lt => self.push_bool(Float64LessThan, vec![a, b], false),
                    W::F64Gt => self.push_bool(Float64LessThan, vec![b, a], false),
                    W::F64Le => self.push_bool(Float64LessThanOrEqual, vec![a, b], false),
                    _ => self.push_bool(Float64LessThanOrEqual, vec![b, a], false),
                }
            }
            W::F64Add | W::F64Sub | W::F64Mul | W::F64Div | W::F64Min | W::F64Max => {
                let (a, b) = self.two()?;
                let op = match op {
                    W::F64Add => Float64Add,
                    W::F64Sub => Float64Sub,
                    W::F64Mul => Float64Mul,
                    W::F64Div => Float64Div,
                    W::F64Min => Float64Min,
                    _ => Float64Max,
                };
                self.push(op, vec![a, b], float);
            }
            W::F64Sqrt | W::F64Abs | W::F64Floor | W::F64Ceil | W::F64Trunc => {
                let value = self.pop()?;
                let op = match op {
                    W::F64Sqrt => Float64Sqrt,
                    W::F64Abs => Float64Abs,
                    W::F64Floor => Float64Floor,
                    W::F64Ceil => Float64Ceil,
                    _ => Float64Trunc,
                };
                self.push(op, vec![value], float);
            }
            W::I64Eqz => {
                let value = self.pop()?;
                let zero = self.zero(long);
                self.push_bool(
                    WasmCompare {
                        cond: WasmCond::Eq,
                        wide: true,
                    },
                    vec![value, zero],
                    false,
                );
            }
            W::I64Eq
            | W::I64Ne
            | W::I64LtS
            | W::I64LtU
            | W::I64GtS
            | W::I64GtU
            | W::I64LeS
            | W::I64LeU
            | W::I64GeS
            | W::I64GeU => {
                let (a, b) = self.two()?;
                let cond = match op {
                    W::I64Eq => WasmCond::Eq,
                    W::I64Ne => WasmCond::Ne,
                    W::I64LtS => WasmCond::LtS,
                    W::I64LtU => WasmCond::LtU,
                    W::I64GtS => WasmCond::GtS,
                    W::I64GtU => WasmCond::GtU,
                    W::I64LeS => WasmCond::LeS,
                    W::I64LeU => WasmCond::LeU,
                    W::I64GeS => WasmCond::GeS,
                    _ => WasmCond::GeU,
                };
                self.push_bool(WasmCompare { cond, wide: true }, vec![a, b], false);
            }
            W::I64Add
            | W::I64Sub
            | W::I64Mul
            | W::I64And
            | W::I64Or
            | W::I64Xor
            | W::I64Shl
            | W::I64ShrS
            | W::I64ShrU
            | W::I64Rotl
            | W::I64Rotr => {
                let (a, b) = self.two()?;
                let op = match op {
                    W::I64Add => IntOp::Add,
                    W::I64Sub => IntOp::Sub,
                    W::I64Mul => IntOp::Mul,
                    W::I64And => IntOp::And,
                    W::I64Or => IntOp::Or,
                    W::I64Xor => IntOp::Xor,
                    W::I64Shl => IntOp::Shl,
                    W::I64ShrS => IntOp::ShrS,
                    W::I64ShrU => IntOp::ShrU,
                    W::I64Rotl => IntOp::Rotl,
                    _ => IntOp::Rotr,
                };
                self.push(WasmInt { op, wide: true }, vec![a, b], long);
            }
            W::I64DivS | W::I64DivU | W::I64RemS | W::I64RemU => {
                let (a, b) = self.two()?;
                let (by_zero, op) = match op {
                    W::I64DivS => (trap::DIVIDE_BY_ZERO, IntOp::DivS),
                    W::I64DivU => (trap::DIVIDE_BY_ZERO, IntOp::DivU),
                    W::I64RemS => (trap::REMAINDER_BY_ZERO, IntOp::RemS),
                    _ => (trap::REMAINDER_BY_ZERO, IntOp::RemU),
                };
                let divisor = self.graph.node(b).op.clone();
                let eq = WasmCompare {
                    cond: WasmCond::Eq,
                    wide: true,
                };
                if !matches!(divisor, Int64Constant(k) if k != 0) {
                    let zero = self.zero(long);
                    let none = self.add(eq.clone(), vec![b, zero], Repr::Bool);
                    self.trap_if(by_zero, none);
                }
                if op == IntOp::DivS && !matches!(divisor, Int64Constant(k) if k != -1) {
                    let smallest = self.add(Int64Constant(i64::MIN), Vec::new(), long);
                    let minus_one = self.add(Int64Constant(-1), Vec::new(), long);
                    let xor = WasmInt {
                        op: IntOp::Xor,
                        wide: true,
                    };
                    let (x, y) = (
                        self.add(xor.clone(), vec![a, smallest], long),
                        self.add(xor, vec![b, minus_one], long),
                    );
                    let either = self.add(
                        WasmInt {
                            op: IntOp::Or,
                            wide: true,
                        },
                        vec![x, y],
                        long,
                    );
                    let zero = self.zero(long);
                    let both = self.add(eq, vec![either, zero], Repr::Bool);
                    self.trap_if(trap::OVERFLOW, both);
                }
                self.push(WasmInt { op, wide: true }, vec![a, b], long);
            }
            W::I64Clz
            | W::I64Ctz
            | W::I64Popcnt
            | W::I64Extend8S
            | W::I64Extend16S
            | W::I64Extend32S
            | W::I64ExtendI32S
            | W::I64ExtendI32U
            | W::I32WrapI64 => {
                let value = self.pop()?;
                let (op, repr) = match op {
                    W::I64Clz => (IntOp::Clz, long),
                    W::I64Ctz => (IntOp::Ctz, long),
                    W::I64Popcnt => (IntOp::Popcnt, long),
                    W::I64Extend8S => (IntOp::Extend8S, long),
                    W::I64Extend16S => (IntOp::Extend16S, long),
                    W::I64Extend32S => (IntOp::Extend32S, long),
                    W::I64ExtendI32S => (IntOp::ExtendS, long),
                    W::I64ExtendI32U => (IntOp::ExtendU, long),
                    _ => (IntOp::Wrap, int),
                };
                // The low half of a just-read field is a read of the low half.
                let just = self
                    .current
                    .is_some_and(|block| self.graph.at(block).nodes.last() == Some(&value));
                let held = self.graph.node(value);
                if op == IntOp::Wrap
                    && just
                    && let WasmLoad {
                        access: WasmAccess::Long,
                        offset,
                    } = held.op
                    && let [address] = held.inputs[..]
                {
                    if self.frame.contains(&value) {
                        self.push(
                            WasmLoad {
                                access: WasmAccess::Word,
                                offset,
                            },
                            vec![address],
                            repr,
                        );
                    } else {
                        let node = self.graph.node_mut(value);
                        node.op = WasmLoad {
                            access: WasmAccess::Word,
                            offset,
                        };
                        node.repr = repr;
                        node.ty = type_of(repr);
                        self.frame.push(value);
                    }
                } else {
                    self.push(WasmInt { op, wide: true }, vec![value], repr);
                }
            }
            W::F64ConvertI64S | W::F64ConvertI64U | W::F64ReinterpretI64 | W::I64ReinterpretF64 => {
                let value = self.pop()?;
                let (op, repr) = match op {
                    W::F64ConvertI64S => (ConvertOp::F64FromI64S, float),
                    W::F64ConvertI64U => (ConvertOp::F64FromI64U, float),
                    W::F64ReinterpretI64 => (ConvertOp::F64FromI64Bits, float),
                    _ => (ConvertOp::I64FromF64Bits, long),
                };
                self.push(WasmConvert(op), vec![value], repr);
            }
            W::F64Neg | W::F64Nearest => {
                let value = self.pop()?;
                let op = if matches!(op, W::F64Neg) {
                    FloatOp::Neg
                } else {
                    FloatOp::Nearest
                };
                self.push(WasmFloat { op, single: false }, vec![value], float);
            }
            W::F64Copysign => {
                let (a, b) = self.two()?;
                self.push(
                    WasmFloat {
                        op: FloatOp::Copysign,
                        single: false,
                    },
                    vec![a, b],
                    float,
                );
            }
            W::F32Add
            | W::F32Sub
            | W::F32Mul
            | W::F32Div
            | W::F32Min
            | W::F32Max
            | W::F32Copysign => {
                let (a, b) = self.two()?;
                let op = match op {
                    W::F32Add => FloatOp::Add,
                    W::F32Sub => FloatOp::Sub,
                    W::F32Mul => FloatOp::Mul,
                    W::F32Div => FloatOp::Div,
                    W::F32Min => FloatOp::Min,
                    W::F32Max => FloatOp::Max,
                    _ => FloatOp::Copysign,
                };
                self.push(WasmFloat { op, single: true }, vec![a, b], single);
            }
            W::F32Abs
            | W::F32Neg
            | W::F32Sqrt
            | W::F32Ceil
            | W::F32Floor
            | W::F32Trunc
            | W::F32Nearest => {
                let value = self.pop()?;
                let op = match op {
                    W::F32Abs => FloatOp::Abs,
                    W::F32Neg => FloatOp::Neg,
                    W::F32Sqrt => FloatOp::Sqrt,
                    W::F32Ceil => FloatOp::Ceil,
                    W::F32Floor => FloatOp::Floor,
                    W::F32Trunc => FloatOp::Trunc,
                    _ => FloatOp::Nearest,
                };
                self.push(WasmFloat { op, single: true }, vec![value], single);
            }
            W::F32Eq | W::F32Ne | W::F32Lt | W::F32Gt | W::F32Le | W::F32Ge => {
                let (a, b) = self.two()?;
                let cond = match op {
                    W::F32Eq => WasmCond::Eq,
                    W::F32Ne => WasmCond::Ne,
                    W::F32Lt => WasmCond::LtS,
                    W::F32Gt => WasmCond::GtS,
                    W::F32Le => WasmCond::LeS,
                    _ => WasmCond::GeS,
                };
                self.push_bool(WasmFloatCompare { cond, single: true }, vec![a, b], false);
            }
            W::F32DemoteF64
            | W::F64PromoteF32
            | W::F32ConvertI32S
            | W::F32ConvertI32U
            | W::F32ConvertI64S
            | W::F32ConvertI64U
            | W::I32ReinterpretF32
            | W::F32ReinterpretI32 => {
                let value = self.pop()?;
                let (op, repr) = match op {
                    W::F32DemoteF64 => (ConvertOp::F32FromF64, single),
                    W::F64PromoteF32 => (ConvertOp::F64FromF32, float),
                    W::F32ConvertI32S => (ConvertOp::F32FromI32S, single),
                    W::F32ConvertI32U => (ConvertOp::F32FromI32U, single),
                    W::F32ConvertI64S => (ConvertOp::F32FromI64S, single),
                    W::F32ConvertI64U => (ConvertOp::F32FromI64U, single),
                    W::I32ReinterpretF32 => (ConvertOp::I32FromF32Bits, int),
                    _ => (ConvertOp::F32FromI32Bits, single),
                };
                self.push(WasmConvert(op), vec![value], repr);
            }
            W::I32TruncSatF32S
            | W::I32TruncSatF32U
            | W::I32TruncSatF64S
            | W::I32TruncSatF64U
            | W::I64TruncSatF32S
            | W::I64TruncSatF32U
            | W::I64TruncSatF64S
            | W::I64TruncSatF64U
            | W::I32TruncF32S
            | W::I32TruncF32U
            | W::I32TruncF64S
            | W::I32TruncF64U
            | W::I64TruncF32S
            | W::I64TruncF32U
            | W::I64TruncF64S
            | W::I64TruncF64U => {
                let value = self.pop()?;
                let (signed, wide, from_single, trapping) = match op {
                    W::I32TruncSatF32S => (true, false, true, false),
                    W::I32TruncSatF32U => (false, false, true, false),
                    W::I32TruncSatF64S => (true, false, false, false),
                    W::I32TruncSatF64U => (false, false, false, false),
                    W::I64TruncSatF32S => (true, true, true, false),
                    W::I64TruncSatF32U => (false, true, true, false),
                    W::I64TruncSatF64S => (true, true, false, false),
                    W::I64TruncSatF64U => (false, true, false, false),
                    W::I32TruncF32S => (true, false, true, true),
                    W::I32TruncF32U => (false, false, true, true),
                    W::I32TruncF64S => (true, false, false, true),
                    W::I32TruncF64U => (false, false, false, true),
                    W::I64TruncF32S => (true, true, true, true),
                    W::I64TruncF32U => (false, true, true, true),
                    W::I64TruncF64S => (true, true, false, true),
                    _ => (false, true, false, true),
                };
                if trapping {
                    self.trap_unrepresentable(value, signed, wide, from_single);
                }
                self.push(
                    WasmConvert(ConvertOp::Truncate {
                        signed,
                        wide,
                        single: from_single,
                    }),
                    vec![value],
                    if wide { long } else { int },
                );
            }
            W::F64ConvertI32S | W::F64ConvertI32U => {
                let value = self.pop()?;
                self.push(
                    if matches!(op, W::F64ConvertI32S) {
                        Int32ToFloat64
                    } else {
                        Uint32ToFloat64
                    },
                    vec![value],
                    float,
                );
            }
            W::LocalGetRef(slot) => {
                let value = *self.refs.get(slot as usize).ok_or("a reference local")?;
                self.refs.push(value);
            }
            W::LocalSetRef(slot) | W::LocalTeeRef(slot) => {
                let value = self.pop_ref()?;
                if matches!(op, W::LocalTeeRef(_)) {
                    self.refs.push(value);
                }
                *self
                    .refs
                    .get_mut(slot as usize)
                    .ok_or("a reference local")? = value;
            }
            W::DropRef => {
                self.pop_ref()?;
            }
            W::SelectRef => {
                let value = self.pop()?;
                let second = self.pop_ref()?;
                let first = self.pop_ref()?;
                let phi = self.select(value, first, second);
                self.refs.push(phi);
            }
            W::RefNull => {
                let null = self.zero(Repr::Tagged);
                self.refs.push(null);
            }
            W::RefIsNull => {
                let value = self.pop_ref()?;
                let null = self.zero(Repr::Tagged);
                self.push_bool(SameBits, vec![value, null], false);
            }
            W::RefEq => {
                let second = self.pop_ref()?;
                let first = self.pop_ref()?;
                self.push_bool(SameBits, vec![first, second], false);
            }
            W::RefAsNonNull => {
                let value = self.pop_ref()?;
                let checked = self.checked(value, false);
                self.refs.push(checked);
            }
            W::BrOnNull(_) | W::BrOnNullCopy(_) | W::BrOnNonNull(_) | W::BrOnNonNullCopy(_) => {
                // `br_on_null` goes without the null and carries on with what is not.
                // `br_on_non_null` goes with what is not null and carries on without the null.
                let on_null = matches!(op, W::BrOnNull(_) | W::BrOnNullCopy(_));
                let value = self.pop_ref()?;
                if !on_null {
                    self.refs.push(value);
                }
                let (target, there) = match op {
                    W::BrOnNull(target) | W::BrOnNonNull(target) => (target, self.here()),
                    W::BrOnNullCopy(index) | W::BrOnNonNullCopy(index) => {
                        let jump = self.code.jumps[index as usize];
                        (jump.pc, self.carried(&jump))
                    }
                    _ => unreachable!("one of the four"),
                };
                if on_null {
                    self.refs.push(value);
                } else {
                    self.refs.pop();
                }
                let null = self.zero(Repr::Tagged);
                let test = self.add(SameBits, vec![value, null], Repr::Bool);
                let test = self.add(BoolToInt32, vec![test], int);
                self.branch(test, on_null, target, there);
            }
            W::StructGet(pair) | W::StructGetS(pair) | W::StructGetU(pair) => {
                let both = self.code.pairs[pair as usize];
                let field = field_of(self.module, both.first, both.second)?;
                let value = self.pop_ref()?;
                let object = self.object(value);
                match field.number {
                    None if field.handle => {
                        let handle = self.read_at(
                            field.mutable,
                            WasmAccess::Word,
                            field_offset(&field),
                            object,
                            Repr::Int32,
                        );
                        let read = self.handle_reference(handle);
                        self.read_reference(read, &field);
                    }
                    None => {
                        let read = self.read_at(
                            field.mutable,
                            WasmAccess::Long,
                            field_offset(&field),
                            object,
                            Repr::Tagged,
                        );
                        self.read_reference(read, &field);
                    }
                    Some((signed, unsigned, repr)) => {
                        let access = if matches!(op, W::StructGetU(_)) {
                            unsigned
                        } else {
                            signed
                        };
                        let read =
                            self.read_at(field.mutable, access, field_offset(&field), object, repr);
                        self.frame.push(read);
                    }
                }
            }
            W::StructSet(pair) => {
                let both = self.code.pairs[pair as usize];
                let field = field_of(self.module, both.first, both.second)?;
                match field.number {
                    None => {
                        let stored = self.pop_ref()?;
                        let value = self.pop_ref()?;
                        let checked = self.checked(value, true);
                        let object = self.object(checked);
                        let (access, stored) = if field.handle {
                            (WasmAccess::Word, self.reference_handle(stored))
                        } else {
                            (WasmAccess::Long, stored)
                        };
                        self.add(
                            WasmStore {
                                access,
                                offset: field_offset(&field),
                            },
                            vec![object, stored],
                            Repr::None,
                        );
                        let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
                        self.add(WasmBarrier, vec![checked, cage], Repr::None);
                    }
                    Some((access, _, _)) => {
                        let stored = self.pop()?;
                        let value = self.pop_ref()?;
                        let object = self.object(value);
                        self.add(
                            WasmStore {
                                access: store_access(access),
                                offset: field_offset(&field),
                            },
                            vec![object, stored],
                            Repr::None,
                        );
                    }
                }
            }
            W::ArrayLen => {
                let value = self.pop_ref()?;
                let object = self.object(value);
                let length = self.length(object);
                self.frame.push(length);
            }
            W::ArrayGet(index) | W::ArrayGetS(index) | W::ArrayGetU(index) => {
                let field = field_of(self.module, index, 0)?;
                let at = self.pop()?;
                let value = self.pop_ref()?;
                let element = self.element(value, at, field.shift);
                let offset = element_offset(&field);
                match field.number {
                    None if field.handle => {
                        let handle = self.read_at(
                            field.mutable,
                            WasmAccess::Word,
                            offset,
                            element,
                            Repr::Int32,
                        );
                        let read = self.handle_reference(handle);
                        self.read_reference(read, &field);
                    }
                    None => {
                        let read = self.read_at(
                            field.mutable,
                            WasmAccess::Long,
                            offset,
                            element,
                            Repr::Tagged,
                        );
                        self.read_reference(read, &field);
                    }
                    Some((signed, unsigned, repr)) => {
                        let access = if matches!(op, W::ArrayGetU(_)) {
                            unsigned
                        } else {
                            signed
                        };
                        let read = self.read_at(field.mutable, access, offset, element, repr);
                        self.frame.push(read);
                    }
                }
            }
            W::ArraySet(index) => {
                let field = field_of(self.module, index, 0)?;
                match field.number {
                    None => {
                        let stored = self.pop_ref()?;
                        let at = self.pop()?;
                        let value = self.pop_ref()?;
                        let checked = self.checked(value, true);
                        let element = self.element(checked, at, field.shift);
                        let (access, stored) = if field.handle {
                            (WasmAccess::Word, self.reference_handle(stored))
                        } else {
                            (WasmAccess::Long, stored)
                        };
                        self.add(
                            WasmStore {
                                access,
                                offset: element_offset(&field),
                            },
                            vec![element, stored],
                            Repr::None,
                        );
                        let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
                        self.add(WasmBarrier, vec![checked, cage], Repr::None);
                    }
                    Some((access, _, _)) => {
                        let stored = self.pop()?;
                        let at = self.pop()?;
                        let value = self.pop_ref()?;
                        let element = self.element(value, at, field.shift);
                        self.add(
                            WasmStore {
                                access: store_access(access),
                                offset: element_offset(&field),
                            },
                            vec![element, stored],
                            Repr::None,
                        );
                    }
                }
            }
            // An `i31ref` is the int32 value of its 31 bits, sign-extended, under the integers'
            // tag.
            W::RefI31 => {
                let value = self.pop()?;
                let one = self.add(Int32Constant(1), Vec::new(), int);
                let up = self.add(Int32Shl, vec![value, one], int);
                let back = self.add(Int32Shr, vec![up, one], int);
                let wide = self.add(
                    WasmInt {
                        op: IntOp::ExtendU,
                        wide: true,
                    },
                    vec![back],
                    long,
                );
                let tag = self.add(
                    Int64Constant(rockjumper_jit::layout::TAG_INT as i64),
                    Vec::new(),
                    long,
                );
                let reference = self.add(
                    WasmInt {
                        op: IntOp::Or,
                        wide: true,
                    },
                    vec![wide, tag],
                    Repr::Tagged,
                );
                self.refs.push(reference);
            }
            W::I31GetS | W::I31GetU => {
                let value = self.pop_ref()?;
                let checked = self.checked(value, false);
                let low = self.add(
                    WasmInt {
                        op: IntOp::Wrap,
                        wide: true,
                    },
                    vec![checked],
                    int,
                );
                if matches!(op, W::I31GetS) {
                    self.frame.push(low);
                } else {
                    let mask = self.add(Int32Constant(0x7fff_ffff), Vec::new(), int);
                    self.push(Int32And, vec![low, mask], int);
                }
            }
            W::RefTest(index) => {
                let target = self.code.casts[index as usize];
                let value = self.pop_ref()?;
                let test = self.cast(value, target);
                self.push(BoolToInt32, vec![test], int);
            }
            W::RefCast(index) => {
                let target = self.code.casts[index as usize];
                let value = *self.refs.last().ok_or("a cast of nothing")?;
                let test = self.cast(value, target);
                let failed = self.add(BoolNot, vec![test], Repr::Bool);
                self.trap_if(trap::CAST_FAILURE, failed);
            }
            W::BrOnCast(index) | W::BrOnCastFail(index) => {
                // The reference goes along either way.
                let branch = self.code.cast_branches[index as usize];
                let value = *self.refs.last().ok_or("a cast of nothing")?;
                let test = self.cast(value, branch.to);
                let test = self.add(BoolToInt32, vec![test], int);
                let there = self.carried(&branch.jump);
                self.branch(test, matches!(op, W::BrOnCast(_)), branch.jump.pc, there);
            }
            W::GlobalGetRef(index) => {
                let cell = self.cell_at(index);
                let read = self.add(
                    WasmLoad {
                        access: WasmAccess::Long,
                        offset: super::runtime::GLOBAL_REFERENCE as u32,
                    },
                    vec![cell],
                    Repr::Tagged,
                );
                if self.module.global_type(index).is_some_and(never_null) {
                    self.non_null.insert(read);
                }
                self.refs.push(read);
            }
            // And its written byte, for the next minor collection (`runtime::WrittenGlobals`).
            W::GlobalSetRef(index) => {
                let value = self.pop_ref()?;
                let cell = self.cell_at(index);
                self.add(
                    WasmStore {
                        access: WasmAccess::Long,
                        offset: super::runtime::GLOBAL_REFERENCE as u32,
                    },
                    vec![cell, value],
                    Repr::None,
                );
                let written = self.add(
                    WasmWord {
                        offset: super::runtime::GLOBAL_WRITTEN,
                    },
                    vec![cell],
                    Repr::Address,
                );
                let one = self.add(Int32Constant(1), Vec::new(), Repr::Int32);
                self.add(
                    WasmStore {
                        access: WasmAccess::Byte,
                        offset: 0,
                    },
                    vec![written, one],
                    Repr::None,
                );
            }
            W::StructNew(kind) | W::StructNewDefault(kind) if self.made_in_line(kind) => {
                self.struct_new(kind, matches!(op, W::StructNewDefault(_)))?;
            }
            W::ArrayNew(kind) | W::ArrayNewDefault(kind)
                if field_of(self.module, kind, 0).is_ok() =>
            {
                self.array_new(kind, matches!(op, W::ArrayNew(_)))?;
            }
            W::ArrayNewFixed(pair)
                if field_of(self.module, self.code.pairs[pair as usize].first, 0).is_ok()
                    && self.code.pairs[pair as usize].second
                        <= rockjumper_jit::layout::ARRAY_OF_LENGTH_ROOM =>
            {
                self.array_new_fixed(
                    self.code.pairs[pair as usize].first,
                    self.code.pairs[pair as usize].second,
                )?;
            }
            W::ArrayCopy => self.array_copy()?,
            W::StructNew(_)
            | W::StructNewDefault(_)
            | W::ArrayNew(_)
            | W::ArrayNewDefault(_)
            | W::ArrayNewFixed(_)
            | W::ArrayNewData(_)
            | W::ArrayNewElem(_)
            | W::ArrayFill(_)
            | W::ArrayInitData(_)
            | W::ArrayInitElem(_)
            | W::AnyConvertExtern
            | W::ExternConvertAny => {
                let (references, numbers, answer) = out_of_line(self.module, self.code, op)?;
                let at = self
                    .refs
                    .len()
                    .checked_sub(references)
                    .filter(|&at| at >= self.ref_locals)
                    .ok_or("operands")?;
                let mut inputs = self.refs.split_off(at);
                let at = self
                    .frame
                    .len()
                    .checked_sub(numbers.len())
                    .filter(|&at| at >= self.locals)
                    .ok_or("operands")?;
                inputs.extend(self.frame.split_off(at));
                let shims = super::tier::shims();
                let function = if matches!(op, W::ArrayCopy) {
                    shims.array_copy
                } else {
                    shims.gc
                } as u64;
                let made = self.add(
                    WasmGc {
                        function,
                        body: self.body,
                        pc: self.pc,
                        refs: references as u16,
                    },
                    inputs,
                    answer,
                );
                self.answer(made, answer);
            }
            other => return Err(format!("{other:?}")),
        }
        Ok(())
    }

    fn pop_ref(&mut self) -> Result<NodeId, String> {
        if self.refs.len() <= self.ref_locals {
            return Err("a reference the stack does not have".into());
        }
        Ok(self.refs.pop().expect("checked"))
    }

    /// A call's arguments in signature order, numbers and references interleaved.
    fn arguments(&mut self, signature: &super::types::FuncType) -> Result<Vec<NodeId>, String> {
        let references = signature.params.iter().filter(|kind| kind.is_ref()).count();
        let numbers = signature.params.len() - references;
        let at = self
            .frame
            .len()
            .checked_sub(numbers)
            .filter(|&at| at >= self.locals)
            .ok_or("arguments")?;
        let mut numbers = self.frame.split_off(at).into_iter();
        let at = self
            .refs
            .len()
            .checked_sub(references)
            .filter(|&at| at >= self.ref_locals)
            .ok_or("arguments")?;
        let mut references = self.refs.split_off(at).into_iter();
        Ok(signature
            .params
            .iter()
            .map(|kind| {
                if kind.is_ref() {
                    references.next()
                } else {
                    numbers.next()
                }
            })
            .collect::<Option<_>>()
            .ok_or("arguments")?)
    }

    /// Marks a call's answer never null where its signature says so.
    fn typed_answer(&mut self, signature: &super::types::FuncType) {
        if let (Some(&kind), Some(&value)) = (signature.results.first(), self.refs.last())
            && never_null(kind)
        {
            self.non_null.insert(value);
        }
    }

    /// A call's answer, onto the stack its representation says.
    fn answer(&mut self, answer: NodeId, result: Repr) {
        match result {
            Repr::None => {}
            Repr::Tagged => self.refs.push(answer),
            _ => self.frame.push(answer),
        }
    }

    /// The block ends where nothing after it is reached.
    fn reached_by_nothing(&mut self) {
        let result = self.graph.wasm.as_ref().expect("built for a body").result;
        let value = self.zero(result.unwrap_or(Repr::Int32));
        self.end(End::Return(value));
    }

    /// A throw, the instruction handed to the engine with its references, then its numbers.
    fn throw(&mut self, inputs: Vec<NodeId>, refs: u16) -> Result<(), String> {
        let function = super::tier::shims().throw_at as u64;
        let thrown = self.add(
            Op::WasmGc {
                function,
                body: self.body,
                pc: self.pc,
                refs,
            },
            inputs,
            Repr::None,
        );
        self.watch(thrown)?;
        self.reached_by_nothing();
        Ok(())
    }

    /// Whether a clause of the body watches the instruction being read.
    fn watching(&self) -> bool {
        let after = self.pc + 1;
        self.code
            .handlers
            .iter()
            .any(|handler| after > handler.start && after <= handler.end)
    }

    /// The clauses that may take an exception out of the instruction being read.
    fn clauses(&self) -> Vec<(u32, super::instr::Catch)> {
        let after = self.pc + 1;
        let mut found = Vec::new();
        let mut limit = u32::MAX;
        for (index, handler) in self.code.handlers.iter().enumerate().rev() {
            if index as u32 > limit || after <= handler.start || after > handler.end {
                continue;
            }
            if let Some(target) = handler.delegate {
                if target == u32::MAX {
                    break;
                }
                limit = target;
                continue;
            }
            let before: usize = self.code.handlers[..index]
                .iter()
                .map(|held| held.catches.len())
                .sum();
            found.extend(
                handler
                    .catches
                    .iter()
                    .enumerate()
                    .map(|(slot, &catch)| ((before + slot) as u32, catch)),
            );
        }
        found
    }

    /// A watched call or a throw, its status written for [`Op::WasmCaught`].
    fn watch(&mut self, call: NodeId) -> Result<(), String> {
        let after = self.pc + 1;
        let Some(region) = self
            .code
            .handlers
            .iter()
            .rposition(|handler| after > handler.start && after <= handler.end)
        else {
            return Ok(());
        };
        self.graph
            .wasm
            .as_mut()
            .expect("built for a body")
            .caught
            .push(call);
        let status = self.add(Op::WasmCaught, Vec::new(), Repr::Int32);
        let zero = self.zero(Repr::Int32);
        let fine = self.add(Op::Int32Equal, vec![status, zero], Repr::Bool);
        let (numbers, references) =
            self.clauses()
                .iter()
                .fold((0, 0), |(numbers, references), (_, catch)| {
                    (
                        numbers.max(catch.num_height),
                        references.max(catch.ref_height),
                    )
                });
        let mut carried = self.frame[..self.locals + numbers as usize].to_vec();
        carried.push(status);
        let carried_refs = self.refs[..self.ref_locals + references as usize].to_vec();
        let pc = self.pc;
        let (pad, _) = *self
            .pads
            .entry(region as u32)
            .or_insert_with(|| (self.graph.block(pc), pc));
        self.edge_to(pad, (carried, carried_refs));
        let from = self.current.ok_or("a watched call in no block")?;
        let next = self.graph.block(self.at());
        self.graph.at_mut(next).predecessors.push(from);
        self.end(End::Branch {
            condition: fine,
            then_to: next,
            else_to: pad,
        });
        self.current = Some(next);
        Ok(())
    }

    /// Fills the pads of the regions ending at `pc` before anything there begins.
    fn catch_in(&mut self, pc: u32) -> Result<(), String> {
        let ending: Vec<u32> = self
            .pads
            .keys()
            .copied()
            .filter(|&region| self.code.handlers[region as usize].end <= pc)
            .collect();
        for region in ending {
            let (pad, site) = self.pads.remove(&region).expect("listed");
            let arriving = self.arriving.remove(&pad).unwrap_or_default();
            if arriving.is_empty() {
                continue;
            }
            // Read as a call of the region is, whose clauses are all its calls'.
            let (held_pc, held_current) = (self.pc, self.current.take());
            let (held_frame, held_refs) = (
                std::mem::take(&mut self.frame),
                std::mem::take(&mut self.refs),
            );
            self.pc = site;
            let numbers: Vec<&Vec<NodeId>> = arriving.iter().map(|(numbers, _)| numbers).collect();
            let references: Vec<&Vec<NodeId>> =
                arriving.iter().map(|(_, references)| references).collect();
            let (mut frame, _) = self.meet(pad, self.pc, false, &numbers)?;
            let (refs, _) = self.meet(pad, self.pc, false, &references)?;
            let status = frame.pop().ok_or("a pad with no status")?;
            self.current = Some(pad);
            let clauses = self.clauses();
            let mut words = 1;
            for (_, catch) in &clauses {
                if catch.tag != u32::MAX {
                    words = words.max(self.module.tag_params(catch.tag).ok_or("a tag")?.len() + 1);
                }
            }
            let function = super::tier::shims().catch_values as u64;
            let chosen = self.add(
                Op::WasmCatch {
                    function,
                    body: self.body,
                    pc: self.pc + 1,
                    words: words as u32,
                },
                Vec::new(),
                Repr::Int32,
            );
            for (ordinal, catch) in clauses {
                let this = self.add(Op::Int32Constant(ordinal as i32), Vec::new(), Repr::Int32);
                let taken = self.add(Op::Int32Equal, vec![chosen, this], Repr::Bool);
                let take = self.fork(taken)?;
                let rest = self.current.replace(take).ok_or("a clause's way past")?;
                // Taken, the clause's numbers, then its references, then the exception, as the
                // engine wrote them.
                let params = if catch.tag == u32::MAX {
                    Vec::new()
                } else {
                    self.module.tag_params(catch.tag).ok_or("a tag")?
                };
                let count = params.iter().filter(|kind| !kind.is_ref()).count();
                let (mut numbers, mut references) = (
                    frame[..self.locals + catch.num_height as usize].to_vec(),
                    refs[..self.ref_locals + catch.ref_height as usize].to_vec(),
                );
                let mut carried = Vec::new();
                let (mut number, mut reference) = (0, count);
                for kind in &params {
                    if kind.is_ref() {
                        carried.push(self.add(
                            Op::WasmCaughtValue {
                                index: reference as u32,
                            },
                            Vec::new(),
                            Repr::Tagged,
                        ));
                        reference += 1;
                    } else {
                        let value = self.add(
                            Op::WasmCaughtValue {
                                index: number as u32,
                            },
                            Vec::new(),
                            repr_of(*kind)?,
                        );
                        numbers.push(value);
                        number += 1;
                    }
                }
                let thrown = catch.with_ref.then(|| {
                    self.add(
                        Op::WasmCaughtValue {
                            index: reference as u32,
                        },
                        Vec::new(),
                        Repr::Tagged,
                    )
                });
                if catch.beneath {
                    references.extend(thrown);
                }
                references.extend(carried);
                if !catch.beneath {
                    references.extend(thrown);
                }
                let to = self.edge(catch.pc, (numbers, references));
                self.end(End::Goto(to));
                self.current = Some(rest);
            }
            self.add(Op::WasmLeave, vec![status], Repr::None);
            self.reached_by_nothing();
            (self.pc, self.current, self.frame, self.refs) =
                (held_pc, held_current, held_frame, held_refs);
        }
        Ok(())
    }

    /// `array.copy`, out of line, but a copy of nothing only checked.
    ///
    /// Shifting a list's tail by nothing is most of a program's copies. Its checks trap in the order
    /// the engine's copy traps in, the destination's null and range before the source's.
    fn array_copy(&mut self) -> Result<(), String> {
        let (references, numbers, answer) = out_of_line(self.module, self.code, W::ArrayCopy)?;
        let at = self
            .refs
            .len()
            .checked_sub(references)
            .filter(|&at| at >= self.ref_locals)
            .ok_or("operands")?;
        let mut inputs = self.refs.split_off(at);
        let at = self
            .frame
            .len()
            .checked_sub(numbers.len())
            .filter(|&at| at >= self.locals)
            .ok_or("operands")?;
        inputs.extend(self.frame.split_off(at));
        let [destination, source, to, from, count] = inputs[..] else {
            return Err("array.copy's operands".into());
        };
        let join = self.graph.block(self.at());
        let zero = self.zero(Repr::Int32);
        let nothing = self.add(Op::Int32Equal, vec![count, zero], Repr::Bool);
        let empty = self.fork(nothing)?;
        // The copy itself, which `fork` left the current block for.
        let shims = super::tier::shims();
        let made = self.add(
            Op::WasmGc {
                function: shims.array_copy as u64,
                body: self.body,
                pc: self.pc,
                refs: references as u16,
            },
            inputs,
            answer,
        );
        self.answer(made, answer);
        let copied = self.current.ok_or("a copy in no block")?;
        self.end(End::Goto(join));
        self.graph.at_mut(join).predecessors.push(copied);
        // Nothing to copy, each array present and its index at most its length.
        self.current = Some(empty);
        for (array, index) in [(destination, to), (source, from)] {
            let checked = if self.non_null.contains(&array) {
                array
            } else {
                self.add(
                    Op::WasmNonNull {
                        status: trap::NULL_REFERENCE,
                        object: true,
                    },
                    vec![array],
                    Repr::Tagged,
                )
            };
            let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
            let object = self.add(Op::WasmObject, vec![checked, cage], Repr::Address);
            let length = self.length(object);
            let past = self.add(Op::Int32Below, vec![length, index], Repr::Bool);
            self.trap_if(trap::ARRAY_OUT_OF_BOUNDS, past);
        }
        self.end(End::Goto(join));
        self.graph.at_mut(join).predecessors.push(empty);
        self.current = Some(join);
        Ok(())
    }

    /// Two ways on from the current block, `test` holding into the answered block.
    fn fork(&mut self, test: NodeId) -> Result<BlockId, String> {
        let from = self.current.ok_or("a fork from no block")?;
        let (then_to, else_to) = (self.graph.block(self.at()), self.graph.block(self.at()));
        self.graph.at_mut(then_to).predecessors.push(from);
        self.graph.at_mut(else_to).predecessors.push(from);
        self.end(End::Branch {
            condition: test,
            then_to,
            else_to,
        });
        self.current = Some(else_to);
        Ok(then_to)
    }

    /// Whether a struct of type `kind` is made in line.
    fn made_in_line(&self, kind: u32) -> bool {
        let Some(layout) = self
            .module
            .layouts
            .get(kind as usize)
            .and_then(Option::as_ref)
        else {
            return false;
        };
        !layout.array
            && (0..layout.fields.len() as u32)
                .all(|field| field_of(self.module, kind, field).is_ok())
    }

    /// A compact cell made in line, its room, head and fields.
    fn struct_new(&mut self, kind: u32, default: bool) -> Result<(), String> {
        let layout = std::sync::Arc::clone(
            self.module
                .layouts
                .get(kind as usize)
                .and_then(Option::as_ref)
                .ok_or("a struct type")?,
        );
        let fields = (0..layout.fields.len() as u32)
            .map(|field| field_of(self.module, kind, field))
            .collect::<Result<Vec<_>, _>>()?;
        let numbers = fields.iter().filter(|field| field.number.is_some()).count();
        let references = fields.len() - numbers;
        let (mut held, mut values) = if default {
            (Vec::new(), Vec::new())
        } else {
            let at = self
                .frame
                .len()
                .checked_sub(numbers)
                .filter(|&at| at >= self.locals)
                .ok_or("operands")?;
            let values = self.frame.split_off(at);
            let at = self
                .refs
                .len()
                .checked_sub(references)
                .filter(|&at| at >= self.ref_locals)
                .ok_or("operands")?;
            (self.refs.split_off(at), values)
        };
        held.reverse();
        values.reverse();
        let granules = (crate::heap::aggregate::HEAD as u32 + layout.cell_bytes).div_ceil(8);
        // The cage the fields are written through, which the room and the cell are made in too.
        let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
        self.add(Op::WasmRoom { record: granules }, vec![cage], Repr::None);
        let made = self.add(
            Op::WasmStructNew {
                canonical: layout.canonical,
                slots: granules,
                ty: kind,
                blank: default && numbers > 0,
            },
            vec![cage],
            Repr::Tagged,
        );
        let cell = self.object(made);
        for field in &fields {
            match field.number {
                Some((access, _, _)) => {
                    if let Some(value) = values.pop() {
                        self.add(
                            Op::WasmStore {
                                access: store_access(access),
                                offset: field_offset(field),
                            },
                            vec![cell, value],
                            Repr::None,
                        );
                    }
                }
                None if field.handle => {
                    // Null's low word where the struct is made with its defaults.
                    let handle = match held.pop() {
                        Some(value) => self.reference_handle(value),
                        None => self.add(Op::Int32Constant(1), Vec::new(), Repr::Int32),
                    };
                    self.add(
                        Op::WasmStore {
                            access: WasmAccess::Word,
                            offset: field_offset(field),
                        },
                        vec![cell, handle],
                        Repr::None,
                    );
                }
                None => {
                    let value = match held.pop() {
                        Some(value) => value,
                        None => self.zero(Repr::Tagged),
                    };
                    self.add(
                        Op::WasmStore {
                            access: WasmAccess::Long,
                            offset: field_offset(field),
                        },
                        vec![cell, value],
                        Repr::None,
                    );
                }
            }
        }
        self.refs.push(made);
        Ok(())
    }

    /// An array made in line of `length` elements ([`Op::WasmArrayRoom`], [`Op::WasmArrayNew`]).
    fn array_made(
        &mut self,
        kind: u32,
        length: NodeId,
        value: Option<NodeId>,
    ) -> Result<NodeId, String> {
        let layout = self
            .module
            .layouts
            .get(kind as usize)
            .and_then(Option::as_ref)
            .ok_or("an array type")?;
        // A compact cell's element is as wide as the cell keeps it, a handle's four bytes.
        let width = layout.cell_bytes;
        #[expect(
            clippy::map_err_ignore,
            reason = "an integer that does not fit carries nothing beyond what the message says"
        )]
        let width = u8::try_from(width).map_err(|_| "an element's width")?;
        let (canonical, refs) = (layout.canonical, layout.of_refs());
        let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
        self.add(Op::WasmArrayRoom { width }, vec![length, cage], Repr::None);
        let inputs = std::iter::once(length).chain(value).chain([cage]).collect();
        Ok(self.add(
            Op::WasmArrayNew {
                canonical,
                width,
                refs,
                filled: value.is_some(),
            },
            inputs,
            Repr::Tagged,
        ))
    }

    /// `array.new` and `array.new_default` in line.
    fn array_new(&mut self, kind: u32, filled: bool) -> Result<(), String> {
        let refs = field_of(self.module, kind, 0)?.number.is_none();
        let length = self.pop()?;
        let value = match (filled, refs) {
            (false, _) => None,
            (true, true) => Some(self.pop_ref()?),
            (true, false) => Some(self.pop()?),
        };
        let room = rockjumper_jit::layout::ARRAY_OF_LENGTH_ROOM;
        if matches!(self.graph.node(length).op, Op::Int32Constant(known) if known as u32 <= room) {
            let made = self.array_made(kind, length, value)?;
            self.refs.push(made);
            return Ok(());
        }
        let most = self.add(Op::Int32Constant(room as i32 + 1), Vec::new(), Repr::Int32);
        let fits = self.add(Op::Int32Below, vec![length, most], Repr::Bool);
        let from = self.current.expect("a block");
        let (here, there, join) = (
            self.graph.block(self.at()),
            self.graph.block(self.at()),
            self.graph.block(self.at()),
        );
        self.graph.at_mut(here).predecessors.push(from);
        self.graph.at_mut(there).predecessors.push(from);
        self.end(End::Branch {
            condition: fits,
            then_to: here,
            else_to: there,
        });
        self.current = Some(here);
        let made = self.array_made(kind, length, value)?;
        self.end(End::Goto(join));
        self.current = Some(there);
        let function = super::tier::shims().gc as u64;
        let op = if filled {
            W::ArrayNew(kind)
        } else {
            W::ArrayNewDefault(kind)
        };
        let references = usize::from(filled && refs);
        let inputs = value.into_iter().chain(std::iter::once(length)).collect();
        debug_assert_eq!(
            out_of_line(self.module, self.code, op).map(|held| held.0),
            Ok(references),
            "the out-of-line references are the ones counted"
        );
        let engine_made = self.add(
            Op::WasmGc {
                function,
                body: self.body,
                pc: self.pc,
                refs: references as u16,
            },
            inputs,
            Repr::Tagged,
        );
        self.end(End::Goto(join));
        self.graph.at_mut(join).predecessors.extend([here, there]);
        let phi = self.graph.add(
            Op::Phi,
            vec![made, engine_made],
            Repr::Tagged,
            type_of(Repr::Tagged),
            self.at(),
        );
        self.graph.at_mut(join).phis.push(phi);
        self.current = Some(join);
        self.refs.push(phi);
        Ok(())
    }

    /// `array.new_fixed` in line, its elements stored without a barrier since nothing collects.
    fn array_new_fixed(&mut self, kind: u32, count: u32) -> Result<(), String> {
        let field = field_of(self.module, kind, 0)?;
        let values = if field.number.is_none() {
            let at = self
                .refs
                .len()
                .checked_sub(count as usize)
                .filter(|&at| at >= self.ref_locals)
                .ok_or("operands")?;
            self.refs.split_off(at)
        } else {
            let at = self
                .frame
                .len()
                .checked_sub(count as usize)
                .filter(|&at| at >= self.locals)
                .ok_or("operands")?;
            self.frame.split_off(at)
        };
        let length = self.add(Op::Int32Constant(count as i32), Vec::new(), Repr::Int32);
        let made = self.array_made(kind, length, None)?;
        // A compact cell's elements are its own bytes past its head and length.
        let cell = self.object(made);
        for (at, value) in values.into_iter().enumerate() {
            let offset = element_offset(&field) + ((at as u32) << field.shift);
            let (access, value) = match field.number {
                Some((access, _, _)) => (store_access(access), value),
                None if field.handle => (WasmAccess::Word, self.reference_handle(value)),
                None => (WasmAccess::Long, value),
            };
            self.add(
                Op::WasmStore { access, offset },
                vec![cell, value],
                Repr::None,
            );
        }
        self.refs.push(made);
        Ok(())
    }

    /// A reference checked once not to be null, replacing the unchecked one in the frame.
    fn checked(&mut self, value: NodeId, object: bool) -> NodeId {
        // A struct made here is never null, nor is a value of a type that is not.
        if self.non_null.contains(&value)
            || matches!(
                self.graph.node(value).op,
                Op::WasmNonNull { .. } | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. }
            )
        {
            return value;
        }
        let checked = self.add(
            Op::WasmNonNull {
                status: trap::NULL_REFERENCE,
                object,
            },
            vec![value],
            Repr::Tagged,
        );
        for held in &mut self.refs {
            if *held == value {
                *held = checked;
            }
        }
        checked
    }

    /// The object a struct's or an array's reference names, the reference checked first.
    fn object(&mut self, value: NodeId) -> NodeId {
        let checked = self.checked(value, true);
        let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
        self.add(Op::WasmObject, vec![checked, cage], Repr::Address)
    }

    /// An array's length, which never changes.
    fn length(&mut self, object: NodeId) -> NodeId {
        let offset = crate::heap::aggregate::HEAD as u32;
        self.add(
            Op::WasmImmutable {
                access: WasmAccess::Length,
                offset,
            },
            vec![object],
            Repr::Int32,
        )
    }

    /// Where element `index` of an array is, its bounds checked.
    fn element(&mut self, value: NodeId, index: NodeId, shift: u8) -> NodeId {
        let object = self.object(value);
        let length = self.length(object);
        let inside = self.add(Op::Int32Below, vec![index, length], Repr::Bool);
        let outside = self.add(Op::BoolNot, vec![inside], Repr::Bool);
        self.trap_if(trap::ARRAY_OUT_OF_BOUNDS, outside);
        // A compact cell's elements are its own bytes, past its head and length
        // ([`element_offset`]).
        self.add(Op::WasmIndex { shift }, vec![object, index], Repr::Address)
    }

    /// A reference read from a field or element, never null where the type says so.
    fn read_reference(&mut self, read: NodeId, field: &Field) {
        if field.non_null {
            self.non_null.insert(read);
        }
        self.refs.push(read);
    }

    /// A compact cell's four-byte reference made the reference.
    fn handle_reference(&mut self, handle: NodeId) -> NodeId {
        self.add(Op::WasmTagged, vec![handle], Repr::Tagged)
    }

    /// A reference made the four bytes a compact cell keeps of it.
    fn reference_handle(&self, value: NodeId) -> NodeId {
        let held = self.graph.node(value);
        if held.op == Op::WasmTagged {
            held.inputs[0]
        } else {
            value
        }
    }

    /// A field or element read, in place where it can change, else merged.
    fn read_at(
        &mut self,
        mutable: bool,
        access: WasmAccess,
        offset: u32,
        address: NodeId,
        repr: Repr,
    ) -> NodeId {
        let op = if mutable {
            Op::WasmLoad { access, offset }
        } else {
            Op::WasmImmutable { access, offset }
        };
        self.add(op, vec![address], repr)
    }

    /// Whether a reference is of a cast's type, as a [`Repr::Bool`].
    fn cast(&mut self, value: NodeId, target: super::instr::CastTarget) -> NodeId {
        if let super::types::HeapType::Concrete(canonical) = target.heap
            && let Some((is_final, depth)) = target.aggregate
            && (is_final || usize::from(depth) < rockjumper_jit::layout::WASM_DISPLAY)
        {
            // A reference a struct access already checked is not null.
            let given_nullable = target.given_nullable
                && !matches!(
                    self.graph.node(value).op,
                    Op::WasmNonNull { .. } | Op::WasmStructNew { .. } | Op::WasmArrayNew { .. }
                );
            let given = (given_nullable, target.given_aggregate);
            let cage = self.context(|this| &mut this.objects, field::AGGREGATES);
            return self.add(
                Op::WasmCast {
                    canonical,
                    is_final,
                    depth,
                    nullable: target.nullable,
                    given,
                },
                vec![value, cage],
                Repr::Bool,
            );
        }
        let shims = super::tier::shims();
        let body = self.add(Op::Int32Constant(self.body as i32), Vec::new(), Repr::Int32);
        let pc = self.add(Op::Int32Constant(self.pc as i32), Vec::new(), Repr::Int32);
        let answer = self.add(
            Op::WasmShim {
                function: shims.cast_value as u64,
                checked: false,
            },
            vec![body, pc, value],
            Repr::Int32,
        );
        let zero = self.zero(Repr::Int32);
        let no = self.add(Op::Int32Equal, vec![answer, zero], Repr::Bool);
        self.add(Op::BoolNot, vec![no], Repr::Bool)
    }
}

/// The store of what a load of `access` reads.
fn store_access(access: WasmAccess) -> WasmAccess {
    match access {
        WasmAccess::SignedByte => WasmAccess::Byte,
        WasmAccess::SignedHalf => WasmAccess::Half,
        other => other,
    }
}
