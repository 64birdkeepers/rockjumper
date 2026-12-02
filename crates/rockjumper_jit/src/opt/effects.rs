// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What each node does, as the passes that move or drop nodes ask it.
//!
//! A node declares its effects ([`Effects::of`]), so no list per operation can fall out of date.

use super::graph::{Hole, Op};

/// What a node does to what is known, declared by [`Effects::of`] from the op alone.
///
/// The `match` is exhaustive, so a new op cannot silently inherit the wrong answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Effects {
    /// It can write a field, so remembered field loads are no longer good.
    pub writes_field: bool,
    /// It can write a captured variable, apart from `writes_field`, the two sharing no memory.
    pub writes_scope: bool,
    /// It can write an element of a dense run.
    pub(crate) writes_elements: bool,
    /// It can write a number into an all-number run, as an [`Op::StoreElement`] that knew both.
    ///
    /// Apart from `writes_elements`, since it cannot overwrite a cell a read proved an object.
    pub(crate) writes_numbers: bool,
    /// It can move a dense run or change its length, so both are asked again.
    ///
    /// An overwrite of a present element moves nothing.
    pub moves_runs: bool,
    /// Which ways it can widen an elements kind, [`Effects::WIDENS_DOUBLE`] and the rest.
    ///
    /// A kind check stands where nothing it lets through can widen past it (`hoist`).
    pub(crate) widens: u8,
    /// It can write an element of a typed array, apart from `writes_elements`, sharing no memory.
    pub(crate) writes_typed: bool,
    /// It can run a program, anything at all may have happened.
    pub calls: bool,
    /// It can leave for the interpreter, so it needs a frame state.
    pub(crate) deopts: bool,
    /// It allocates, so a collection can happen at it.
    pub(crate) allocates: bool,
    /// It can change an object's layout, invalidating guards on it.
    ///
    /// Apart from `writes_field`, so layout checks may leave loops that only write fields.
    pub reshapes: bool,
    /// Its code calls a shim that runs no program and makes no object.
    ///
    /// Only the caller-saved registers are lost, the register allocator's question.
    pub(crate) machine_call: bool,
    /// It can stop the program where it stands, or collect, a back edge's poll.
    ///
    /// Never removed or moved, and in no one's way, writing nothing a node reads.
    pub(crate) interrupts: bool,
}

/// Whether the op's answer is a function of its inputs and of nothing else.
///
/// Two such nodes with equal inputs, one dominating the other, are one value ([`number`]). A
/// list apart from [`Effects`], since moving and merging are different promises.
///
/// [`number`]: super::number
#[must_use]
pub(crate) fn value_pure(op: &Op) -> bool {
    matches!(
        op,
        // A function's scope and body never change once it is made, nor a scope's parent, nor
        // where a scope's values are.
        Op::ClosureScope
            | Op::StringUnits
            | Op::StringUnitCount
            | Op::StringProbe
            | Op::ParentScope
            | Op::ScopeValues { .. }
            | Op::CodeOf
            | Op::LoadCallee
            | Op::AddressConstant { .. }
            // A constant is made where it is read and has no range ([`crate::backend::alloc`]), so
            // one node per value costs nothing.
            | Op::Int32Constant(_)
            | Op::Float64Constant(_)
            | Op::Constant(_)
            | Op::Int32AddWrapped
            | Op::Int32SubWrapped
            | Op::Int32MulWrapped
            | Op::Int32And
            | Op::Int32Or
            | Op::Int32Xor
            | Op::Int32Shl
            | Op::Int32Shr
            | Op::Int32ShrLogical
            | Op::Int32LessThan
            | Op::Int32Below
            | Op::Int32Equal
            | Op::Uint32Rem
            | Op::WasmInt { .. }
            | Op::WasmCompare { .. }
            | Op::WasmConvert(_)
            | Op::Int64Constant(_)
            | Op::Float32Constant(_)
            | Op::V128Constant(_)
            | Op::WasmVector(_)
            | Op::WasmFloatCompare { .. }
            | Op::WasmFloat { .. }
            // The context's words, and the words behind them, that do not change under a body.
            | Op::WasmContext { .. }
            | Op::WasmWord { .. }
            // A struct's or an array's address, what never changes behind it, an element's place,
            // and a cast, each reads nothing that can change.
            | Op::WasmObject
            | Op::WasmTagged
            | Op::WasmImmutable { .. }
            | Op::WasmIndex { .. }
            | Op::WasmMemAt
            | Op::WasmCast { .. }
            | Op::BoolNot
            // A value's truth is the value's own, and nothing a store writes.
            | Op::Truthy
            | Op::IsNullish
            | Op::IsNullishReference
            | Op::IsInt32
            | Op::IsInteger
            | Op::TypeOfIs(_)
            | Op::IsProxy
            | Op::IsCallable
            // What a layout word is is a compare of the word. The word is another node's.
            | Op::ShapeIs(_)
            | Op::SameBits
            | Op::TagInt32
            | Op::TagBool
            | Op::BoolToInt32
            | Op::UntagToInt32
            | Op::UntagToFloat64
            | Op::Int32ToFloat64
            | Op::Uint32ToFloat64
            | Op::Float64ToInt32
            | Op::Float64Add
            | Op::Float64Sub
            | Op::Float64Mul
            | Op::Float64Div
            | Op::Float64LessThan
            | Op::Float64LessThanOrEqual
            | Op::Float64Equal
            | Op::Float64Sqrt
            | Op::Float64Abs
            | Op::Float64Floor
    )
}

impl Effects {
    /// In [`Effects::widens`], a smi run can become one of numbers held as values.
    pub(crate) const WIDENS_NUMBER: u8 = 1;
    /// A smi run can become a double run of doubles' own bits.
    pub(crate) const WIDENS_DOUBLE: u8 = 2;
    /// A smi, number or double run can become a value one.
    pub(crate) const WIDENS_VALUE: u8 = 4;
    /// A packed run can become a holey one.
    pub(crate) const WIDENS_HOLEY: u8 = 8;
    /// A run of numbers held as values can become a double run of raw bits.
    pub(crate) const WIDENS_NUMBERS_DOUBLE: u8 = 16;
    /// Beside [`Effects::WIDENS_DOUBLE`], a known number makes a run a double one.
    ///
    /// A `Number` store ([`Admit::Double`]) or an up-front widening, where a kind
    /// check is worth narrowing (`hoist`).
    ///
    /// [`Admit::Double`]: super::graph::Admit::Double
    pub(crate) const WIDENS_TO_DOUBLE: u8 = 32;
    /// Any of them.
    pub(crate) const WIDENS_ANY: u8 = 31;

    /// Whether it can write an element of a dense run at all, numbers included.
    #[must_use]
    pub(crate) fn writes_any_elements(&self) -> bool {
        self.writes_elements || self.writes_numbers
    }

    /// Whether a kind check of `mask` stands past a node widening kinds these ways.
    ///
    /// Asked of one node by `loads`, and of a loop's together by `hoist`.
    #[must_use]
    pub(crate) fn keeps_kind(&self, mask: u32) -> bool {
        use crate::layout::{
            ELEMENTS_HOLEY, ELEMENTS_HOLEY_BIT, ELEMENTS_PACKED, ELEMENTS_PACKED_DOUBLE,
            ELEMENTS_PACKED_NUMBER, ELEMENTS_PACKED_SMI,
        };
        let allows = |kind: u32| mask & (1 << kind) != 0;
        let widens = |way: u8| self.widens & way != 0;
        (ELEMENTS_PACKED_SMI..=ELEMENTS_HOLEY)
            .filter(|&kind| allows(kind))
            .all(|kind| {
                // Smis, numbers held as values, doubles' own bits, values.
                let class = (kind - ELEMENTS_PACKED_SMI) / 2;
                let holey = kind & ELEMENTS_HOLEY_BIT;
                let to_number = !widens(Self::WIDENS_NUMBER)
                    || class != 0
                    || allows(ELEMENTS_PACKED_NUMBER + holey);
                let to_double = !widens(Self::WIDENS_DOUBLE)
                    || class != 0
                    || allows(ELEMENTS_PACKED_DOUBLE + holey);
                let numbers_raw = !widens(Self::WIDENS_NUMBERS_DOUBLE)
                    || class != 1
                    || allows(ELEMENTS_PACKED_DOUBLE + holey);
                let to_value =
                    !widens(Self::WIDENS_VALUE) || class == 3 || allows(ELEMENTS_PACKED + holey);
                let to_holey = !widens(Self::WIDENS_HOLEY) || holey != 0 || allows(kind + 1);
                to_number && to_double && numbers_raw && to_value && to_holey
            })
    }

    /// What either of two does, every write, move, widening and call of both.
    #[must_use]
    pub const fn joined(self, other: Self) -> Self {
        Self {
            writes_field: self.writes_field || other.writes_field,
            writes_scope: self.writes_scope || other.writes_scope,
            writes_elements: self.writes_elements || other.writes_elements,
            writes_numbers: self.writes_numbers || other.writes_numbers,
            moves_runs: self.moves_runs || other.moves_runs,
            widens: self.widens | other.widens,
            writes_typed: self.writes_typed || other.writes_typed,
            calls: self.calls || other.calls,
            deopts: self.deopts || other.deopts,
            allocates: self.allocates || other.allocates,
            reshapes: self.reshapes || other.reshapes,
            machine_call: self.machine_call || other.machine_call,
            interrupts: self.interrupts || other.interrupts,
        }
    }

    /// Reads nothing, writes nothing, cannot leave.
    pub const PURE: Self = Self {
        writes_field: false,
        writes_scope: false,
        writes_elements: false,
        writes_numbers: false,
        moves_runs: false,
        widens: 0,
        writes_typed: false,
        calls: false,
        deopts: false,
        allocates: false,
        reshapes: false,
        machine_call: false,
        interrupts: false,
    };

    /// What this op does. Exhaustive on purpose, a new op has to answer.
    #[must_use]
    pub fn of(op: &Op) -> Self {
        match op {
            // A leaf shim in the code, and nothing else, see `machine_call`.
            Op::StrictEqual { content: true } | Op::SameValue | Op::StrictEqualCanonical { .. } | Op::TypeOf | Op::StringLessThan { .. } => {
                Self { machine_call: true, ..Self::PURE }
            }
            // The same leaf shim for two strings, and it leaves for a pair `==` would convert.
            Op::TextOrReferenceEqual => Self { machine_call: true, deopts: true, ..Self::PURE },
            // A bigint's cell never changes once made, nor moves. Nor does a string's length.
            Op::StrictEqual { content: false } | Op::TypeName(_) | Op::BigIntLessThan { .. } | Op::BigIntSign | Op::Truthy => Self::PURE,
            // What an object was made as is its own for life, the bits read with the tag too.
            Op::DataIs { .. } => Self::PURE,
            // A trap leaves the body. Nothing is moved across it, or lifted out of a loop with it.
            Op::TrapIf { .. } => Self { deopts: true, ..Self::PURE },
            // A load can trap, and is kept where it is for it. A store writes the memory too. A
            // slot's test reads a table a call may change, kept where it is.
            Op::WasmLoad { .. } | Op::WasmSlotBody { .. } => Self { deopts: true, ..Self::PURE },
            Op::WasmStore { .. } => Self { writes_typed: true, deopts: true, ..Self::PURE },
            // A null check leaves as a trap does. The barrier writes the cage's bits, in its place.
            Op::WasmNonNull { .. } => Self { deopts: true, ..Self::PURE },
            Op::WasmBarrier => Self { writes_typed: true, deopts: true, ..Self::PURE },
            // Two of them are two structs, never merged, and kept where the room was made.
            Op::WasmStructNew { .. } | Op::WasmArrayNew { .. } => Self { allocates: true, writes_typed: true, deopts: true, ..Self::PURE },
            Op::WasmObject | Op::WasmTagged | Op::WasmImmutable { .. } | Op::WasmIndex { .. } | Op::WasmMemAt | Op::WasmCast { .. } => Self::PURE,
            Op::WasmCall { .. } | Op::WasmCallIndirect { .. } | Op::WasmShim { .. } | Op::WasmGc { .. } | Op::WasmCallRef { .. } | Op::WasmRoom { .. } | Op::WasmArrayRoom { .. } | Op::WasmCatch { .. } => Self { calls: true, ..Self::PURE },
            // Read where they are, right after the call and the clause's choice they belong to. A
            // leave is a trap's kind of way out.
            Op::WasmCaught | Op::WasmCaughtValue { .. } | Op::WasmLeave => Self { deopts: true, ..Self::PURE },
            Op::WasmContext { .. }
            | Op::WasmWord { .. }
            | Op::WasmInt { .. }
            | Op::WasmCompare { .. }
            | Op::WasmConvert(_)
            | Op::WasmFloat { .. }
            | Op::WasmFloatCompare { .. }
            | Op::Int64Constant(_)
            | Op::Float32Constant(_)
            | Op::V128Constant(_)
            | Op::WasmVector(_)
            | Op::Int32Below
            | Op::Uint32Rem
            | Op::Select => Self::PURE,
            Op::WasmParam { .. }
            | Op::Parameter(_)
            | Op::Receiver
            | Op::Constant(_)
            | Op::Int32Constant(_)
            | Op::Float64Constant(_)
            | Op::AddressConstant { .. }
            | Op::Kept(_)
            | Op::Phi
            | Op::Int32Add
            | Op::Int32Sub
            | Op::Int32Mul
            | Op::Int32MulZero
            | Op::Int32Rem
            | Op::Int32Neg
            | Op::Int32And
            | Op::Int32Or
            | Op::Int32Xor
            | Op::Int32Shl
            | Op::Int32Shr
            | Op::Int32ShrLogical
            | Op::Float64Add
            | Op::Float64Sub
            | Op::Float64Mul
            | Op::Float64Div
            | Op::Int32LessThan
            | Op::Int32Equal
            | Op::BoolNot
            | Op::IsNullish
            | Op::IsNullishReference
            | Op::IsInt32
            | Op::IsInteger
            | Op::TypeOfIs(_)
            | Op::IsProxy
            | Op::IsCallable
            // Reads the witness and a layout, which the next `ForInStart` and the next reshape
            // change, neither numbered nor lifted, and in no list that would.
            | Op::ForInHolds
            | Op::Float64LessThan
            | Op::Float64LessThanOrEqual
            | Op::Float64Equal
            | Op::TagInt32
            | Op::TagFloat64
            | Op::TagFloat64Bits
            // Where a record is, records never move.
            | Op::ObjectAddress
            | Op::Float64Sqrt
            | Op::Float64Abs
            | Op::Float64Floor
            | Op::Float64Ceil
            | Op::Float64Trunc
            | Op::Float64Min
            | Op::Float64Max
            | Op::Int32AddWrapped
            | Op::Float64ToInt32
            | Op::Int32SubWrapped
            | Op::Int32MulWrapped
            | Op::Int32ToFloat64
            | Op::Uint32ToFloat64
            | Op::TagBool
            | Op::BoolToInt32
            // An unboxing of a value its check proved never leaves, so it is listed with the
            // checks.
            | Op::UntagToInt32
            | Op::UntagToFloat64
            | Op::LoadLength
            | Op::ShapeIs(_)
            // Safe because the object has been checked to be one, which is its own node.
            | Op::LoadShape
            | Op::FrameLoad { .. }
            | Op::OsrFrame
            | Op::OsrScope
            | Op::OsrGenerator
            | Op::OsrArguments
            // Nothing a body can do writes the arguments its caller left, or which function it is.
            | Op::LoadArg { .. }
            | Op::ArgumentsAddress
            | Op::LoadCallee
            | Op::ArgumentCount
            | Op::NewTarget
            // A function's scope never changes once it is made, nor a scope's parent, nor its body,
            // nor where a scope's values are.
            | Op::ClosureScope
            | Op::CodeOf
            | Op::ParentScope
            | Op::ScopeValues { .. }
            // A captured variable changes at a `StoreScopeVar` or a call, which nothing moves its
            // reads across.
            | Op::ScopeVar { .. }
            | Op::ConstructAnswer
            | Op::SameBits
            // Safe because [`Op::CheckElementsKind`] established the run, and `moves_runs` says
            // when that stops being true.
            | Op::LoadElements
            | Op::LoadElement { .. }
            | Op::LoadDoubleElement { hole: Hole::Never | Hole::Nan, .. }
            // Safe because [`Op::TypedRun`] established the run, and nothing but a call or a
            // collection moves it, which the builder and `hoist` answer for.
            | Op::TypedLength
            // Set once, when the class is made.
            | Op::Initializer
            // A bound function's parts are fixed when it is made.
            | Op::BoundThis { .. }
            // A window moves only where a buffer does, which is inside a call.
            | Op::ViewWindow
            | Op::ViewBase
            | Op::ViewLength
            // A count changes only at a write to the collection, and its reads are neither moved
            // nor merged.
            | Op::CollectionSize
            // As a count, the place a step left, read where the step is.
            | Op::TableValue
            | Op::LoadTyped { .. }
            | Op::LoadRaw { .. } => Self::PURE,

            // A check answers nothing and leaves where it fails, which is the whole of its effect,
            // it does not write, so a load remembered before it is still good after it.
            Op::CheckInt32
            | Op::CheckNumber
            | Op::NumberOrOddballToFloat64 { .. }
            | Op::CheckObject
            | Op::CheckFieldType { .. }
            | Op::CheckNotObject
            | Op::CheckShapes(_)
            | Op::CheckGeneration(_)
            | Op::CheckNameEpoch(_)
            | Op::CheckBounds
            | Op::CheckElementsKind { .. }
            | Op::CheckNotHole
            | Op::LoadDoubleElement { hole: Hole::Leaves, .. }
            | Op::CheckDetectable
            // A field past the object's own values may need its block grown, so the op can leave.
            | Op::LoadField { .. }
            | Op::LoadFieldOf { .. }
            // It leaves where the layout is none it knows, or the layout's base.
            | Op::LoadPolymorphic { .. }
            | Op::LoadByBase { .. }
            // It leaves where a side is not an object, `null` or `undefined`.
            | Op::ReferenceEqual
            // It leaves where the left side's layout is none its cases name.
            | Op::InstanceIs { .. }
            // It leaves where the object is not an array, or not a collection of the kind.
            | Op::CheckArray
            | Op::CheckCollection { .. }
            | Op::CheckString
            | Op::CheckTypedView { .. }
            // It leaves for a negative index.
            | Op::LoadElementHoley { .. }
            | Op::CheckCode { .. }
            | Op::CheckCallee { .. }
            | Op::CheckClosure { .. }
            | Op::CheckReference
            | Op::CheckIdentity
            | Op::CheckDate
            | Op::IsArray
            // It leaves for an object with a side-table slot, which may be a callable proxy.
            | Op::TypeOfTag { .. }
            | Op::CheckHoleFill { .. }
            | Op::CheckNoElements
            // Where the receiver is not an array, or the length has outgrown a positive
            // thirty-two-bit integer.
            | Op::ArrayLength
            | Op::CheckPlain
            | Op::CheckTrue
            // It leaves where the array is not a view of its kind. Its call out is a leaf that
            // keeps every register, so it is not a `machine_call`, see [`Op::TypedRun`].
            | Op::TypedRun { .. }
            | Op::CheckedFloat64ToInt32
            | Op::Int32ExactShift(_)
            // It leaves for anything that is not a number, and the second for a number that is no
            // integer below 2^32.
            | Op::TruncateToInt32
            | Op::IntegerToInt32 { .. }
            | Op::SoftDeopt => Self { deopts: true, ..Self::PURE },
            // It calls the engine and leaves the body. Its frame's words are read, as a
            // hand-back's.
            Op::Suspend { .. } => Self { calls: true, machine_call: true, ..Self::PURE },

            Op::StoreField { .. } => Self { writes_field: true, deopts: true, ..Self::PURE },
            // As `AddField` as well where any case adds, a new layout, and a run grown out of line.
            Op::StorePolymorphic { cases } => {
                let adds = cases.iter().any(|case| case.adds());
                Self { writes_field: true, deopts: true, reshapes: adds, allocates: adds, ..Self::PURE }
            }
            Op::StoreScopeVar { .. } => Self { writes_scope: true, ..Self::PURE },
            // Its out-of-line path makes a wrapper, a call, as far as registers are concerned, and
            // an allocation.
            Op::CoerceThis { .. } => Self { allocates: true, machine_call: true, ..Self::PURE },
            // Two strings joined. No conversion runs, so nothing known about any object is lost.
            Op::Runtime(
                crate::opt::graph::RuntimeCall::JoinStrings { .. }
                | crate::opt::graph::RuntimeCall::NumberToString
                | crate::opt::graph::RuntimeCall::StringToNumber
                | crate::opt::graph::RuntimeCall::UnitString
                | crate::opt::graph::RuntimeCall::ObjectOf
                | crate::opt::graph::RuntimeCall::StringSearch { .. }
                | crate::opt::graph::RuntimeCall::StringSearchFrom { .. }
                | crate::opt::graph::RuntimeCall::StringSlice { .. }
                | crate::opt::graph::RuntimeCall::StringSplit
                | crate::opt::graph::RuntimeCall::ChangeCase { .. }
                | crate::opt::graph::RuntimeCall::BigIntArithmetic { .. },
            ) => Self { allocates: true, machine_call: true, ..Self::PURE },
            // A count kept by the engine, nothing the program could see, never moved or merged.
            Op::Runtime(crate::opt::graph::RuntimeCall::KeyedCensus { .. }) => Self { machine_call: true, writes_scope: true, ..Self::PURE },
            // A collection's step, the iterator is the only thing it writes, and a `[key, value]`
            // is made fresh. Never moved or merged, each moves an iterator of its own.
            Op::Runtime(crate::opt::graph::RuntimeCall::TableStep { .. }) => {
                Self { allocates: true, machine_call: true, ..Self::PURE }
            }
            // A collection made empty, an object and nothing the program could see, of its own each
            // time.
            Op::Runtime(crate::opt::graph::RuntimeCall::NewCollection { .. }) => Self { allocates: true, machine_call: true, ..Self::PURE },
            // A bound function of a plain closure, whose `length` and `name` are its own slots, so no
            // program runs, of its own each time.
            Op::Runtime(crate::opt::graph::RuntimeCall::Bind { .. }) => Self { allocates: true, machine_call: true, ..Self::PURE },
            // An object of the prototype's empty layout, or the throw, and no program runs.
            Op::Runtime(crate::opt::graph::RuntimeCall::ObjectCreate) => Self { allocates: true, machine_call: true, ..Self::PURE },
            // A generator made, of its function's `prototype`, a data property that cannot be made
            // an accessor, so no program runs behind the read, and nothing the program could see.
            Op::Runtime(crate::opt::graph::RuntimeCall::NewGenerator { .. }) => Self { allocates: true, machine_call: true, ..Self::PURE },
            // A collection's lookup and write are leaf calls touching only its own table, never
            // moved or merged.
            Op::Runtime(
                crate::opt::graph::RuntimeCall::TableGet
                | crate::opt::graph::RuntimeCall::TableHas { .. }
                | crate::opt::graph::RuntimeCall::TableSet { .. }
                | crate::opt::graph::RuntimeCall::TableDelete,
            ) => Self { machine_call: true, ..Self::PURE },
            // It changes the object's layout, so every remembered load goes, and may grow its
            // block, which can collect.
            Op::AddField { .. } => Self { writes_field: true, reshapes: true, allocates: true, ..Self::PURE },
            Op::StoreElement { admit, numbers: false, .. } => Self { writes_elements: true, widens: admit.widens(), ..Self::PURE },
            Op::StoreElement { admit, numbers: true, .. } => Self { writes_numbers: true, widens: admit.widens(), ..Self::PURE },
            Op::StoreDoubleElement => Self { writes_numbers: true, ..Self::PURE },
            // The kind byte, which only a kind check reads, and, made a double run, the words in
            // place, which hold the same numbers.
            Op::WidenToNumbers { raw: false } => Self { widens: Self::WIDENS_NUMBER, ..Self::PURE },
            Op::WidenToNumbers { raw: true } => Self { widens: Self::WIDENS_DOUBLE | Self::WIDENS_NUMBERS_DOUBLE | Self::WIDENS_TO_DOUBLE, ..Self::PURE },
            // It writes the run, may move it (growing it out of line) and widen its kind, and
            // leaves.
            Op::ArrayPush { numbers, doubles, .. } | Op::StoreElementAppend { numbers, doubles, .. } => {
                // Without double runs a number widens a smi run to one of numbers held as values.
                let numbers = match (*numbers, *doubles) {
                    (false, _) => 0,
                    (true, true) => widens_numbers(),
                    (true, false) => Self::WIDENS_NUMBER,
                };
                Self { writes_elements: true, moves_runs: true, widens: numbers | Self::WIDENS_VALUE, deopts: true, ..Self::PURE }
            }
            // A run made shorter takes no kind it did not admit.
            Op::ArrayPop { .. } | Op::ArrayShift { .. } => Self { writes_elements: true, moves_runs: true, deopts: true, ..Self::PURE },
            Op::StoreTyped { .. } | Op::StoreRaw { .. } => Self { writes_typed: true, ..Self::PURE },
            // It moves the iterator's place, which only a step and the value after it read, and
            // leaves before it does.
            Op::TableNext { .. } => Self { deopts: true, ..Self::PURE },
            // The iterator's payload, which only a step reads, and a table made out of line in the
            // runs' cage, which never collects.
            Op::WalkTable => Self { allocates: true, ..Self::PURE },
            // Two cells from the holes, refilled out of line where the engine may collect, and a
            // leave for a call of more arguments than it keeps.
            Op::MakeGenerator { .. } => Self { allocates: true, ..Self::PURE },

            // A call runs a program, so only facts about values survive.
            Op::CharCodeAt { in_bounds: false } | Op::CodePointAt { in_bounds: false } | Op::StringUnits | Op::StringUnitCount | Op::StringProbe => Self::PURE,
            // The bet on the index leaves where it is lost, as a check does.
            Op::CharCodeAt { in_bounds: true } | Op::CodePointAt { in_bounds: true } => Self { deopts: true, ..Self::PURE },
            // A load from a table that never changes, or a leave.
            Op::UnitString => Self { deopts: true, ..Self::PURE },
            // A byte read, and a leave where it is set.
            Op::CheckValid { .. } | Op::Checkpoint | Op::CheckNotDebugging | Op::CheckFastAccepted => Self { deopts: true, ..Self::PURE },
            // A leaf call into C, it keeps no caller-saved register, and touches nothing else.
            Op::Float64Call { .. } => Self { machine_call: true, ..Self::PURE },
            // A host's leaf call changes only the host's own state, never merged, moved or left out
            // ([`value_pure`]).
            Op::CallFast { .. } | Op::Float64EngineCall { .. } => Self { machine_call: true, ..Self::PURE },
            // A read of the receiver's class and word, and a leave where the class is not the
            // brand.
            Op::HostWord { .. } | Op::ProxyHandler => Self { deopts: true, ..Self::PURE },
            Op::ProxyTarget => Self::PURE,
            // A field widened out of line, whose call keeps every register it touches, no value the
            // program can read changes, and the body leaves where the widening took a fact it held.
            Op::FitField { .. } => Self { deopts: true, ..Self::PURE },
            // A promise, not a check, nothing runs.
            Op::KnownLayout { .. } => Self::PURE,
            // What the name lookup before it left in the world, it stays in its place after that
            // call, which is what a write to state is.
            Op::NameReceiver => Self { writes_field: true, ..Self::PURE },
            // An object made from the window, its refill calls out, keeping every register. A scope
            // from its cage's hole, the same.
            Op::NewObject { .. } | Op::NewPromise { .. } | Op::NewClosure { .. } | Op::NewArray { .. } | Op::NewSharedArray { .. } | Op::NewScope { .. } => {
                Self { allocates: true, ..Self::PURE }
            }
            // A date's time value, a read of its payload, which only `setTime` and the other
            // setters write, calls, after which nothing is known.
            Op::DateValue => Self::PURE,
            // A leaf that reads the date, the zone and the engine's cache of both, and changes
            // nothing a load reads.
            Op::Runtime(crate::opt::graph::RuntimeCall::DateField { .. }) => Self { machine_call: true, ..Self::PURE },
            // Reads of a layout and two world words stay put, a call between them able to disarm
            // the protector.
            Op::PlainPromise { .. } | Op::PlainResolve { .. } => Self::PURE,
            // A generator's own flags and window, which no load of the program's reads, kept where
            // it is, and nothing known lost.
            Op::GeneratorStepped => Self { writes_field: true, ..Self::PURE },
            // The run of an array nothing else has seen, written, and grown out of line where a
            // spread filled it, no load of any other object's elements can have changed.
            Op::AppendLiteral => Self { writes_elements: true, moves_runs: true, widens: widens_any(), allocates: true, ..Self::PURE },
            // An array made, or a leave where its length is not one generated code makes.
            Op::NewArrayOfLength { .. } | Op::RestArray { .. } | Op::CloneArray { .. } => Self { allocates: true, deopts: true, ..Self::PURE },
            Op::LoadMegamorphic { .. }
            | Op::HasMegamorphic { .. }
            | Op::HasKeyed { .. }
            | Op::HasOwn { .. }
            | Op::LoadKeyed { .. }
            | Op::StoreKeyed { .. }
            | Op::StoreMegamorphic { .. }
            | Op::StoreArrayLength { .. }
            | Op::Runtime(_)
            | Op::CallJs { .. }
            | Op::Invoke { .. }
            | Op::CallNative { .. }
            | Op::CallSpec { .. }
            | Op::CallWasm { .. }
            | Op::GeneratorResume { .. }
            | Op::GeneratorNext { .. }
            | Op::AsyncGeneratorNext { .. }
            | Op::SuperConstruct { .. }
            | Op::Construct { .. }
            | Op::ConstructCall { .. }
            | Op::ConstructFor { .. } => {
                Self {
                    writes_field: true,
                    writes_scope: true,
                    writes_elements: true,
                    writes_numbers: false,
                    moves_runs: true,
                    widens: widens_any(),
                    writes_typed: true,
                    calls: true,
                    deopts: true,
                    allocates: true,
                    reshapes: true,
                    machine_call: true,
                    interrupts: false,
                }
            }

            Op::Deopt { .. } => Self { deopts: true, ..Self::PURE },
            // Both cold outlines save caller-clobbered registers and publish a GC call site.
            // They are not ordinary machine calls that need allocator spills on the hot path.
            Op::Poll | Op::TierPoll { .. } => Self { interrupts: true, deopts: true, ..Self::PURE },
        }
    }
}

/// Every way a kind can widen, none into a double run where there are none.
#[must_use]
pub(crate) fn widens_any() -> u8 {
    if crate::layout::raw_doubles() {
        Effects::WIDENS_ANY
    } else {
        Effects::WIDENS_NUMBER | Effects::WIDENS_VALUE | Effects::WIDENS_HOLEY
    }
}

/// The ways a number can widen a smi run where nothing says which.
///
/// To a run of values, and to a double one only where raw doubles are on
/// ([`layout::raw_doubles`]).
///
/// [`layout::raw_doubles`]: crate::layout::raw_doubles
#[must_use]
pub(crate) fn widens_numbers() -> u8 {
    if crate::layout::raw_doubles() {
        Effects::WIDENS_NUMBER | Effects::WIDENS_DOUBLE
    } else {
        Effects::WIDENS_NUMBER
    }
}
