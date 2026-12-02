// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a validated function body becomes, a flat array of resolved instructions.
//!
//! Validation writes down every operand, branch target and local it already checked. An [`Op`] is
//! twelve bytes, larger operands in shared side tables. Numbers and references live on separate
//! stacks, chosen by opcode, so the collector walks references without stack maps.

use super::types::{FuncType, ValType};

// Every body holds one per instruction.
const _: () = assert!(size_of::<Op>() == 12, "an op has outgrown twelve bytes");

/// One instruction of a validated body.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Op {
    /// The instruction that traps by existing.
    Unreachable,
    /// An atomic access whose offset and width exceed any memory size, trapping before alignment.
    OutOfBounds,
    /// An unconditional branch whose target needs no stack adjustment.
    Br(u32),
    /// One that does, the index is into [`Code::jumps`].
    BrCopy(u32),
    /// Branch if the top of the numeric stack is non-zero.
    BrIf(u32),
    BrIfCopy(u32),
    /// Branch if it is zero, which is what `if` compiles to.
    BrIfNot(u32),
    /// `br_table`, its operand indexing [`Code::targets`], the default being the last entry.
    BrTable {
        base: u32,
        count: u32,
    },
    /// Leave the function, moving the results to the frame's base.
    Return,
    /// A call of a function in this instance, by index into its function list.
    Call(u32),
    /// A call through a table, checking the callee's type against the expected one.
    CallIndirect(u32),
    /// `call_ref`, a call of the function a possibly null reference names.
    ///
    /// The reference's type gives the call's signature.
    CallRef(
        #[cfg_attr(
            not(any(target_arch = "aarch64", target_arch = "x86_64")),
            expect(
                dead_code,
                reason = "read by the code generator, which a target with no machine to generate for does not have"
            )
        )]
        u32,
    ),
    /// Throws an exception carrying this tag's parameters, which are on the stack.
    Throw(u32),
    /// Throws again what an `exnref` on the reference stack holds.
    ThrowRef,
    /// The legacy `rethrow`, throwing again the exception a `catch` caught.
    ///
    /// The operand is where that exception was left on the reference stack ([`Catch::beneath`]).
    Rethrow(u32),
    /// The tail-call forms of the three, which replace the current frame rather than growing.
    ReturnCall(u32),
    ReturnCallIndirect(u32),
    ReturnCallRef,

    Drop,
    DropRef,
    /// Two numeric values and a condition.
    Select,
    SelectRef,

    /// An atomic load, store or read-modify-write, by its opcode after the `0xfe` prefix.
    ///
    /// The second operand indexes [`Code::memargs`].
    Atomic(u16, u32),
    /// `atomic.fence`, which has nothing to order in one agent and nothing to do.
    Fence,

    /// A struct, from the values on the stack or from its fields' defaults.
    StructNew(u32),
    StructNewDefault(u32),
    /// A field, by (type, field) in [`Code::pairs`]. The two packed forms say how to widen it.
    StructGet(u32),
    StructGetS(u32),
    StructGetU(u32),
    StructSet(u32),
    /// An array of a length from the stack, a fixed length or a segment.
    ArrayNew(u32),
    ArrayNewDefault(u32),
    ArrayNewFixed(u32),
    ArrayNewData(u32),
    ArrayNewElem(u32),
    ArrayGet(u32),
    ArrayGetS(u32),
    ArrayGetU(u32),
    ArraySet(u32),
    ArrayLen,
    ArrayFill(u32),
    ArrayCopy,
    ArrayInitData(u32),
    ArrayInitElem(u32),
    /// Whether a reference is of a type, and the cast that traps, indexing [`Code::casts`].
    RefTest(u32),
    RefCast(u32),
    /// Branch if it is, or if it is not. The operand indexes [`Code::cast_branches`].
    BrOnCast(u32),
    BrOnCastFail(u32),
    /// A host value entering the internal world, boxed, and one leaving, unboxed if boxed.
    AnyConvertExtern,
    ExternConvertAny,
    /// An unboxed 31-bit integer, and reading one back.
    RefI31,
    I31GetS,
    I31GetU,

    /// A vector instruction with no immediate, by its opcode after the `0xfd` prefix.
    ///
    /// So the whole of SIMD needs only a few variants.
    Simd(u16),
    /// One that names a lane, `extract_lane`, `replace_lane`.
    SimdLane(u16, u8),
    /// `i8x16.shuffle`, whose sixteen lane indices are in [`Code::shuffles`].
    SimdShuffle(u32),
    /// A vector load or store. The operand indexes [`Code::memargs`].
    SimdMem(u16, u32),
    /// One that loads or stores a single lane. The operand indexes [`Code::lanes`].
    SimdMemLane(u16, u32),
    /// A 128-bit constant, from [`Code::vectors`].
    ConstV128(u32),
    /// The four that move one around, a vector is two slots on the numeric stack.
    LocalGetV128(u32),
    LocalSetV128(u32),
    LocalTeeV128(u32),
    GlobalGetV128(u32),
    GlobalSetV128(u32),
    DropV128,
    SelectV128,

    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    LocalGetRef(u32),
    LocalSetRef(u32),
    LocalTeeRef(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    GlobalGetRef(u32),
    GlobalSetRef(u32),

    TableGet(u32),
    TableSet(u32),
    TableSize(u32),
    TableGrow(u32),
    TableFill(u32),
    /// Both indexes into [`Code::pairs`], because two operands do not fit in one word.
    TableCopy(u32),
    TableInit(u32),
    ElemDrop(u32),

    /// A load. The operand indexes [`Code::memargs`].
    Load(LoadKind, u32),
    Store(StoreKind, u32),
    MemorySize(u32),
    MemoryGrow(u32),
    MemoryFill(u32),
    /// Indexes [`Code::pairs`], the two memories, or the data segment and the memory.
    MemoryCopy(u32),
    MemoryInit(u32),
    DataDrop(u32),

    /// A 32-bit constant, which fits in the instruction.
    Const32(u32),
    /// A 64-bit one, which does not, the operand indexes [`Code::consts`].
    Const64(u32),
    /// The float constants, the same bits to the interpreter and the baseline.
    ///
    /// The optimizing tier's builder also learns the type an SSA value has from the start.
    ConstF32(u32),
    ConstF64(u32),
    /// The null reference, pushed on the reference stack.
    RefNull,
    /// Whether the top of the reference stack is null. Leaves an `i32`.
    RefIsNull,
    /// A reference to one of this instance's functions.
    RefFunc(u32),
    /// Traps if the reference on top is null, and leaves it otherwise.
    RefAsNonNull,
    /// Whether two references are the same value.
    RefEq,
    /// Branch if the reference on top is null, dropping it.
    BrOnNull(u32),
    BrOnNullCopy(u32),
    /// Branch if it is not null, keeping it.
    BrOnNonNull(u32),
    BrOnNonNullCopy(u32),

    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,
    I32Extend8S,
    I32Extend16S,

    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,

    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,

    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,

    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
    /// Wide arithmetic, 128-bit sums and differences of two halves, and whole 64-bit products.
    I64Add128,
    I64Sub128,
    I64MulWideS,
    I64MulWideU,
}

/// Which width and sign a load reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoadKind {
    I32,
    I64,
    F32,
    F64,
    I32S8,
    I32U8,
    I32S16,
    I32U16,
    I64S8,
    I64U8,
    I64S16,
    I64U16,
    I64S32,
    I64U32,
}

impl LoadKind {
    /// How many bytes it reads.
    #[must_use]
    pub(crate) const fn width(self) -> u64 {
        match self {
            Self::I32S8 | Self::I32U8 | Self::I64S8 | Self::I64U8 => 1,
            Self::I32S16 | Self::I32U16 | Self::I64S16 | Self::I64U16 => 2,
            Self::I32 | Self::F32 | Self::I64S32 | Self::I64U32 => 4,
            Self::I64 | Self::F64 => 8,
        }
    }
}

/// Which width a store writes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StoreKind {
    I32,
    I64,
    F32,
    F64,
    I32As8,
    I32As16,
    I64As8,
    I64As16,
    I64As32,
}

impl StoreKind {
    #[must_use]
    pub(crate) const fn width(self) -> u64 {
        match self {
            Self::I32As8 | Self::I64As8 => 1,
            Self::I32As16 | Self::I64As16 => 2,
            Self::I32 | Self::F32 | Self::I64As32 => 4,
            Self::I64 | Self::F64 => 8,
        }
    }
}

/// Where a branch goes, and what it has to move to get there.
///
/// The validator knows both stack heights, so moving the block's results is a copy of known length
/// to a known place.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Jump {
    /// Where to continue.
    pub pc: u32,
    /// Which label that is, in `Code::labels`, for a compiler.
    ///
    /// Two labels can land at the same place, see `Code::branch_labels`.
    pub label: u32,
    /// The numeric stack height the target expects, before its results, in words, a vector taking
    /// two.
    pub(crate) num_height: u32,
    /// The reference stack height it expects.
    pub(crate) ref_height: u32,
    /// How many numeric values are carried across.
    pub(crate) num_arity: u16,
    /// How many references are.
    pub(crate) ref_arity: u16,
}

/// One `try_table`, the span of instructions it protects, and what it catches.
///
/// A side table, so entering a protected region costs nothing and the table is searched only on a
/// throw.
#[derive(Clone, Debug)]
pub(crate) struct Handler {
    /// The first instruction the region covers.
    pub start: u32,
    /// One past the last.
    pub end: u32,
    /// The clauses, in the order they were written. The first that matches wins.
    pub catches: Vec<Catch>,
    /// A legacy `delegate`, catching nothing and offering exceptions to the handler named here.
    ///
    /// `u32::MAX` means the function's caller, `None` an ordinary region.
    pub delegate: Option<u32>,
}

/// One `catch` clause of a `try_table`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Catch {
    /// Which tag it catches, or `u32::MAX` for `catch_all`.
    pub tag: u32,
    /// Whether the handler is also handed the exception itself, as an `exnref`.
    pub(crate) with_ref: bool,
    /// Whether that reference goes beneath what the exception carries rather than on top.
    ///
    /// A legacy `catch` puts the exception on the reference stack below the clause's values, where
    /// a `rethrow` inside it finds it.
    pub beneath: bool,
    /// Where to continue.
    pub pc: u32,
    /// What the handler's stack looks like before the exception's values are put on it, its
    /// numeric height in words, a vector taking two.
    pub(crate) num_height: u32,
    pub(crate) ref_height: u32,
}

/// One label, where it is, and what the values arriving there are.
#[derive(Clone, Debug)]
pub(crate) struct Label {
    pub pc: u32,
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub types: Box<[ValType]>,
}

/// What a cast is looking for, a concrete type by its canonical number.
///
/// So the test is a comparison, not a lookup into the module.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct CastTarget {
    pub nullable: bool,
    pub heap: super::types::HeapType,
    /// What validation knows of the tested reference, whether it may be null and its kind.
    ///
    /// Compiled code leaves out the tests these answer.
    pub(crate) given_nullable: bool,
    pub(crate) given_aggregate: bool,
    /// For a struct or array type, its finality and supertype depth.
    ///
    /// `None` for any other target.
    pub aggregate: Option<(bool, u8)>,
}

/// A `br_on_cast`, the type it is testing for, and the branch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CastBranch {
    pub to: CastTarget,
    /// Where it goes when the cast decides, and what the stack looks like there.
    pub jump: Jump,
}

/// A memory operand, which memory, and what is added to the dynamic address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct MemArg {
    pub memory: u32,
    pub offset: u64,
}

/// Two indices, for the instructions that name two things.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Pair {
    pub first: u32,
    pub second: u32,
}

/// Each op's byte offset in the module, for traps and stack traces.
///
/// Each op's distance from the one before as unsigned LEB128, with the full offset every
/// [`Positions::EVERY`] ops for lookup.
#[derive(Clone, Debug, Default)]
pub(crate) struct Positions {
    deltas: Vec<u8>,
    /// For every `EVERY`th op, where its delta would start, and its offset.
    marks: Vec<(u32, u32)>,
    count: u32,
    last: u32,
}

impl Positions {
    const EVERY: u32 = 32;

    /// Empties it, keeping its room.
    pub(crate) fn clear(&mut self) {
        self.deltas.clear();
        self.marks.clear();
        self.count = 0;
        self.last = 0;
    }

    /// The next op's offset.
    pub(crate) fn push(&mut self, offset: u32) {
        if self.count.is_multiple_of(Self::EVERY) {
            self.marks.push((self.deltas.len() as u32, offset));
        } else {
            let mut delta = offset.saturating_sub(self.last);
            loop {
                let byte = (delta & 0x7f) as u8;
                delta >>= 7;
                if delta == 0 {
                    self.deltas.push(byte);
                    break;
                }
                self.deltas.push(byte | 0x80);
            }
        }
        self.last = offset;
        self.count += 1;
    }

    /// The offset of op `op`, if there is one.
    #[must_use]
    pub(crate) fn at(&self, op: u32) -> Option<u32> {
        if op >= self.count {
            return None;
        }
        let &(mut at, mut offset) = self.marks.get((op / Self::EVERY) as usize)?;
        for _ in 0..op % Self::EVERY {
            let mut delta = 0u32;
            let mut shift = 0;
            loop {
                let byte = *self.deltas.get(at as usize)?;
                at += 1;
                delta |= u32::from(byte & 0x7f) << shift;
                shift += 7;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            offset += delta;
        }
        Some(offset)
    }
}

/// A validated function body, ready to run.
///
/// A clone holds every table at its length, which is how the validator hands a body out.
#[derive(Clone, Debug, Default)]
pub(crate) struct Code {
    pub ops: Vec<Op>,
    /// Where in the module each op came from, for a trap's position and stack traces.
    pub positions: Positions,
    /// Where in the module the body begins, its locals, before the first op.
    ///
    /// Where a frame that has not started is.
    pub start: u32,
    pub jumps: Vec<Jump>,
    /// `br_table`'s targets, as indices into `jumps`. A table is a run of them.
    pub targets: Vec<u32>,
    pub(crate) memargs: Vec<MemArg>,
    pub pairs: Vec<Pair>,
    /// The 64-bit constants the body mentions.
    pub consts: Vec<u64>,
    /// Every protected region in the body, innermost last, a throw walks it backwards.
    pub handlers: Vec<Handler>,
    /// Which label a branching instruction means, when where it lands does not say.
    ///
    /// Two blocks can end at the same instruction, so their branches share a target but not their
    /// types. A compiler needs the label.
    pub(crate) branch_labels: Vec<(u32, u32)>,
    /// Where every label in the body is, and what it carries.
    ///
    /// A compiler's basic blocks need the types of the values arriving, recorded here rather than
    /// by a second walk.
    pub labels: Vec<Label>,
    /// What `ref.test` and `ref.cast` are testing against, with concrete types already canonical.
    pub casts: Vec<CastTarget>,
    /// What a `br_on_cast` needs, the two types, and where it goes.
    pub(crate) cast_branches: Vec<CastBranch>,
    /// The 128-bit constants, the shuffle masks, and the (memory operand, lane) pairs.
    pub vectors: Vec<u128>,
    pub(crate) shuffles: Vec<[u8; 16]>,
    pub lanes: Vec<(u32, u8)>,
    /// The signature, so that a call needs no lookup.
    pub signature: FuncType,
    /// Whether the body ever puts a reference on the operand stack.
    ///
    /// Unlike `max_ref`, which also counts the exception a legacy `catch` keeps for a `rethrow` on
    /// the engine's reference stack.
    pub(crate) touches_references: bool,
    /// How many numeric and reference locals there are, parameters included.
    pub(crate) num_locals: u32,
    pub(crate) ref_locals: u32,
    /// What each numeric local slot holds, parameters included, in slot order.
    ///
    /// A compiler keeps locals in typed registers. A `v128` takes two slots, the second repeating
    /// the first.
    pub(crate) num_local_types: Vec<ValType>,
    /// The most either stack grows to in this body, so a call makes room once.
    pub(crate) max_num: u32,
    pub(crate) max_ref: u32,
    /// How many of each kind the signature's parameters are, the frame's first locals.
    pub(crate) num_params: u32,
    pub(crate) ref_params: u32,
    /// How many of each kind it returns.
    pub(crate) num_results: u32,
    pub(crate) ref_results: u32,
    /// Which non-parameter locals hold references, so that entry can null them.
    pub(crate) ref_local_start: u32,
}

impl Code {
    /// Empties every table, keeping its room, for the next body of `signature`.
    pub(crate) fn reset(&mut self, signature: &FuncType) {
        let Self {
            mut ops,
            mut positions,
            mut jumps,
            mut targets,
            mut memargs,
            mut pairs,
            mut consts,
            mut handlers,
            mut branch_labels,
            mut labels,
            mut casts,
            mut cast_branches,
            mut vectors,
            mut shuffles,
            mut lanes,
            mut num_local_types,
            ..
        } = std::mem::take(self);
        ops.clear();
        positions.clear();
        jumps.clear();
        targets.clear();
        memargs.clear();
        pairs.clear();
        consts.clear();
        handlers.clear();
        branch_labels.clear();
        labels.clear();
        casts.clear();
        cast_branches.clear();
        vectors.clear();
        shuffles.clear();
        lanes.clear();
        num_local_types.clear();
        *self = Self {
            ops,
            positions,
            jumps,
            targets,
            memargs,
            pairs,
            consts,
            handlers,
            branch_labels,
            labels,
            casts,
            cast_branches,
            vectors,
            shuffles,
            lanes,
            num_local_types,
            signature: signature.clone(),
            ..Self::default()
        };
    }

    #[must_use]
    pub(crate) fn ref_frame(&self) -> u32 {
        self.ref_locals + self.max_ref
    }
}

/// How the two stacks are counted for a list of types.
#[must_use]
pub(crate) fn split(types: &[ValType]) -> (u32, u32) {
    let mut nums = 0;
    let mut refs = 0;
    for kind in types {
        if kind.is_ref() {
            refs += 1;
        } else {
            nums += kind.slots();
        }
    }
    (nums, refs)
}
