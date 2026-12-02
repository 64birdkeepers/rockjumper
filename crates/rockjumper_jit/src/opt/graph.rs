// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The graph the optimizer reasons over, blocks of nodes in static single assignment.
//!
//! A node is a value and carries its own representation and type.

use std::fmt;

/// Which block, by index into [`Graph::blocks`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BlockId(
    /// The index.
    pub u32,
);

/// A node, by index into [`Graph::nodes`], so a value is one `u32` wherever mentioned.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(
    /// The index.
    pub u32,
);

/// Resolves an acyclic batch of replacements once, indexed by node id.
///
/// Invalid ids or cycles keep the bounded resolver, so a malformed batch never runs unbounded.
fn resolved_replacements(
    replaced: &std::collections::BTreeMap<NodeId, NodeId>,
    nodes: usize,
) -> Option<Vec<NodeId>> {
    if replaced
        .iter()
        .any(|(from, to)| from.0 as usize >= nodes || to.0 as usize >= nodes)
    {
        return None;
    }
    let len = replaced
        .last_key_value()
        .map_or(0, |(node, _)| node.0 as usize + 1);
    let mut resolved = vec![NodeId(u32::MAX); len];
    let mut state = vec![0_u8; len];
    for (&from, &to) in replaced {
        if from != to {
            resolved[from.0 as usize] = to;
            state[from.0 as usize] = 1;
        }
    }
    let mut path = Vec::new();
    for &from in replaced.keys() {
        if state[from.0 as usize] != 1 {
            continue;
        }
        path.clear();
        let mut at = from;
        let answer = loop {
            match state.get(at.0 as usize) {
                Some(1) => {
                    state[at.0 as usize] = 2;
                    path.push(at);
                    at = resolved[at.0 as usize];
                }
                Some(2) => return None,
                Some(3) => break resolved[at.0 as usize],
                _ => break at,
            }
        };
        for &id in &path {
            resolved[id.0 as usize] = answer;
            state[id.0 as usize] = 3;
        }
    }
    Some(resolved)
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// How the bits of a value are laid out.
///
/// The verifier checks every input against what its op wants, so a mismatch is a builder bug.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Repr {
    /// A boxed `Value`, what the interpreter's frame holds and what a shim takes.
    Tagged,
    /// A machine address in a general register, never a JavaScript value.
    Address,
    /// A thirty-two-bit signed integer in the low word, the high word zero.
    Int32,
    /// A double in a float register.
    Float64,
    /// Zero or one in the low word.
    Bool,
    /// No value at all, a store, a check, a jump.
    None,
    /// A WebAssembly `i64` in a general register (`CompilationTier::Wasm` only).
    Int64,
    /// A WebAssembly `f32`, a single in the low half of a float register.
    Float32,
    /// A WebAssembly `v128`, a whole vector register or a two-word frame slot.
    ///
    /// A callee keeps only the low half of v8 to v15, so only a register no call keeps holds one.
    V128,
}

impl Repr {
    /// Whether this representation lives in a float register, a vector's included.
    #[must_use]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::Float64 | Self::Float32 | Self::V128)
    }

    /// Whether it is a whole vector register's, moved and spilled as sixteen bytes.
    #[must_use]
    pub(crate) const fn is_vector(self) -> bool {
        matches!(self, Self::V128)
    }
}

/// What is known about a value's contents, which folding and specialization read.
///
/// Every point here is one some pass branches on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Type {
    /// Nothing is known.
    Any,
    /// A number, of either representation.
    Number,
    /// A number that is a thirty-two-bit integer.
    Int32,
    /// A boolean.
    Bool,
    /// A string.
    String,
    /// An object, of any layout.
    Object,
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// Unreachable, what a branch that cannot be taken leaves behind.
    Never,
}

impl Type {
    /// The meet at a join, what is still true of both.
    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Never, held) | (held, Self::Never) => held,
            (a, b) if a == b => a,
            (Self::Int32, Self::Number) | (Self::Number, Self::Int32) => Self::Number,
            _ => Self::Any,
        }
    }

    /// Whether every value of this type is a number the machine can add without boxing.
    #[must_use]
    pub fn is_number(self) -> bool {
        matches!(self, Self::Number | Self::Int32)
    }

    /// Whether a value of this type may be a number that is no int32.
    #[must_use]
    pub fn may_be_double(self) -> bool {
        matches!(self, Self::Number | Self::Any)
    }
}

/// How an element store can widen its run's kind ([`Op::StoreElement`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[non_exhaustive]
pub enum Admit {
    /// No way, every kind the check lets through takes the value as it is.
    None,
    /// A number makes a smi run one of numbers, by its kind byte alone.
    Number,
    /// A number into a raw double run, the engine choosing out of line.
    Double,
    /// Anything, a smi, number or double run becomes one of values.
    Value,
}

impl Admit {
    /// The ways a store of this kind can widen a run's kind.
    #[must_use]
    pub(crate) fn widens(self) -> u8 {
        use crate::opt::effects::Effects;
        match self {
            Self::None => 0,
            Self::Number => Effects::WIDENS_NUMBER,
            Self::Double => {
                Effects::WIDENS_NUMBER | Effects::WIDENS_DOUBLE | Effects::WIDENS_TO_DOUBLE
            }
            Self::Value => crate::opt::effects::widens_numbers() | Effects::WIDENS_VALUE,
        }
    }
}

/// One base a [`Op::LoadByBase`] reads under, and the field's slot in its layouts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BaseCase {
    /// The base, the root layout every layout of the constructor's line grows from.
    pub base: u32,
    /// The slots the records of the base's line hold themselves ([`layout::slot_place`]).
    ///
    /// [`layout::slot_place`]: crate::layout::slot_place
    pub capacity: crate::layout::Capacity,
    /// The field's slot in every layout grown from the base.
    pub slot: u32,
}

/// One layout a polymorphic property read knows, and where the value is under it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FieldCase {
    /// The layout the receiver is compared with.
    pub shape: u32,
    /// The slots `shape`'s records hold themselves ([`layout::slot_place`]).
    ///
    /// [`layout::slot_place`]: crate::layout::slot_place
    pub capacity: crate::layout::Capacity,
    /// The slot the value is in under that layout.
    pub slot: u32,
    /// The prototype the value is on, or `u32::MAX` where it is the receiver's own.
    pub holder: u32,
}

impl FieldCase {
    /// The `holder` of a value that is the receiver's own.
    pub const OWN: u32 = u32::MAX;
    /// The name is nowhere on the chain, so the read answers `undefined`.
    pub const ABSENT: u32 = u32::MAX - 1;
}

/// One layout a polymorphic property write knows, the slot under it and the layout after.
///
/// [`StoreCase::STAY`] where the slot is already the object's own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StoreCase {
    /// The layout the object is compared with.
    pub shape: u32,
    /// The slots `shape`'s records hold themselves, and so the layout's it leads to.
    pub capacity: crate::layout::Capacity,
    /// The slot the value goes into under that layout.
    pub slot: u32,
    /// The layout the object has after the write, or [`StoreCase::STAY`].
    pub to: u32,
}

impl StoreCase {
    /// The `to` of a write that leaves the object's layout as it is.
    pub const STAY: u32 = u32::MAX;

    /// Whether the write adds the name, changing the object's layout.
    #[must_use]
    pub fn adds(self) -> bool {
        self.to != Self::STAY
    }
}

/// What [`Op::DataIs`] asks beyond the data tag.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DataAlso {
    /// Nothing more.
    Nothing,
    /// The data word is this, as a table's kind.
    WordIs(u32),
    /// The data word has these bits set, as an iterator over a set.
    WordHas(u32),
    /// The data word has none of these bits, as an iterator over a map.
    WordLacks(u32),
    /// The payload's top sixteen bits are this value tag's, as a wrapper's held string.
    PayloadTag(u64),
    /// The payload is a number, a wrapper holding no singleton, string, symbol or bigint.
    PayloadNumber,
}

/// What a node does, one flat vocabulary typed by [`Repr`].
///
/// An operation not here is an [`Op::Runtime`] call.
#[derive(Clone, PartialEq, Debug)]
pub enum Op {
    /// A parameter of the body, by index.
    Parameter(u32),
    /// The receiver the activation was entered with.
    Receiver,
    /// A constant's bits, already boxed.
    Constant(u64),
    /// A thirty-two-bit constant, unboxed.
    Int32Constant(i32),
    /// A WebAssembly `i64`'s constant ([`Repr::Int64`]).
    Int64Constant(i64),
    /// A WebAssembly `f32`'s constant ([`Repr::Float32`]), kept in a float register's low half.
    Float32Constant(f32),
    /// A `v128` constant, its bits [`Graph::vectors`]' entry, loaded from the code's literals.
    V128Constant(u32),
    /// A double constant, unboxed.
    Float64Constant(f64),
    /// A value that came from a predecessor, one input per predecessor, in the block's order.
    Phi,

    // Arithmetic on checked operands. The overflowing forms deopt, `Float64` never does.
    /// `a + b` on two integers, leaving on overflow.
    Int32Add,
    /// `a - b` on two integers, leaving on overflow.
    Int32Sub,
    /// `a * b` on two integers, leaving on overflow and where the product is `-0`.
    Int32Mul,
    /// `a % b` on two integers, the machine's remainder.
    ///
    /// Hands back for a zero divisor or a `-0` answer, which also covers the one overflow.
    Int32Rem,
    /// `a % b` on two words read as unsigned, an unsigned word below `b`.
    ///
    /// The divisor is a constant other than zero, so it never hands back.
    Uint32Rem,
    /// `-a` on an integer, handing back for `-0` and for the smallest integer's overflow.
    Int32Neg,
    /// `a + b` on two doubles.
    Float64Add,
    /// `a - b` on two doubles.
    Float64Sub,
    /// `a * b` on two doubles.
    Float64Mul,
    /// `a / b` on two doubles.
    Float64Div,

    // Bitwise, on two integers, none of which can overflow.
    /// `a & b` on two integers.
    Int32And,
    /// `a | b` on two integers.
    Int32Or,
    /// `a ^ b` on two integers.
    Int32Xor,
    /// `a << b` on two integers, the count masked to five bits.
    Int32Shl,
    /// `a >> b` on two integers, the sign kept and the count masked to five bits.
    Int32Shr,
    /// `>>>` as the bits it answers, an unsigned word ([`Op::Uint32ToFloat64`] for the number).
    Int32ShrLogical,

    // Comparisons, answering a boolean.
    /// `a < b` on two integers.
    Int32LessThan,
    /// Whether the first word is below the second as unsigned integers.
    Int32Below,
    /// Whether two integers are equal.
    Int32Equal,
    /// One of two words by a condition, as a `csel` or `cmov`.
    ///
    /// Inputs are the condition, a [`Repr::Bool`], then the two words.
    Select,
    /// `a < b` on two doubles, false where either is `NaN`.
    Float64LessThan,
    /// `a <= b` on two doubles, its own node since negating `b < a` is wrong for `NaN`.
    Float64LessThanOrEqual,
    /// `a == b` on two doubles, false where either is `NaN`.
    Float64Equal,

    /// `!b`, on a boolean.
    BoolNot,
    /// What a value is worth as a condition, taking its input as it is.
    ///
    /// Answers a [`Repr::Bool`], every tag in place. A bigint never hands back, which keeps joins
    /// decidable.
    Truthy,
    /// `x == null`, true of exactly `undefined` and `null`, a subtract and an unsigned compare.
    IsNullish,
    /// [`Op::IsNullish`] of an object field's value, one tag bit.
    IsNullishReference,
    /// Whether a boxed value is a thirty-two-bit integer, by its tag.
    IsInt32,
    /// `Number.isInteger`, by the value's bits alone, with no conversion.
    IsInteger,
    /// Whether a `for…in` step may take its name without asking.
    ///
    /// The engine's witness (`World::for_in`) must cover these names and this subject's layout.
    ForInHolds,
    /// `typeof value === name` for a primitive's name, a tag test.
    ///
    /// `name` counts `undefined`, `object`, `boolean`, `number`, `string`, `symbol`, `bigint` and
    /// `function` from zero. It never leaves.
    TypeOfIs(u8),
    /// `a == b` on objects, `null` and `undefined`, with no coercion.
    ///
    /// Leaves where either is anything else.
    ReferenceEqual,
    /// `a == b` on two strings, by content, a string and `null` or `undefined`, or as
    /// [`Op::ReferenceEqual`] on two of its kinds.
    ///
    /// Leaves for any other pair, where `==` would convert a side.
    TextOrReferenceEqual,

    // Representation changes, as nodes so the builder remembers both forms of a value.
    /// A thirty-two-bit integer, boxed as the engine holds it.
    TagInt32,
    /// A double, boxed as the engine holds it.
    TagFloat64,
    /// A double as its own bits, an integral one too, for a field of numbers, whose readers take
    /// either form.
    TagFloat64Bits,
    /// A thirty-two-bit integer as the double it is exactly.
    Int32ToFloat64,
    /// A word as an unsigned integer, the double `>>>` answers.
    Uint32ToFloat64,
    /// A boolean kept as zero or one, tagged as `FALSE | b`.
    TagBool,
    /// A boolean as the integer `ToNumber` makes of it, a move.
    BoolToInt32,
    /// A value known to hold an integer, as that integer.
    UntagToInt32,
    /// A value known to hold a number, as the double it is.
    UntagToFloat64,
    /// `ToNumber` of a number, `undefined`, `null` or a boolean, as a double, else a leave.
    ///
    /// With `strings`, a short digit string too, as `StringToNumber`.
    NumberOrOddballToFloat64 {
        /// Whether a flat string of up to nine ASCII digits reads as its number.
        strings: bool,
    },

    // Checks that deopt where they fail, so a second one can be deleted.
    /// Leaves unless the value is a thirty-two-bit integer.
    CheckInt32,
    /// Leaves unless the value is a number.
    CheckNumber,
    /// Leaves unless the value is an object.
    CheckObject,
    /// Leaves unless the value is nullish or an object of `layout`.
    ///
    /// The interpreter's store then widens the field.
    CheckFieldType {
        /// The layout an object in the field must have, or none for any.
        layout: u32,
    },
    /// A value made to fit the field `owner` owns, before a store writes it.
    ///
    /// Out of line the engine widens the field, the body leaving only where its validity byte is
    /// set. `when` limits it to that layout.
    FitField {
        /// The layout that owns the field.
        owner: u32,
        /// The field's representation, the engine's number for it.
        rep: u8,
        /// The layout an object in the field must have, or none.
        layout: u32,
        /// The body's validity byte, which a widening that takes a fact from it sets.
        body: u32,
        /// The object's own layout the value is fitted for, or none for every layout.
        when: u32,
    },
    /// The value is an object of `layout`, as the body's dependencies promise, with no code.
    ///
    /// For passes that ask a check for it, as `hoist` does.
    KnownLayout {
        /// The layout the dependencies promise, or none for an object of any layout.
        layout: u32,
    },
    /// Leaves where the value is an object, for a key met only as a primitive.
    CheckNotObject,
    /// The receiver's layout is one of these or the body leaves.
    ///
    /// Apart from the access, so it can leave a loop that changes no layout.
    CheckShapes(Box<[u32]>),
    /// An object's layout word, loaded once.
    LoadShape,
    /// Where an object's record is, made once for the record operations it dominates.
    ///
    /// The object owns it (`ownership`), and records never move.
    ObjectAddress,
    /// A machine address known when the body is made, outside the cage.
    ///
    /// Such as a constant typed array's elements, with `owner` kept alive by the body.
    AddressConstant {
        /// The address.
        address: u64,
        /// The object whose memory the address is in, which the body keeps alive.
        owner: u32,
    },
    /// An integer constant made once and kept in a register (`kept`).
    Kept(u64),
    // `Math` functions of one instruction each.
    /// `Math.sqrt` of a double.
    Float64Sqrt,
    /// `Math.abs` of a double.
    Float64Abs,
    /// `Math.floor` of a double.
    Float64Floor,
    /// `Math.ceil` of a double, the machine's rounding toward plus infinity.
    Float64Ceil,
    /// `Math.trunc` of a double.
    Float64Trunc,
    /// `Math.min` of two doubles, the machine's, as the language orders `-0`.
    Float64Min,
    /// `Math.max` of two doubles.
    Float64Max,
    /// A `Math` function with no instruction, a call to the C function computing it.
    Float64Call {
        /// The address of the C function.
        function: u64,
    },
    /// `Math.random`, a call to the engine's C function, no frame and no boxing.
    Float64EngineCall {
        /// The address of the C function, which takes the engine first.
        function: u64,
    },
    /// A proxy's handler, its input checked to be a live proxy.
    ProxyHandler,
    /// A proxy's target, of an input [`Op::ProxyHandler`] has checked.
    ProxyTarget,
    /// Whether the input is a proxy, a boolean that never leaves.
    IsProxy,
    /// Whether the input is callable, a function or a proxy over one, a boolean that never leaves.
    IsCallable,
    /// A host object's word, its class checked to be `brand` or one extending it.
    ///
    /// Out to the interpreter where it is not (`World::host_displays`).
    HostWord {
        /// The host class the object's class must be or extend.
        brand: u32,
        /// Where that class sits in the world's table of ancestors.
        depth: u32,
        /// Whether the receiver is known to be an object already.
        object: bool,
    },
    /// A fast host call, in the engine's convention, with the receiver's word and arguments.
    ///
    /// No program runs, nothing is allocated or thrown. Where `refusable`, an
    /// [`Op::CheckFastAccepted`] after it leaves for the ordinary path.
    CallFast {
        /// The address of the host's fast function.
        function: u64,
        /// The host function's object number, which a CPU profile names a sample by.
        host: u32,
        /// How many arguments follow the receiver's word.
        arguments: u8,
        /// The arguments' [`FastKind`]s, two bits each.
        kinds: u16,
        /// Whether the first input is the receiver, whose word the function is handed.
        receiver: bool,
        /// Whether the function may refuse and send the call down the ordinary path.
        refusable: bool,
    },
    /// The fast host call before it did not refuse, else the body leaves (`Reason::Shape`).
    ///
    /// The interpreter then runs the instruction the ordinary way.
    CheckFastAccepted,
    /// An exported WebAssembly function entered directly.
    ///
    /// The arguments in the WebAssembly convention, a nonzero status thrown through `wasm_failed`.
    CallWasm {
        /// The address of the instance's context.
        context: u64,
        /// The address of the body's cell in the instance's entry table.
        entry: u64,
        /// The address of the store's count of calls running.
        running: u64,
        /// The arguments' [`FastKind`]s, two bits each, as [`Op::CallFast`] packs them.
        kinds: u16,
    },
    // Arithmetic whose low thirty-two bits alone are read, so it wraps rather than leaving, and
    // `s = (s + i) | 0` stays an `add w`.
    /// `a + b` on two integers, wrapping.
    Int32AddWrapped,
    /// `a - b` on two integers, wrapping.
    Int32SubWrapped,
    /// `a * b` on two integers, wrapping.
    Int32MulWrapped,
    /// A product the ranges keep within thirty-two bits, leaving only for `-0`.
    Int32MulZero,
    /// A double truncated as `ToInt32`, what `x | 0` means.
    ///
    /// Leaves where the machine's conversion would saturate, since there the answer differs.
    Float64ToInt32,
    /// A value cut to thirty-two bits as a bitwise operator cuts it.
    ///
    /// The input is boxed.
    TruncateToInt32,
    /// An integer's low thirty-two bits, of a whole number below 2^`bits`, else a leave.
    ///
    /// For a wrapping sum's operands (`truncate`).
    IntegerToInt32 {
        /// The magnitude below `2^bits` a double may have and still be read.
        bits: u8,
    },
    /// A site never run when compiled leaves, so the interpreter learns it first.
    SoftDeopt,
    /// The integer a double is exactly, leaving otherwise.
    CheckedFloat64ToInt32,
    /// A word divided by `2^n` exactly, a shift, leaving where low bits are set.
    Int32ExactShift(u32),
    /// `a.length` on an array, handed back where it outgrew a positive `Int32`.
    ArrayLength,
    /// The sign of a known bigint, -1, 0 or 1, from its header.
    BigIntSign,
    /// Whether a layout word is this layout, a compare.
    ShapeIs(u32),
    /// Whether a value is a plain realm promise and the realm's `Promise` is untouched.
    PlainPromise {
        /// The realm's promise layout.
        shape: u32,
        /// Whether the realm's `then` must also still be `Promise.prototype`'s.
        then_read: bool,
    },
    /// Whether `Promise.resolve(x)` only makes a fulfilled promise.
    ///
    /// `x` no object, or one whose layout the shared table says has no `then`.
    PlainResolve {
        /// The bits of the realm's `Promise`, which the receiver is compared with.
        constructor: u64,
        /// The realm's promise layout.
        shape: u32,
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The bits of the name `then`, compared with the entry's key.
        key: u64,
        /// The name's part of the entry's index, added to the layout's before the mask.
        probe: u32,
    },
    /// No prototype has been reshaped since the site learned where a name lives.
    CheckGeneration(u32),
    /// No direct `eval` added a scope name since the site learned its name is global.
    CheckNameEpoch(u32),

    /// `object.field` by its slot, in the record or its spilled run, the shape checked.
    LoadField {
        /// The field's slot in the layout.
        slot: u32,
        /// The slots the record holds itself, past which the field is in the spilled run.
        capacity: crate::layout::Capacity,
    },
    /// The same, from the prototype a method was found on.
    LoadFieldOf {
        /// The object that holds the field, the prototype the site names.
        holder: u32,
        /// The field's slot in the holder's layout.
        slot: u32,
        /// The slots the holder's record holds itself.
        capacity: crate::layout::Capacity,
    },
    /// `object.field = value` by its slot, into the record or its spilled run.
    StoreField {
        /// The field's slot in the layout.
        slot: u32,
        /// The slots the record holds itself, past which the field is in the spilled run.
        capacity: crate::layout::Capacity,
    },
    /// A property read over several layouts.
    ///
    /// Leaves for any other layout. A prototype's case needs a `CheckGeneration` before it.
    LoadPolymorphic {
        /// The layouts the site has seen, each with where it keeps the value.
        cases: Box<[FieldCase]>,
    },
    /// An own field read under a few constructors' layout bases.
    ///
    /// For sites meeting an open set of layouts sharing a few bases
    /// ([`World::shape_bases`]).
    ///
    /// [`World::shape_bases`]: crate::abi::World::shape_bases
    LoadByBase {
        /// The bases the site has met, each with the field's slot under it.
        cases: Box<[BaseCase]>,
    },
    /// A property read at a megamorphic site through the shared table.
    ///
    /// The engine's read on a miss. `length` answers strings and arrays before the table.
    LoadMegamorphic {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The bits of the name, compared with the entry's key.
        key: u64,
        /// The name's part of the entry's index, added to the layout's before the mask.
        probe: u32,
        /// The site's body, for the engine's read on a miss.
        code: u32,
        /// The site's cache, which the engine's read fills where the table has no answer.
        cache: u32,
        /// Whether the name is `length`, which strings and arrays answer before the table.
        length: bool,
    },
    /// `name in object` with a constant name through the shared table.
    ///
    /// Anything else is the engine's `in`.
    HasMegamorphic {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The bits of the name, compared with the entry's key.
        key: u64,
        /// The name's part of the entry's index, added to the layout's before the mask.
        probe: u32,
        /// The `in` operator's number, for the engine's answer where the table has none.
        op: u8,
        /// Where the engine writes its answer where the table has none.
        site: OperatorSite,
    },
    /// `key in object` with any key, [`Op::HasMegamorphic`] with the probe made from the key.
    HasKeyed {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The `in` operator's number, for the engine's answer where the table has none.
        op: u8,
        /// Where the engine writes its answer where the table has none.
        site: OperatorSite,
    },
    /// `Object.prototype.hasOwnProperty` from the shared table.
    ///
    /// With `functions`, a function's layout too.
    HasOwn {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// Whether a function's layout is asked too, for a name neither `caller` nor `arguments`.
        functions: bool,
    },
    /// `object[key]` by a string key through the shared table.
    ///
    /// Anything else is the engine's read (`code`, `at`). With `receiver`, only own data is read in
    /// place.
    LoadKeyed {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The site's body, for the engine's read on a miss.
        code: u32,
        /// The site's place in the body, for the engine's read on a miss.
        at: u32,
        /// Whether a third input is the receiver a getter is called with.
        receiver: bool,
        /// The plain array layout whose holes read `undefined` in place, or `u32::MAX` for none.
        holes: u32,
        /// The plain object layout whose missing elements read `undefined` in place, or
        /// `u32::MAX` for none.
        plain: u32,
    },
    /// `object[key] = value` by a string key through the shared table.
    ///
    /// [`Op::LoadKeyed`]'s write, the engine's element write (`code`, `at`) otherwise.
    StoreKeyed {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The site's body, for the engine's write on a miss.
        code: u32,
        /// The site's place in the body, for the engine's write on a miss.
        at: u32,
        /// The plain array layout whose holes are filled in place, or `u32::MAX` for none.
        holes: u32,
    },
    /// A property write at a megamorphic site, through the shared table.
    ///
    /// An own writable slot written or a remembered addition made, anything else the engine's
    /// write.
    StoreMegamorphic {
        /// The address of the shared table of layout and name answers.
        table: u64,
        /// The bits of the name, compared with the entry's key.
        key: u64,
        /// The name's part of the entry's index, added to the layout's before the mask.
        probe: u32,
        /// The site's body, for the engine's write on a miss.
        code: u32,
        /// The site's cache, which the engine's write fills where the table has no answer.
        cache: u32,
    },
    /// `array.length = n` that shortens a plain array, the dense run cut to `n`.
    ///
    /// Anything else is the engine's write (`code`, `cache`).
    StoreArrayLength {
        /// The realm's plain array layout, which no frozen `length` shares.
        array: u32,
        /// The body the site is in, for the engine's write of any other case.
        code: u32,
        /// The site's cache, for the engine's write of any other case.
        cache: u32,
    },
    /// A property write over several layouts, transitions included.
    ///
    /// The builder guards the prototypes ahead of it where any case adds. Leaves for any other
    /// layout.
    StorePolymorphic {
        /// The layouts the site has seen, with their slots and the layouts they lead to.
        cases: Box<[StoreCase]>,
    },
    /// The object keeps its names in its layout, is extensible and nobody's prototype.
    ///
    /// What a property addition needs, one node since the three are never asked apart.
    CheckPlain,
    /// `o.x = v` adding `x`, the value in, the card marked and the new layout written.
    ///
    /// The last thing at its site, so nothing after it could hand back a changed object.
    AddField {
        /// The slot the transition gives the new name.
        slot: u32,
        /// The layout the object has afterwards.
        to: u32,
        /// The slots the object's record holds itself, which no transition changes.
        capacity: crate::layout::Capacity,
        /// The slots a first spill makes room for (`Shapes::room_after`), zero for the record.
        room: u32,
    },
    // An element of a dense run, in four nodes, so loops hoist the first three.
    /// Leaves unless the run's kind is in `mask`, `least` being the kinds the site met.
    CheckElementsKind {
        /// The kinds a run may be, a bit per kind.
        mask: u32,
        /// The kinds the site has met, within `mask`.
        least: u32,
        /// Whether a run with no elements passes too, a check lifted out of a loop that may not
        /// turn. It proves no kind to what follows.
        empty: bool,
    },
    /// The address of an object's run of elements, from its record.
    LoadElements,
    /// A run's length, out of its header.
    LoadLength,
    /// Leaves unless the index, compared unsigned, is below the length.
    CheckBounds,
    /// An element of a run as the value it is.
    LoadElement {
        /// Whether the run may be a double one of doubles' own bits.
        doubles: bool,
    },
    /// An element of a run of numbers as the double it is.
    ///
    /// `hole` says what a read of the hole does ([`Hole`]).
    LoadDoubleElement {
        /// Whether the run may be a smi one or one of numbers held as values.
        tagged: bool,
        /// What a read of the hole does.
        hole: Hole,
    },
    /// A hole is not a value, so the body leaves for it.
    CheckNotHole,
    /// The body leaves for an `[[IsHTMLDDA]]` object. Anything else passes.
    CheckDetectable,
    /// `elements[i] = v` into a present element of a dense run.
    ///
    /// `admit` says how the kind may widen, `numbers` that no object cell is overwritten, `doubles`
    /// that raw double bits are written.
    StoreElement {
        /// Which way the run's kind may have to widen to take the value.
        admit: Admit,
        /// Whether the value is a number and the run holds nothing but numbers.
        numbers: bool,
        /// Whether the run may be a double one of doubles' own bits.
        doubles: bool,
    },
    /// A double into a present element of a raw double run.
    StoreDoubleElement,
    /// A possible smi run made one of numbers before a number store.
    ///
    /// `raw` makes it a raw double run. A wider run is left as it is.
    WidenToNumbers {
        /// Whether the run becomes a raw double run rather than numbers held as values.
        raw: bool,
    },
    /// The object is an array.
    CheckArray,
    /// The object is a collection of `kind` (`layout::TABLE_*`), a kind fixed for good.
    CheckCollection {
        /// The collection kind, one of `layout::TABLE_*`.
        kind: u32,
    },
    /// How many entries a checked collection holds, the `size` getter's answer.
    CollectionSize,
    /// One step of a collection's iterator in place.
    ///
    /// Leaves for another iterator kind or a rebuilt table.
    TableNext {
        /// Whether the iterator is a set's.
        set: bool,
        /// What a map's iterator hands out, `rockjumper::IterKind`'s bits.
        kind: u8,
    },
    /// The value of the entry a map iterator just stepped past ([`Op::TableNext`]).
    TableValue,
    /// The table a fresh collection iterator walks.
    WalkTable,
    /// A generator made in place.
    ///
    /// Its object and frame run from the windows, room in both asked first. Never leaves.
    MakeGenerator {
        /// The root layout of the prototype the function holds.
        shape: u32,
        /// The slots the generator's record holds.
        capacity: u8,
        /// The generator's body of bytecode.
        code: u32,
        /// Where in the body it starts.
        pc: u32,
        /// The realm the frame belongs to.
        realm: u32,
        /// The words of the frame's run before the arguments.
        words: u32,
        /// Whether it is an async generator.
        asynchronous: bool,
    },
    /// A plain realm promise made in place, pending or fulfilled.
    NewPromise {
        /// The realm's promise layout.
        shape: u32,
        /// Whether the promise is fulfilled with the input rather than pending.
        fulfilled: bool,
    },
    /// The value is a string.
    CheckString,
    /// `array.push(value)` on a plain array, as the built-in's fast path.
    ///
    /// A full run is grown out of line and tried again. Anything else leaves.
    ArrayPush {
        /// The plain array's layout.
        shape: u32,
        /// Whether a value may be a number that is no int32.
        numbers: bool,
        /// Whether double runs hold doubles' own bits and the run may be one.
        doubles: bool,
    },
    /// `array[index] = value` inside the run or one past it, on a plain array.
    ///
    /// Leaves for a gap past the run or another layout.
    StoreElementAppend {
        /// The plain array's layout.
        shape: u32,
        /// Whether the value may be a number that is no int32.
        numbers: bool,
        /// Whether double runs hold doubles' own bits and the run may be one.
        doubles: bool,
    },
    /// `s.codePointAt(i)`, a surrogate pair read as one code point.
    CodePointAt {
        /// Whether an index past either end leaves rather than answering `undefined`.
        in_bounds: bool,
    },
    /// `Array.isArray(value)` by the data tag, leaving for a possible proxy.
    IsArray,
    /// Whether a value is an object of one data tag, `false` for any other value.
    ///
    /// What node's `util.types` checks ask, the data word or payload asked too where [`DataAlso`]
    /// says, never leaving.
    DataIs {
        /// The data tag, one of [`crate::layout`]'s `DATA_*`.
        tag: u32,
        /// What the data word or payload must also show.
        also: DataAlso,
    },
    /// The value is a `Date`, else the body leaves.
    CheckDate,
    /// A checked `Date`'s time value.
    DateValue,
    /// `array.pop()` on a plain array, leaving for a hole at the end.
    ArrayPop {
        /// The plain array's layout.
        shape: u32,
    },
    /// `array.shift()` on a plain array.
    ArrayShift {
        /// The plain array's layout.
        shape: u32,
    },
    /// The value is a function of this bytecode body, any closure of it.
    CheckCode {
        /// The body the value must be a function of.
        code: u32,
    },
    /// [`Op::CheckCode`] asked first by identity with the usual function.
    CheckCallee {
        /// The body the value must be a function of.
        code: u32,
    },
    /// The body was entered as this function, compared by identity.
    CheckClosure {
        /// Whether the check stands at a call, for a callee written out in place.
        call: bool,
    },
    /// Where the caller left the arguments, in its outgoing area.
    ArgumentsAddress,
    /// The value is compared by identity by `===`, an object, singleton or symbol.
    CheckReference,
    /// The value is compared by bits by `===`.
    CheckIdentity,
    /// The bytecode body the value is a function of, `-1` for none.
    CodeOf,
    /// An element of a possibly holey plain array, `undefined` for a hole.
    ///
    /// Behind [`Op::CheckHoleFill`]. Leaves for a negative index.
    LoadElementHoley {
        /// Whether the run may be a double one of doubles' own bits.
        doubles: bool,
    },
    /// A class constructor's field initializer, `undefined` where it has none.
    Initializer,
    /// The `this` a bound function of `target` was bound with, or the empty value.
    ///
    /// What a site calling a fresh `it.next.bind(it)` is split on. Never leaves.
    BoundThis {
        /// The function the bound function must be bound to.
        target: u32,
    },
    /// `typeof` by the tag and data tag, one of the eight interned names. Never leaves.
    TypeOfTag {
        /// The eight interned names `typeof` answers, in the engine's order.
        names: [u32; 8],
    },
    /// The object is a typed array of this kind whose window compiled code may read.
    ///
    /// Any kind where `kind` is `None`. A `write` also refuses immutable bytes.
    CheckTypedView {
        /// The element kind the view must have, or `None` for any kind.
        kind: Option<u8>,
        /// Whether the view is written, which an immutable buffer refuses.
        write: bool,
    },
    /// Where an object's side-table window is (`World::windows`), readable for any object.
    ///
    /// Moves only where a buffer does, inside a call.
    ViewWindow,
    /// Where a checked typed array's elements begin, and how many there are, its window.
    ViewBase,
    /// How many elements a checked typed array has, from its window.
    ViewLength,
    /// Where a string's units are, the top bit set for two-byte units.
    ///
    /// A rope is laid out first. A value of the string, numbered and hoisted with it.
    StringUnits,
    /// A known string's length, `s.length`, read from `World::string_lengths`.
    StringUnitCount,
    /// `s.charCodeAt(i)`, the unit, or `NaN` outside the string.
    ///
    /// `in_bounds` bets the index is inside, leaving otherwise.
    CharCodeAt {
        /// Whether an index outside the string leaves rather than answering `NaN`.
        in_bounds: bool,
    },
    /// `debugger;`, nothing unless a debugger is attached, when the body leaves before it.
    CheckNotDebugging,
    /// The body's facts still hold, or it leaves (`Reason::Dependency`).
    ///
    /// Free while they hold, a patch site the engine overwrites when they fail.
    CheckValid {
        /// The body whose validity byte is asked.
        body: u32,
    },
    /// A frame to resume at a loop's header with, emitting nothing.
    ///
    /// Checks on the way in borrow its hand-back (`Graph::frame_at_end`).
    Checkpoint,
    /// `String.fromCharCode(c)` of one Latin-1 unit, the engine's kept string.
    UnitString,
    /// The receiver the `GetName` before it left, `undefined` or the `with` object.
    NameReceiver,
    /// What filling a hole needs, a plain array whose standard prototypes hold no element.
    ///
    /// And an array that may grow (`World::no_elements`).
    CheckHoleFill {
        /// The plain array's layout.
        shape: u32,
    },
    /// No standard prototype has an element (`World::no_elements`), or the body leaves.
    ///
    /// What [`Op::CheckHoleFill`] asks beside the layout, alone where the array's layout is known.
    CheckNoElements,

    /// A typed array's element base, leaving where it is no view of this kind.
    ///
    /// The engine resolves it (`Host::span`) into a per-node record. Good until the runs epoch
    /// moves.
    TypedRun {
        /// Which of the body's runs, what the engine is told when it resolves one.
        span: u32,
        /// The view's element kind, the engine's number for it.
        kind: u8,
    },
    /// The length of a [`Op::TypedRun`], at most `i32::MAX`.
    TypedLength,
    /// An element of a typed array at a proved index.
    LoadTyped {
        /// The typed array's element kind.
        kind: u8,
    },
    /// `view[i] = v` at a proved index, integers keeping their low bits.
    StoreTyped {
        /// The typed array's element kind.
        kind: u8,
    },
    /// `view.getInt16(at, little)` of a `DataView` at a proved offset.
    LoadRaw {
        /// The element kind read, a window's kind.
        kind: u8,
        /// The byte order the element is read in.
        order: ByteOrder,
    },
    /// `view.setInt16(at, v, little)`, inputs as [`Op::StoreTyped`] and the order boolean.
    StoreRaw {
        /// The element kind written, a window's kind.
        kind: u8,
        /// The byte order the element is written in.
        order: ByteOrder,
    },

    /// A call to an engine shim, for an operation without a node of its own.
    ///
    /// So a body is taken whole rather than refused.
    Runtime(RuntimeCall),
    /// A call of a known bytecode body, its entry read from the table.
    ///
    /// A body keeps its number for good, and the code roots it.
    CallJs {
        /// The body called.
        code: u32,
        /// How many arguments the call passes.
        argc: u32,
    },
    /// A call in compiled code's convention ([`abi`]), all inputs tagged.
    ///
    /// Answers the value, or leaves the body with `THREW`.
    ///
    /// [`abi`]: crate::abi
    Invoke {
        /// How many arguments the call passes.
        argc: u32,
    },
    /// A built-in the site always called, entered directly with its native, object and realm.
    ///
    /// Answers the value, or leaves the body with `THREW`.
    CallNative {
        /// The native, a `rockjumper::NativeFn` as an address.
        native: u64,
        /// Its function object's handle.
        function: u32,
        /// The realm the native runs in.
        realm: u32,
        /// How many arguments the call passes.
        argc: u32,
    },
    /// A host function of a `static` spec, entered directly on its receiver's word.
    ///
    /// The word read behind [`Op::HostWord`]'s class check. Answers the value or `THREW`.
    CallSpec {
        /// The `rockjumper::host::HostFunctionSpec`, a `static`, as an address.
        spec: u64,
        /// Its function object's handle.
        function: u32,
        /// The realm the host function runs in.
        realm: u32,
        /// How many arguments the call passes.
        argc: u32,
        /// Whether the first input is the receiver's word.
        receiver: bool,
    },
    /// A `for…of` step over a generator, resumed by a direct call of its body.
    ///
    /// Through the body's dispatcher ([`World::resumes`]), with
    /// [`Op::GeneratorStepped`] saying what it came to. Anything else the engine steps.
    ///
    /// [`World::resumes`]: crate::abi::World::resumes
    GeneratorResume {
        /// The code's realm, which the generator must be of.
        realm: u32,
    },
    /// `g.next(v)` of a generator, resumed by a call as [`Op::GeneratorResume`].
    ///
    /// Answers the `{value, done}` made in place, or a `yield*`'s inner result.
    GeneratorNext {
        /// The code's realm, which the generator must be of.
        realm: u32,
        /// The layout of the `{value, done}` answer.
        shape: u32,
        /// The slots the answer's record holds.
        capacity: u8,
    },
    /// A `for await` step over an async generator, asked in the code.
    ///
    /// The engine's `ask_for_await`, where `next` is the realm's own and the generator can take it.
    AsyncGeneratorNext {
        /// The code's realm, which the generator must be of.
        realm: u32,
        /// The bits of the realm's own async generator `next`.
        next: u64,
        /// The engine's request word, which says who asks.
        asked: u32,
    },
    /// What a generator step came to, the answer or [`abi::DONE`](crate::abi::DONE) where its body
    /// returned.
    GeneratorStepped,
    /// `new` in compiled code's convention, the engine making the object.
    Construct {
        /// How many arguments the call passes.
        argc: u32,
    },
    /// `super(…)` the engine's way, for a parent not inlined. Answers the instance.
    SuperConstruct {
        /// How many arguments the call passes.
        argc: u32,
    },
    /// `new` of a constructor the site always called, with the object already made.
    ConstructCall {
        /// How many arguments the call passes.
        argc: u32,
    },
    /// A constructor run for another `new.target`, a `super(…)` whose parent is not inlined.
    ConstructFor {
        /// How many arguments the call passes.
        argc: u32,
    },
    /// A fresh ordinary object from the allocation window, a compare and a bump.
    ///
    /// The engine refills the window out of line, and may collect there.
    NewObject {
        /// The object's layout.
        shape: u32,
        /// The slots the layout's records hold themselves, the record's size.
        capacity: crate::layout::Capacity,
        /// Whether the fields are yet to be written, its slots holding the empty value.
        uninitialized: bool,
        /// The object's data word, zero for an ordinary object.
        data: u64,
    },
    /// A fresh array for a literal, with its leading constants.
    ///
    /// Object and run come from their cages' holes, refilled first so nothing is half made.
    NewArray {
        /// The plain array's layout.
        shape: u32,
        /// Room in the run for this many elements.
        capacity: u32,
        /// The slots the array's record holds itself.
        slots: u8,
        /// The elements kind `values` make together, packed smis where there are none.
        kind: u8,
        /// The literal's leading constants, boxed.
        values: Box<[u64]>,
    },
    /// An array of a literal whose arrays share one run.
    ///
    /// Where the literal holds none yet, the engine makes it and the array is made again.
    NewSharedArray {
        /// The plain array's layout.
        shape: u32,
        /// The slots the array's record holds itself.
        slots: u8,
        /// How many elements the shared run holds.
        length: u32,
        /// The address where the literal holds its shared run.
        place: u64,
        /// The body the literal is in, for the engine to make the run.
        code: u32,
        /// The literal's index in its body.
        index: u32,
    },
    /// One element appended to a literal still being made, a plain dense array.
    ///
    /// A full run is grown out of line first. A hole is the empty value.
    AppendLiteral,
    /// `new Array(length)` of an integer length, a run of holes.
    ///
    /// Leaves for a negative length or one past [`layout::ARRAY_OF_LENGTH_ROOM`].
    ///
    /// [`layout::ARRAY_OF_LENGTH_ROOM`]: crate::layout::ARRAY_OF_LENGTH_ROOM
    NewArrayOfLength {
        /// The plain array's layout.
        shape: u32,
        /// The slots the array's record holds itself.
        slots: u8,
        /// A raw double run of holes, where the site's arrays became double runs.
        double: bool,
        /// Empty, with room for `length`, as `filter`'s result.
        room: bool,
    },
    /// A rest parameter's array made in place from the caller's words.
    RestArray {
        /// The plain array's layout.
        shape: u32,
        /// The slots the array's record holds itself.
        slots: u8,
        /// The first argument the rest parameter takes.
        from: u32,
    },
    /// `array.slice()` of a plain array, made in place.
    ///
    /// Leaves for another layout, a partial run or one too long.
    CloneArray {
        /// The realm's plain array layout, which the source must have.
        shape: u32,
        /// The slots the array's record holds itself.
        slots: u8,
        /// `array.slice(0, end)`, the end a second input, a thirty-two-bit integer counted from
        /// the length where negative.
        prefix: bool,
    },
    /// A closure made in place, over the input scope.
    NewClosure {
        /// The closure layout.
        shape: u32,
        /// The slots the closure's record holds itself, `length`, `name` and `prototype` at least.
        capacity: u8,
        /// The closure's body.
        code: u32,
        /// The state every ordinary closure of the body shares.
        state: u32,
        /// The closure's `length`.
        arity: u32,
        /// The closure's `name`, an interned string.
        name: u32,
    },
    /// A scope made in place, its variables in their dead zone.
    ///
    /// `info` and `registered` name its description, which the engine registers first where needed.
    NewScope {
        /// How many variables the scope holds.
        count: u32,
        /// Whether the scope is a function's variable environment rather than a block's.
        variable_environment: bool,
        /// The address of the description of the scope's slots.
        info: u64,
        /// The address of the `u32` that holds the description's entry in the engine's registry.
        registered: u64,
        /// The body the scope is opened in, for the engine's registration.
        code: u32,
        /// The description's index in its body.
        index: u32,
    },
    /// How many arguments the caller passed, from its register.
    ArgumentCount,
    /// `new.target`, from its register on the way in.
    NewTarget,
    /// `this` in sloppy code, the global object for nullish, a wrapper made out of line.
    CoerceThis {
        /// The global object, a constant of the body.
        global: u32,
    },
    /// The scope a function closed over.
    ClosureScope,
    /// The scope a scope was opened in, input a scope, answer its parent.
    ParentScope,
    /// Where a scope's variables are, a pure function of the scope (`number`).
    ///
    /// `known` is the address itself for a scope the builder knows.
    ScopeValues {
        /// The address of the values of a scope the builder knows, or zero.
        known: u64,
    },
    /// A captured variable at `index`, the hole answered as it is.
    ScopeVar {
        /// The variable's slot.
        index: u32,
    },
    /// A write of a captured variable, the scope's card set.
    StoreScopeVar {
        /// The variable's slot.
        index: u32,
    },

    /// A word of the interpreter's frame, read on an entry part-way through a body.
    FrameLoad {
        /// The frame's word read.
        slot: u32,
    },
    /// Where the interpreter frame's words are, read once on the way in.
    OsrFrame,
    /// The interpreter frame's innermost scope, read on the way in.
    OsrScope,
    /// The generator a resume entered for ([`special::GENERATOR`]).
    ///
    /// [`special::GENERATOR`]: crate::abi::special::GENERATOR
    OsrGenerator,
    /// The interpreter frame's `arguments` object, or the hole.
    OsrArguments,
    /// A generator's or an async body's stop, its frame handed to the engine to suspend.
    ///
    /// `queues` lets an `await` queue its own resume ([`abi::RESUME_HEAD`]), `generator`
    /// marks an async generator's, and `settled` takes a value no `then` is read off.
    ///
    /// [`abi::RESUME_HEAD`]: crate::abi::RESUME_HEAD
    Suspend {
        /// The stop's kind, as the builder's decoder numbers them.
        kind: u8,
        /// Whether an `await` of an async function may queue the body's resume itself.
        queues: bool,
        /// Whether the stop is an async generator's, `Some(true)` where its resume stops again.
        generator: Option<bool>,
        /// Whether a value that is no promise has no `then` read off it.
        settled: bool,
    },
    /// The `index`th argument the caller passed, or `undefined`, read in the body itself.
    LoadArg {
        /// The argument's index.
        index: u32,
    },
    /// One of the eight strings `typeof` answers with, numbered as [`Op::TypeOfIs`] numbers them.
    TypeName(u8),
    /// `typeof value`, primitives by tag, an object through a shim that runs nothing.
    TypeOf,
    /// The running function, for a named function expression's own name.
    LoadCallee,
    /// A WebAssembly body's parameter, in its register or on the caller's stack.
    ///
    /// Only first in the entry block, before anything can write the registers.
    WasmParam {
        /// The parameter's index among those of its kind.
        index: u32,
        /// Whether it is a float parameter.
        float: bool,
    },
    /// A WebAssembly trap where the condition holds, leaving with `status`.
    ///
    /// The engine's `trapped` ([`WasmBody`]) records where. Not a hand-back, nothing resumes.
    TrapIf {
        /// The trap number the body leaves with.
        status: u32,
    },
    /// A word of the WebAssembly instance's context at `offset`, constant while the body runs.
    WasmContext {
        /// The word's offset in the context.
        offset: i32,
    },
    /// The word `offset` past an address, constant while the body runs.
    WasmWord {
        /// The word's offset past the address.
        offset: i32,
    },
    /// A WebAssembly load of `access` at `offset`, unchecked behind a guarded memory.
    ///
    /// A fault there leaves by the body's out-of-bounds trap.
    WasmLoad {
        /// The access's width and extension.
        access: WasmAccess,
        /// The access's constant offset.
        offset: u32,
    },
    /// A WebAssembly store, with the inputs of [`Op::WasmLoad`] and then the value.
    WasmStore {
        /// The access's width.
        access: WasmAccess,
        /// The access's constant offset.
        offset: u32,
    },
    /// A WebAssembly integer operator, on `i64`s where `wide`, else `i32`s.
    ///
    /// A division's traps are [`Op::TrapIf`]s in front of it.
    WasmInt {
        /// The operator.
        op: WasmInt,
        /// Whether the operands are `i64`s.
        wide: bool,
    },
    /// A WebAssembly comparison of two `i64`s (`wide`) or `i32`s, answering [`Repr::Bool`].
    WasmCompare {
        /// The comparison.
        cond: WasmCond,
        /// Whether the operands are `i64`s.
        wide: bool,
    },
    /// A WebAssembly conversion between an integer and a float.
    WasmConvert(WasmConvert),
    /// A WebAssembly vector instruction ([`WasmVector`]), on [`Repr::V128`] values.
    WasmVector(WasmVector),
    /// A WebAssembly float operator, on `f32`s where `single`.
    WasmFloat {
        /// The operator.
        op: WasmFloat,
        /// Whether the operands are `f32`s.
        single: bool,
    },
    /// A WebAssembly float comparison, false for a NaN but under `Ne`.
    WasmFloatCompare {
        /// The comparison.
        cond: WasmCond,
        /// Whether the operands are `f32`s.
        single: bool,
    },
    /// A call of a function of the instance, `index` in its entry table.
    ///
    /// Code there is called straight, an empty entry through the engine's `call`. A nonzero status
    /// leaves.
    WasmCall {
        /// The function's index in the instance's entry table.
        index: u32,
        /// How many words the arguments take for the engine's `call`.
        words: u32,
    },
    /// A call through table `table` of a function of type `canonical`.
    ///
    /// A slot of this instance and type is called straight, anything else through the engine's
    /// `resolve`.
    WasmCallIndirect {
        /// The table called through.
        table: u32,
        /// The canonical type the function must have.
        canonical: u32,
        /// How many words the arguments take for the engine's `call_indirect`.
        words: u32,
    },
    /// Which module body a table call would run, or `-1`, for speculative inlining.
    ///
    /// Read where it is, since the table may change under a call.
    WasmSlotBody {
        /// The table asked.
        table: u32,
        /// The canonical type the slot must have exactly.
        canonical: u32,
    },
    /// A call of one of the engine's functions at `function`, such as `memory.grow`.
    WasmShim {
        /// The address of the engine's function.
        function: u64,
        /// Whether a status other than zero leaves the body.
        checked: bool,
    },
    /// A WebAssembly reference checked not to be null, else the body leaves with `status`.
    ///
    /// Reads behind a reference take this node, so nothing is lifted above the check.
    WasmNonNull {
        /// The trap number the body leaves with for null.
        status: u32,
        /// Whether the reference is null or an object, which one bit tells apart.
        object: bool,
    },
    /// The address of the object a struct or array reference names, owned by the reference.
    WasmObject,
    /// A compact cell's handle made its reference, pure (`handles`).
    WasmTagged,
    /// What behind an address never changes, an immutable field or a length, pure.
    WasmImmutable {
        /// The read's width.
        access: WasmAccess,
        /// The read's offset past the address.
        offset: u32,
    },
    /// Where element `index` of a run is.
    WasmIndex {
        /// The element size as a shift.
        shift: u8,
    },
    /// A linear memory's base plus one index, shared by its accesses (`addresses`).
    WasmMemAt,
    /// The write barrier after a reference was stored into an object (`handles`).
    WasmBarrier,
    /// Whether a reference is of the struct or array type `canonical`, null where `nullable`.
    ///
    /// Subtypes by `depth` under [`layout::WASM_DISPLAY`](crate::layout::WASM_DISPLAY) where the
    /// type is not final.
    WasmCast {
        /// The canonical type asked.
        canonical: u32,
        /// Whether the type is final, so that only an exact match is one.
        is_final: bool,
        /// The type's depth among its supertypes.
        depth: u8,
        /// Whether null passes.
        nullable: bool,
        /// Whether the input can be null, and whether it is certainly a struct or array.
        given: (bool, bool),
    },
    /// A struct, array or conversion instruction the engine runs.
    ///
    /// Answers the one value it leaves, or nothing. A nonzero status leaves.
    WasmGc {
        /// The address of the engine's function.
        function: u64,
        /// The body the instruction is in.
        body: u32,
        /// The instruction's place in the body.
        pc: u32,
        /// How many of the inputs are references.
        refs: u16,
    },
    /// The status a caught call left ([`WasmBody::caught`]).
    WasmCaught,
    /// Which clause takes what is in flight after `pc`.
    WasmCatch {
        /// The address of the engine's function.
        function: u64,
        /// The body the instruction is in.
        body: u32,
        /// The instruction's place in the body.
        pc: u32,
        /// How many words what the exception carries may take.
        words: u32,
    },
    /// Word `index` of what [`Op::WasmCatch`] wrote, read before anything else is called.
    WasmCaughtValue {
        /// The word read.
        index: u32,
    },
    /// Leaves the body with the status its input is, what no clause here takes.
    WasmLeave,
    /// A `call_ref` call, the site's cache ([`WasmCallRefs`]) calling the same target directly.
    ///
    /// Anything else goes through the engine's `call_ref`.
    WasmCallRef {
        /// The site's cache among the instance's.
        site: u32,
        /// How many words the arguments take for the engine's `call_ref`.
        words: u32,
    },
    /// Room for the struct made right after, refilled by the engine where needed.
    ///
    /// Its input is the objects' cage ([`Op::WasmContext`]).
    WasmRoom {
        /// How many granules the struct takes.
        record: u32,
    },
    /// A struct made in line in the room before it, its head and references written.
    ///
    /// Its numbers are stores after it. Its input is the objects' cage, as its room's.
    WasmStructNew {
        /// The struct's canonical type.
        canonical: u32,
        /// The slots of the struct's layout, or a compact cell's granules.
        slots: u32,
        /// The module type whose head the context keeps.
        ty: u32,
        /// Whether a field left to its default makes the words zero first.
        blank: bool,
    },
    /// Room for the array made right after, at most [`layout::ARRAY_OF_LENGTH_ROOM`].
    ///
    /// Its inputs are the length and the objects' cage.
    ///
    /// [`layout::ARRAY_OF_LENGTH_ROOM`]: crate::layout::ARRAY_OF_LENGTH_ROOM
    WasmArrayRoom {
        /// The bytes of one element.
        width: u8,
    },
    /// An array made in line in the room before it, of type `canonical`.
    ///
    /// Its inputs are the length, the element it is filled with where `filled`, and the cage.
    WasmArrayNew {
        /// The array's canonical type.
        canonical: u32,
        /// The bytes of one element.
        width: u8,
        /// Whether the elements are references, which the collector traces.
        refs: bool,
        /// Whether every element is the second input rather than zero or null.
        filled: bool,
    },
    /// Whether two values are the same bits, what guards an inlined callee.
    SameBits,
    /// `===` on two values as the engine holds them.
    ///
    /// Two numbers compare as doubles, strings and bigints by content through the engine where
    /// `content`.
    StrictEqual {
        /// Whether two strings or bigints may be compared by content.
        content: bool,
    },
    /// `a < b` of two known strings by a leaf shim.
    StringLessThan {
        /// Whether it is `<=`.
        or_equal: bool,
    },
    /// `a < b` of two known bigints read in place.
    BigIntLessThan {
        /// Whether it is `<=`.
        or_equal: bool,
    },
    /// `Object.is`, [`Op::StrictEqual`] but `NaN` is itself and `0` is not `-0`.
    SameValue,
    /// `x === k` for a canonical string `k`, equal bits equal.
    ///
    /// Only a non-canonical string of `k`'s length is compared by units, inline where `units` has
    /// them. The inputs are `x` and `k`, and `x`'s [`Op::StringProbe`] in a chain of them.
    StrictEqualCanonical {
        /// How many units `k` has.
        length: u32,
        /// `k`'s units, where it has no more than sixteen of one byte each.
        units: Option<[u8; 16]>,
    },
    /// What `x === k` asks of `x` for every canonical string `k`, so that a chain of them asks once.
    ///
    /// The length of a string that is not canonical, `-1` for a canonical one and for any other
    /// value. A string made canonical after it was asked has its units compared, which answers
    /// the same, as its content is no canonical string's.
    StringProbe,
    /// Hands the body back where a boolean is false.
    CheckTrue,
    /// What a `new` answers, an object returned or else the receiver.
    ///
    /// With `new.target` as a third input, the value as it is where that is `undefined`.
    ConstructAnswer,
    /// A back edge's look at the doorbell, a load and a branch.
    ///
    /// The engine call it makes may collect, stop or send the loop to the interpreter.
    Poll,
    /// A Fast entry's or back edge's heat tick, then the doorbell polled.
    ///
    /// On exhaustion it asks for Peak code. `turn` marks a back edge.
    TierPoll {
        /// The body the heat tick is counted for.
        code: u32,
        /// The loop header and operand depth a back edge hands over at, where it does.
        osr: Option<(u32, u32)>,
        /// Whether it is a loop's back edge.
        turn: bool,
    },
    /// Hands the frame back to the interpreter at this bytecode index.
    Deopt {
        /// The bytecode index the interpreter resumes at.
        at: u32,
    },
    /// `left instanceof C` of a constant `C`, answered by the left side's layout.
    ///
    /// From [`InstanceCases`]. A layout they do not name leaves.
    InstanceIs {
        /// One more than where the graph keeps the cases.
        known: u16,
    },
}

/// One node, its op, its inputs, and what is known about its answer.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Node {
    /// What the node does.
    pub op: Op,
    /// The nodes it reads, in the order its operation names them.
    pub inputs: Vec<NodeId>,
    /// The representation its answer has.
    pub repr: Repr,
    /// What is known about its answer's contents.
    pub ty: Type,
    /// Which bytecode index a deopt from here resumes at, for the nodes that can deopt.
    pub at: u32,
    /// The site whose bet this is, which learns from a hand-back wherever the node moved.
    pub bet: (u32, Site),
}

/// What a bet is about, an instruction or one value a loop carries.
///
/// A carried value's bet is about one local at one header, so its loss is learned per value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Site(u64);

impl Site {
    /// The bit that makes a site a carried value's rather than an instruction's.
    const LOCAL: u64 = 1 << 63;

    /// The instruction at this bytecode index.
    #[must_use]
    pub const fn instruction(at: u32) -> Self {
        Self(at as u64)
    }

    /// The bit that makes an instruction's site one of a callee written out in a body.
    const WRITTEN_OUT: u64 = 1 << 62;

    /// The value a loop carries in this frame position at this header.
    #[must_use]
    pub const fn local(header: u32, position: u32) -> Self {
        Self(Self::LOCAL | (position as u64) << 32 | header as u64)
    }

    /// The instruction at `at` of the callee `code`, as the body it is written out in learns it.
    ///
    /// A callee's instructions are numbered as the body's and its other callees' are. Thirty bits
    /// of `code` are kept, two callees further apart sharing their sites.
    #[must_use]
    pub const fn written_out(code: u32, at: u32) -> Self {
        Self(Self::WRITTEN_OUT | ((code as u64) & 0x3fff_ffff) << 32 | at as u64)
    }

    /// The instruction's index, where this is the site of an instruction of the body's own.
    #[must_use]
    pub const fn instruction_at(self) -> Option<u32> {
        if self.0 & (Self::LOCAL | Self::WRITTEN_OUT) == 0 {
            Some(self.0 as u32)
        } else {
            None
        }
    }

    /// Whether this is a carried value's site.
    #[must_use]
    pub const fn is_local(self) -> bool {
        self.0 & Self::LOCAL != 0
    }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.instruction_at() {
            Some(at) => write!(f, "{at}"),
            None if !self.is_local() => write!(
                f,
                "{} of #{}",
                self.0 as u32,
                (self.0 >> 32) as u32 & 0x3fff_ffff
            ),
            None => write!(
                f,
                "{} (position {})",
                self.0 as u32,
                (self.0 >> 32) as u32 & 0x7fff_ffff
            ),
        }
    }
}

/// How a block ends, one per block.
#[derive(Clone, PartialEq, Debug)]
#[non_exhaustive]
pub enum End {
    /// Falls through or jumps.
    Goto(BlockId),
    /// Takes the first where the condition is true.
    Branch {
        /// The boolean the branch is on.
        condition: NodeId,
        /// Where a true condition goes.
        then_to: BlockId,
        /// Where a false condition goes.
        else_to: BlockId,
    },
    /// A jump through a table on an `Int32`, `cases[value - base]` or `default`.
    Switch {
        /// The `Int32` the jump is on.
        value: NodeId,
        /// The value the first case stands for.
        base: i32,
        /// The case blocks, one for each value from `base` up.
        cases: Box<[BlockId]>,
        /// Where a value outside the table goes.
        default: BlockId,
    },
    /// Leaves the body with this value.
    Return(NodeId),
    /// Leaves for the interpreter.
    Deopt {
        /// The bytecode index the interpreter resumes at.
        at: u32,
    },
    /// Not yet written, only while the builder is filling the block.
    Open,
}

/// A basic block, its predecessors, phis, nodes and end.
///
/// Phis are apart from the nodes, since they are read at the edges.
#[derive(Clone, Debug)]
pub struct Block {
    /// The block's own number.
    pub(crate) id: BlockId,
    /// The blocks that end in a jump to this one.
    pub predecessors: Vec<BlockId>,
    /// The phis, one input for each predecessor in order.
    pub phis: Vec<NodeId>,
    /// The nodes, in the order they run.
    pub nodes: Vec<NodeId>,
    /// How the block ends.
    pub end: End,
    /// The bytecode index the block begins at, for deopt frames and for the dump.
    pub at: u32,
}

/// What [`Op::LoadDoubleElement`] does where the run holds the hole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Hole {
    /// The run is packed, it holds none.
    Never,
    /// The body leaves (`Reason::Hole`).
    Leaves,
    /// The hole read as its NaN, for readers to which `undefined` is that NaN.
    ///
    /// Behind [`Op::CheckHoleFill`]. A hand-back gives `undefined` (`Kind::HoleyFloat64`).
    Nan,
}

/// An object the code no longer makes, described for a hand-back ([`Graph::materialize`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    /// The allocation this stands for, the node the frame words naming the object still name.
    pub(crate) object: NodeId,
    /// Its layout at this point, unwritten slots `undefined`.
    pub shape: u32,
    /// The slots written so far, or an array's elements, or an `arguments` object's values.
    pub(crate) fields: Vec<(u32, NodeId)>,
    /// What kind of object it is, which says how [`Made::fields`] are read.
    pub(crate) building: Building,
}

/// What a hand-back builds for a [`Made`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Building {
    /// An ordinary object, each field in its slot.
    Object,
    /// An array, a dense run of the fields in order.
    Array,
    /// An `arguments` object of `code`, the function then the arguments.
    Arguments {
        /// The body whose `arguments` object it is.
        code: u32,
    },
    /// A closure of `code` over its one field, the scope.
    Closure {
        /// The closure's body.
        code: u32,
        /// The closure's `name`, an interned string, which a `SetFunctionName` may have made other
        /// than its body's ([`Op::NewClosure`]).
        name: u32,
    },
    /// A bound function of its fields, the target, `this` and the arguments bound
    /// ([`RuntimeCall::Bind`]).
    Bound,
}

/// One field of one object, put back where the engine expects it. See [`Graph::writeback`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Writeback {
    /// The object whose field is stale.
    pub(crate) object: NodeId,
    /// Which of its slots.
    pub(crate) slot: u32,
    /// What the register is holding for it.
    pub(crate) value: NodeId,
}

/// Something kept for some of a graph's nodes, a slot per node number.
///
/// Iterated in ascending node order.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeMap<V> {
    slots: Vec<Option<V>>,
    len: usize,
}

impl<V> Default for NodeMap<V> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            len: 0,
        }
    }
}

impl<V> NodeMap<V> {
    /// The value for a node, where there is one.
    #[must_use]
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "keys are borrowed as a map's are, as `get_mut` and `contains_key` take them"
    )]
    pub(crate) fn get(&self, node: &NodeId) -> Option<&V> {
        self.slots.get(node.0 as usize).and_then(Option::as_ref)
    }

    /// The value for a node to change, where there is one.
    pub fn get_mut(&mut self, node: &NodeId) -> Option<&mut V> {
        self.slots.get_mut(node.0 as usize).and_then(Option::as_mut)
    }

    /// Whether a node has a value.
    #[must_use]
    pub fn contains_key(&self, node: &NodeId) -> bool {
        self.get(node).is_some()
    }

    /// Puts a node's value in, answering the one it replaces.
    pub fn insert(&mut self, node: NodeId, value: V) -> Option<V> {
        let index = node.0 as usize;
        if self.slots.len() <= index {
            self.slots.resize_with(index + 1, || None);
        }
        let was = self.slots[index].replace(value);
        if was.is_none() {
            self.len += 1;
        }
        was
    }

    /// Takes a node's value out, answering it.
    pub fn remove(&mut self, node: &NodeId) -> Option<V> {
        let was = self.slots.get_mut(node.0 as usize).and_then(Option::take);
        if was.is_some() {
            self.len -= 1;
        }
        was
    }

    /// The value for a node, made with `V::default()` where there is none.
    pub(crate) fn entry_or_default(&mut self, node: NodeId) -> &mut V
    where
        V: Default,
    {
        if !self.contains_key(&node) {
            self.insert(node, V::default());
        }
        self.get_mut(&node).expect("just made")
    }

    /// Keeps only the values `keep` answers true for.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&NodeId, &mut V) -> bool) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if let Some(value) = slot
                && !keep(&NodeId(index as u32), value)
            {
                *slot = None;
                self.len -= 1;
            }
        }
    }

    /// Every node with a value, and the value, in ascending node order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (NodeId, &V)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| slot.as_ref().map(|value| (NodeId(index as u32), value)))
    }

    /// Every value, in ascending node order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.slots.iter().filter_map(Option::as_ref)
    }

    /// Every present value, in place, without making a list of its keys.
    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.slots.iter_mut().filter_map(Option::as_mut)
    }
}

impl<V> std::ops::Index<&NodeId> for NodeMap<V> {
    type Output = V;

    fn index(&self, index: &NodeId) -> &V {
        self.get(index).expect("a node with no entry")
    }
}

/// Where a callee was inlined, the calling body, instruction and context.
#[derive(Clone, Copy, Debug)]
pub struct Origin {
    /// The context the caller's own nodes are in.
    pub(crate) parent: u32,
    /// The callee's body.
    pub(crate) body: u32,
    /// The caller's instruction that called it.
    pub(crate) at: u32,
    /// The callee's receiver, a constant, [`Origin::INCOMING`], or [`Origin::UNKNOWN`].
    pub receiver: u64,
    /// The function the callee was called as, or [`Origin::UNKNOWN`].
    ///
    /// A legacy `f.caller` names an inlined caller by it, unknown giving `null`.
    pub(crate) callee: u64,
    /// The inlined callee's own body.
    pub(crate) inlined: u32,
}

impl Origin {
    /// The receiver is not known, no value has all its bits set.
    pub const UNKNOWN: u64 = u64::MAX;
    /// The receiver is the one the compiled body was called with.
    pub const INCOMING: u64 = u64::MAX - 1;

    /// The inlined callee's own body.
    #[must_use]
    pub fn inlined(&self) -> u32 {
        self.inlined
    }
}

/// One thing a body's code assumes of the heap, checked again at the install.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dependency {
    /// A watched object's slot is unwritten and holds `value`, a constant of the code.
    Slot {
        /// The watched object.
        object: u32,
        /// Its slot.
        slot: u32,
        /// The bits the slot held.
        value: u64,
    },
    /// A prototype's layout is as it was at the engine's change count `changes`.
    Layout {
        /// The prototype.
        object: u32,
        /// The engine's count of prototype layout changes.
        changes: u32,
    },
    /// A field owner's fit has not widened.
    Field {
        /// The layout that owns the field.
        owner: u32,
        /// The field's representation, as a byte.
        rep: u8,
        /// The layout the field's objects have.
        field_type: u32,
    },
    /// A layout is still stable, no object has left it.
    Stable {
        /// The layout.
        shape: u32,
    },
    /// A typed array's window, by its side-table slot, is still `window`.
    Window {
        /// The typed array's side-table slot.
        index: u32,
        /// The window the slot held.
        window: [u64; 2],
    },
    /// No object is `document.all`-like.
    NoHtmlDda,
    /// No standard prototype has an element ([`Graph::no_elements`]).
    NoElements,
    /// A script's `let` or `class` no compiled body writes.
    Lexical {
        /// The binding's name.
        name: u32,
        /// The realm's lexical scope.
        scope: u32,
        /// The binding's slot in that scope.
        slot: u32,
        /// The bits the slot held.
        value: u64,
    },
    /// No fixed function declaration has been written, which only a debugger can do.
    FixedFunctions,
}

/// How a WebAssembly access reads or writes memory, its width and widening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmAccess {
    /// Eight bits, zero-extended.
    Byte,
    /// Eight bits, sign-extended.
    SignedByte,
    /// Sixteen bits, zero-extended.
    Half,
    /// Sixteen bits, sign-extended.
    SignedHalf,
    /// Thirty-two bits.
    Word,
    /// A word that is an array's length, never negative, which the ranges know.
    Length,
    /// A `f64`'s sixty-four bits, into or out of a float register.
    Double,
    /// A `f32`'s thirty-two bits, into or out of a float register.
    Single,
    /// A `v128`'s sixteen bytes, or eight or four into its low lane.
    Vector,
    /// Eight bytes into a vector's low lane, the rest zero.
    VectorLow64,
    /// Four bytes into a vector's low lane, the rest zero.
    VectorLow32,
    /// Sixty-four bits, and the narrower loads sign-extended to sixty-four.
    Long,
    /// Eight bits, sign-extended to sixty-four.
    SignedByteLong,
    /// Sixteen bits, sign-extended to sixty-four.
    SignedHalfLong,
    /// Thirty-two bits, sign-extended to sixty-four.
    SignedWordLong,
}

/// The integer operators of [`Op::WasmInt`].
///
/// Binary ones, then those of one operand, `Wrap` an `i64`'s low half, `ExtendS` and `ExtendU` an
/// `i32` made an `i64`, and the three that sign-extend a value's low bits in its own width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmInt {
    /// `add`.
    Add,
    /// `sub`.
    Sub,
    /// `mul`.
    Mul,
    /// `and`.
    And,
    /// `or`.
    Or,
    /// `xor`.
    Xor,
    /// `shl`.
    Shl,
    /// `shr_s`.
    ShrS,
    /// `shr_u`.
    ShrU,
    /// `div_s`.
    DivS,
    /// `div_u`.
    DivU,
    /// `rem_s`.
    RemS,
    /// `rem_u`.
    RemU,
    /// `clz`.
    Clz,
    /// `ctz`.
    Ctz,
    /// `popcnt`.
    Popcnt,
    /// `rotl`.
    Rotl,
    /// `rotr`.
    Rotr,
    /// `i32.wrap_i64`.
    Wrap,
    /// `i64.extend_i32_s`.
    ExtendS,
    /// `i64.extend_i32_u`.
    ExtendU,
    /// `extend8_s`.
    Extend8S,
    /// `extend16_s`.
    Extend16S,
    /// `i64.extend32_s`.
    Extend32S,
}

impl WasmInt {
    /// Whether it reads one operand, not two.
    #[must_use]
    pub(crate) const fn unary(self) -> bool {
        matches!(
            self,
            Self::Clz
                | Self::Ctz
                | Self::Popcnt
                | Self::Wrap
                | Self::ExtendS
                | Self::ExtendU
                | Self::Extend8S
                | Self::Extend16S
                | Self::Extend32S
        )
    }
}

/// The vector instructions of [`Op::WasmVector`].
///
/// [`vector`]'s operators, shifts, splats, lane reads, shuffles and replacements.
///
/// [`vector`]: crate::vector
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmVector {
    /// An operator of two vectors, lanes sized by log2 bytes.
    Bin(crate::vector::VBin, u8),
    /// An operator of one vector, lanes sized by log2 bytes.
    Un(crate::vector::VUn, u8),
    /// Each lane shifted by an integer input.
    Shift {
        /// The lane size, as the log2 of its bytes.
        size: u8,
        /// Whether a right shift keeps the sign.
        arithmetic: bool,
        /// Whether it shifts right.
        right: bool,
    },
    /// Each lane shifted by a constant count.
    ShiftBy {
        /// The lane size, as the log2 of its bytes.
        size: u8,
        /// Whether a right shift keeps the sign.
        arithmetic: bool,
        /// Whether it shifts right.
        right: bool,
        /// The shift count.
        count: u8,
    },
    /// Each 64-bit lane rotated right by `count`.
    ///
    /// Of the input, or of two inputs' xor where `xor`.
    RotateRight {
        /// The rotation count.
        count: u8,
        /// Whether the rotated value is the two inputs' exclusive or.
        xor: bool,
    },
    /// An integer input in every lane, sized by log2 bytes.
    Splat(u8),
    /// A lane read as an integer.
    Extract {
        /// The lane size, as the log2 of its bytes.
        size: u8,
        /// Whether a narrow lane is sign-extended.
        signed: bool,
        /// The lane read.
        lane: u8,
    },
    /// The two inputs' bytes shuffled by the mask at this index of [`Graph::vectors`].
    Shuffle(u32),
    /// A float input in every lane of `size`.
    FloatSplat(u8),
    /// A lane read as the float it is.
    FloatExtract {
        /// The lane size, as the log2 of its bytes.
        size: u8,
        /// The lane read.
        lane: u8,
    },
    /// The vector input with one lane replaced by the second input.
    Replace {
        /// The lane size, as the log2 of its bytes.
        size: u8,
        /// The lane replaced.
        lane: u8,
        /// Whether the second input is a float.
        float: bool,
    },
    /// `v128.bitselect`, each bit the first input's where the third's is one, else the second's.
    BitSelect,
    /// Whether any bit of the vector is set (`v128.any_true`).
    AnyTrue,
    /// Whether every lane is nonzero, lanes sized by log2 bytes.
    AllTrue(u8),
    /// The lanes' sign bits gathered, lanes sized by log2 bytes.
    Bitmask(u8),
}

/// The conditions of [`Op::WasmCompare`], signed (`S`) or unsigned (`U`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmCond {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Less, signed.
    LtS,
    /// Less, unsigned.
    LtU,
    /// Greater, signed.
    GtS,
    /// Greater, unsigned.
    GtU,
    /// Less or equal, signed.
    LeS,
    /// Less or equal, unsigned.
    LeU,
    /// Greater or equal, signed.
    GeS,
    /// Greater or equal, unsigned.
    GeU,
}

/// The conversions of [`Op::WasmConvert`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmConvert {
    /// `f64.convert_i64_s`.
    F64FromI64S,
    /// `f64.convert_i64_u`.
    F64FromI64U,
    /// `i64.reinterpret_f64`.
    I64FromF64Bits,
    /// `f64.reinterpret_i64`.
    F64FromI64Bits,
    /// `f32.convert_i32_s`.
    F32FromI32S,
    /// `f32.convert_i32_u`.
    F32FromI32U,
    /// `f32.convert_i64_s`.
    F32FromI64S,
    /// `f32.convert_i64_u`.
    F32FromI64U,
    /// `i32.reinterpret_f32`.
    I32FromF32Bits,
    /// `f32.reinterpret_i32`.
    F32FromI32Bits,
    /// `f32.demote_f64`.
    F32FromF64,
    /// `f64.promote_f32`.
    F64FromF32,
    /// A float truncated toward zero, saturating, WebAssembly's `trunc_sat`.
    ///
    /// The trapping `trunc` is this behind [`Op::TrapIf`]s.
    Truncate {
        /// Whether the integer is signed.
        signed: bool,
        /// Whether the integer is an `i64`.
        wide: bool,
        /// Whether the float is an `f32`.
        single: bool,
    },
}

impl WasmConvert {
    /// Whether its operand is a float, and whether its answer is.
    #[must_use]
    pub(crate) const fn floats(self) -> (bool, bool) {
        match self {
            Self::F64FromI64S
            | Self::F64FromI64U
            | Self::F64FromI64Bits
            | Self::F32FromI32S
            | Self::F32FromI32U
            | Self::F32FromI64S
            | Self::F32FromI64U
            | Self::F32FromI32Bits => (false, true),
            Self::I64FromF64Bits | Self::I32FromF32Bits | Self::Truncate { .. } => (true, false),
            Self::F32FromF64 | Self::F64FromF32 => (true, true),
        }
    }
}

/// The float operators of [`Op::WasmFloat`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WasmFloat {
    /// `add`.
    Add,
    /// `sub`.
    Sub,
    /// `mul`.
    Mul,
    /// `div`.
    Div,
    /// `min`, a NaN where either is.
    Min,
    /// `max`, a NaN where either is.
    Max,
    /// The first's magnitude with the second's sign.
    Copysign,
    /// `neg`.
    Neg,
    /// `abs`.
    Abs,
    /// `sqrt`.
    Sqrt,
    /// `ceil`.
    Ceil,
    /// `floor`.
    Floor,
    /// `trunc`.
    Trunc,
    /// Rounding to the nearest integer, ties to even.
    Nearest,
}

impl WasmFloat {
    /// Whether it reads one operand, not two.
    #[must_use]
    pub(crate) const fn unary(self) -> bool {
        matches!(
            self,
            Self::Neg
                | Self::Abs
                | Self::Sqrt
                | Self::Ceil
                | Self::Floor
                | Self::Trunc
                | Self::Nearest
        )
    }
}

/// How a WebAssembly call through a table finds its callee ([`Op::WasmCallIndirect`]).
///
/// Where the context keeps its table views and its instance's number, how a view and a slot are
/// laid out, and the engine's two ways for a slot that does not answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WasmTables {
    /// Where the context keeps its table views.
    pub views: i32,
    /// Where the context keeps the first table's view itself, one load where `views` is two.
    pub first: i32,
    /// Where the context keeps its instance's number.
    pub instance: i32,
    /// Where a view keeps the address of its slots.
    pub view_slots: i32,
    /// Where a view keeps its length.
    pub view_len: i32,
    /// A slot's size, as a shift.
    pub slot_shift: u32,
    /// Where a slot keeps its code.
    pub slot_code: i32,
    /// The slot's instance and canonical type as one word.
    pub slot_key: i32,
    /// The slot's body in its instance's module, meaningful where the key is.
    pub slot_body: i32,
    /// The context of the slot's instance, which a call from another instance's code switches to.
    pub slot_context: i32,
    /// `fn(context, canonical, table, element) -> code`, null where there is none to call straight.
    pub resolve: u64,
    /// `fn(context, canonical, table, element, words, *words) -> status`.
    pub call_indirect: u64,
}

/// What a WebAssembly body's lowering needs of its convention ([`Graph::wasm`]).
///
/// Where the instance's context keeps what the body reads, how the engine numbers its traps, and
/// its trap function, handed over rather than known here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmBody {
    /// Where the context keeps the lowest stack address a body may run at.
    pub floor: i32,
    /// Where a trap writes down the address it left from.
    pub exit_pc: i32,
    /// Where a trap writes down its frame pointer.
    pub exit_fp: i32,
    /// The engine's `trapped`, which writes down the frames a trap is in.
    pub trapped: u64,
    /// The status for a stack overflow or a trap at a loop's doorbell.
    pub stack_overflow: u32,
    /// The status a body leaves with when the program is terminated.
    pub terminated: u32,
    /// The status of an access past the memory's length.
    pub out_of_bounds: u32,
    /// Where the context keeps its entry table.
    pub entries: i32,
    /// The body's own index in the entry table.
    pub itself: u32,
    /// The engine's `call`, `fn(context, index, words, *words) -> status`, for an empty entry.
    pub call: u64,
    /// Where the context keeps its tables, and how a slot of one is laid out.
    pub tables: WasmTables,
    /// The representations of its parameters.
    pub params: Vec<Repr>,
    /// The representation of its result, where it has one.
    pub result: Option<Repr>,
    /// Where the context keeps what the garbage-collected types' code reads.
    pub gc: WasmGc,
    /// What a `call_ref` reads.
    pub call_refs: WasmCallRefs,
    /// The inlined callees, in order.
    ///
    /// A node's `at` holds its instruction in its low 24 bits, its callee index plus one above.
    pub inlined: Vec<WasmInline>,
    /// The calls inside a region a clause watches, which write their status for [`Op::WasmCaught`].
    pub caught: Vec<NodeId>,
    /// Where the context keeps the status a caught call left.
    pub caught_at: i32,
    /// The code of each callee that had some when the body was built, called directly.
    ///
    /// Repointed when its code changes.
    pub direct: rustc_hash::FxHashMap<u32, u64>,
    /// References proven not null by a branch above, whose null checks were removed.
    pub proven: Vec<NodeId>,
}

/// A callee written out in place ([`WasmBody::inlined`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmInline {
    /// The callee's body, by its index in the module.
    pub body: u32,
    /// The call it stands for, as a node's instruction in the callee it is in.
    pub call: u32,
    /// The callee it is in, one more than its index, zero for the body itself.
    pub parent: u32,
}

/// How a `call_ref` finds its callee ([`Op::WasmCallRef`]).
///
/// The instance's caches, the engine's `call_ref`, and the hashed caches behind the sites'.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasmCallRefs {
    /// Where the context keeps the instance's caches.
    pub cache: i32,
    /// Where a cache keeps the reference it reached last.
    pub callee: i32,
    /// Where a cache keeps the code that reference ran.
    pub code: i32,
    /// A cache's size, as a shift.
    pub shift: u32,
    /// The engine's `call_ref`.
    pub function: u64,
    /// How many bytes past the first cache the hashed caches begin.
    pub hashed: u64,
    /// The mask of a hashed cache's index.
    pub mask: u32,
}

/// Where an instance's context keeps what struct and array code reads.
///
/// The compact cells' cage, the supertype display
/// ([`layout::WASM_DISPLAY`](crate::layout::WASM_DISPLAY)) and `refill`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasmGc {
    /// Where the context keeps the compact cells' cage.
    pub objects: i32,
    /// Where the context keeps the cell of the supertypes by depth.
    pub display: i32,
    /// The engine's `refill`.
    pub refill: u64,
}

/// The answers of `left instanceof C` for a constant `C`, by left layout.
///
/// Holds while `C` keeps `right_shape` and its `prototype_slot` holds `prototype`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstanceCases {
    /// `C`, the right side.
    pub right: u32,
    /// The layout `C` must keep.
    pub right_shape: u32,
    /// `C`'s slot for its `prototype`.
    pub prototype_slot: u32,
    /// `right_shape`'s capacity, where `prototype_slot` is in a record of that layout.
    pub capacity: crate::layout::Capacity,
    /// The `prototype` the slot must hold.
    pub prototype: u32,
    /// The left layouts the cases name, [`u32::MAX`] for no entry.
    pub layouts: [u32; 4],
    /// Bit `k` is the answer for `layouts[k]`.
    pub answers: u8,
}

/// [`InstanceCases::layouts`]' word for a left side that is no object.
pub const INSTANCE_PRIMITIVE: u32 = u32::MAX - 1;

/// The whole body, one arena of nodes, and the blocks that order them.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// Compilation policy carried unchanged through graph construction and worker hand-off.
    pub tier: crate::CompilationTier,
    /// Whether the optimizer unrolls small innermost loops.
    pub unroll: bool,
    /// Whether every turn of every loop keeps its poll, as a step budget counts them.
    pub counted: bool,
    /// Whether the body has an exception handler the graph does not hold (`truncate`).
    pub handles: bool,
    /// Whether the body was built after its function first caught, so that a throw into its
    /// `catch` is caught in place rather than handed to the interpreter.
    pub catches_in_place: bool,
    /// Every node of the body, by its number.
    pub nodes: Vec<Node>,
    /// Every block of the body, by its number.
    pub blocks: Vec<Block>,
    /// The body's validity byte, checked by [`Op::CheckValid`].
    pub validity: Option<u32>,
    /// The body the nodes being added are built from, a node's [`Node::bet`].
    pub body: u32,
    /// A WebAssembly body's convention (`CompilationTier::Wasm`), `None` for JavaScript.
    pub wasm: Option<WasmBody>,
    /// The `v128` constants and shuffle masks a WebAssembly body names, by index.
    pub vectors: Vec<u128>,
    /// Which inlined callee the nodes being added are in, an index into [`Graph::origins`].
    ///
    /// Plus one, zero for the body itself, so traces name inlined frames.
    pub context: u32,
    /// For every node, the context it was added in.
    pub contexts: Vec<u32>,
    /// Where each callee was written out in place, by its context less one.
    pub origins: Vec<Origin>,
    /// How much inlining budget the body's callees took, kept for later plans.
    pub inlined: u32,
    /// What the code assumes of the heap without checking.
    ///
    /// Checked again at the install, so a stale graph is never installed.
    pub dependencies: Vec<Dependency>,
    /// The frame words a hand-back writes, by the node that can leave.
    ///
    /// Absolute slots, since inlined callees stack frames. A slot never written is absent.
    pub deopt_frame: NodeMap<Vec<(u32, NodeId)>>,
    /// What must be stored before a node's hand-back publishes the frame.
    ///
    /// A field a loop keeps in a register is written back first, before the frame words.
    pub writeback: NodeMap<Vec<Writeback>>,
    /// The objects a hand-back must build before it publishes the frame (`escape`).
    pub materialize: NodeMap<Vec<Made>>,
    /// The calls that throw into a handler of their own body, inside a `try`.
    ///
    /// Such a node carries a frame, and a throw hands it to the interpreter to unwind in.
    pub catching: NodeMap<()>,
    /// The calls whose throw the body catches itself, answering `THREW` to a branch.
    pub caught: std::collections::BTreeSet<NodeId>,
    /// The blocks holding a call no run has made yet.
    ///
    /// A use there takes no register from one a loop reads every turn.
    pub cold: std::collections::BTreeSet<BlockId>,
    /// Checks stay where they are, since a lifted check of this body once failed.
    pub checks_stay: bool,
    /// The checks that stay where they are, one lifted from their site having failed.
    ///
    /// A loop that runs no turn was entered with what the check refuses, as a copy loop is with
    /// nothing to copy from. The other loops of the body keep lifting theirs.
    pub stays: std::collections::BTreeSet<NodeId>,
    /// Printed as the passes leave it (`ROCKJUMPER_JIT_DUMP_CODE`), on any compiling thread.
    pub printed: bool,
    /// Double runs hold raw double bits (`Config::raw_doubles`).
    pub raw_doubles: bool,
    /// The plain array layout whose holes read as NaN, `None` without the protector.
    pub plain_array: Option<u32>,
    /// The layout of the realm's plain arrays, which only arrays have.
    pub array_layout: Option<u32>,
    /// The [`Op::ArrayLength`]s whose input is proved an array where they stand.
    pub known_arrays: NodeMap<()>,
    /// The array operations whose array is known to have their layout where they stand.
    pub known_plain: NodeMap<()>,
    /// The body depends on no prototype having an element ([`Dependency::NoElements`]).
    pub no_elements: bool,
    /// The checks `hoist` put before a loop, which can fail where the original would not.
    ///
    /// The hand-back says so (`Exit::lifted`).
    pub lifted: NodeMap<()>,
    /// The lifted kind checks narrowed to what their sites met (`Exit::narrowed`).
    pub narrowed: NodeMap<()>,
    /// Whether a lifted kind check may be narrowed, unless one of this body's failed.
    pub narrows: bool,
    /// The sites that bet before the interpreter had met anything at them (`Exit::guessed`).
    pub guessed: rustc_hash::FxHashSet<(u32, Site)>,
    /// The layout a field access's object is known to have where it stands.
    ///
    /// So `hoist` may move a read past a write of the same slot of another layout.
    pub access_layouts: NodeMap<u32>,
    /// The frame position each loop header phi carries, naming its [`Site::local`].
    pub carried: NodeMap<u32>,
    /// The carried values whose bets have lost, by body and [`Site::local`], and which bet.
    ///
    /// `Int32` where only an integer bet lost, `Float64` where a number's did.
    pub lost_locals: std::collections::BTreeMap<(u32, Site), Repr>,
    /// The instructions whose integer bets have lost, which `truncate` does not bet again.
    pub lost_ints: std::collections::BTreeSet<(u32, Site)>,
    /// The instructions whose integer bets lost again, where `truncate` stops betting.
    pub lost_integers: std::collections::BTreeSet<(u32, Site)>,
    /// What `instanceof` of a constant right side answered for each left layout.
    pub instance_cases: Vec<InstanceCases>,
    /// Where the engine may enter this body part-way, the entry index and block.
    pub entries: Vec<(usize, BlockId)>,
    /// How many parameters the body takes, `this` included.
    pub parameters: u32,
    /// How many locals its frame has.
    pub locals: u32,
    /// How a suspendable body is entered after a stop.
    pub resumed: Option<Resumed>,
    /// The receiver is a fresh object only this base class constructor holds (`stores`).
    pub fresh_receiver: bool,
    /// The body is a class constructor's, refusing a call without `new`.
    pub class_constructor: bool,
    /// The body keeps its callee in a frame slot for a legacy `f.caller`.
    ///
    /// Only for a plain sloppy body ([`abi::frame`]).
    ///
    /// [`abi::frame`]: crate::abi::frame
    pub keep_callee: bool,
    /// The realm the body was made in, whose intrinsics it holds as constants.
    ///
    /// Its way in hands a call from any other realm to the engine's own call.
    pub realm: Option<u32>,
    /// `undefined`, `null`, `true` and `false` as interned names, for the keyed probe.
    pub literal_names: Option<[u32; 4]>,
}

/// How a suspendable body may be resumed ([`Graph::resumed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Resumed {
    /// By anything, since nothing after a stop reads the caller's arguments.
    Bare,
    /// Only by the engine, which passes the arguments an `arguments` object reads.
    WithArguments,
}

impl Graph {
    /// The graph to stderr, as `ROCKJUMPER_JIT_DUMP_CODE` and `ROCKJUMPER_WASM_DUMP_OPT` print.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub fn print(&self, what: &str) {
        eprintln!("[jit] --- {what}");
        for block in &self.blocks {
            eprintln!(
                "[jit] b{} at {} preds {:?} end {:?}",
                block.id.0, block.at, block.predecessors, block.end
            );
            for &phi in &block.phis {
                let held = self.node(phi);
                eprintln!("[jit]     phi v{} {:?} {:?}", phi.0, held.repr, held.inputs);
            }
            for &node in &block.nodes {
                let held = self.node(node);
                eprintln!(
                    "[jit]     v{} {:?} {:?} {:?} @{}",
                    node.0, held.repr, held.op, held.inputs, held.at
                );
            }
        }
    }

    /// A node added to no block, which the caller places.
    ///
    /// # Panics
    /// Panics when the graph already holds four billion nodes.
    pub fn add(&mut self, op: Op, inputs: Vec<NodeId>, repr: Repr, ty: Type, at: u32) -> NodeId {
        let id = NodeId(u32::try_from(self.nodes.len()).expect("four billion nodes"));
        self.nodes.push(Node {
            op,
            inputs,
            repr,
            ty,
            at,
            bet: (self.body, Site::instruction(at)),
        });
        self.contexts.push(self.context);
        id
    }

    /// Into an inlined callee called by `body`'s instruction `at`.
    pub fn enter(&mut self, body: u32, at: u32, receiver: NodeId, callee: NodeId) -> u32 {
        let before = self.context;
        let receiver = match self.node(receiver).op {
            Op::Constant(bits) => bits,
            Op::Receiver if before == 0 => Origin::INCOMING,
            _ => Origin::UNKNOWN,
        };
        // The callee only where it is a constant closure, a legacy `.caller` names it, and an
        // unknown one leaves `null` rather than guessing.
        let callee = match self.node(callee).op {
            Op::Constant(bits) => bits,
            _ => Origin::UNKNOWN,
        };
        // The builder makes the graph the callee's before it enters it.
        let inlined = self.body;
        self.origins.push(Origin {
            parent: before,
            body,
            at,
            receiver,
            callee,
            inlined,
        });
        self.context = self.origins.len() as u32;
        before
    }

    /// Back in the caller, whose context [`Graph::enter`] answered.
    pub fn leave(&mut self, before: u32) {
        self.context = before;
    }

    /// The frames a node stands in, outermost first, appended to `out`.
    ///
    /// Each body, instruction, receiver and function ([`Origin`]), unknown where not known.
    pub(crate) fn chain_into(&self, node: NodeId, out: &mut Vec<(u32, u32, u64, u64)>) {
        let held = self.node(node);
        let first = out.len();
        out.push((
            held.bet.0,
            held.bet.1.instruction_at().unwrap_or(held.at),
            Origin::UNKNOWN,
            Origin::UNKNOWN,
        ));
        let mut context = self.contexts.get(node.0 as usize).copied().unwrap_or(0);
        while context != 0 {
            let origin = self.origins[context as usize - 1];
            out.push((origin.body, origin.at, origin.receiver, origin.callee));
            context = origin.parent;
        }
        out[first..].reverse();
    }

    /// A copy of a node elsewhere, still the original's bet, as `hoist` makes.
    pub(crate) fn add_copy(&mut self, of: NodeId, inputs: Vec<NodeId>, at: u32) -> NodeId {
        let original = self.node(of);
        let (op, repr, ty, bet) = (
            original.op.clone(),
            original.repr,
            original.ty,
            original.bet,
        );
        let id = self.add(op, inputs, repr, ty, at);
        self.nodes[id.0 as usize].bet = bet;
        self.contexts[id.0 as usize] = self.contexts[of.0 as usize];
        id
    }

    /// Every mention of a value in the graph, replaced, chains resolved.
    ///
    /// The one place that reaches inputs, ends, frame words, put-backs and built objects.
    pub(crate) fn substitute(&mut self, replaced: &std::collections::BTreeMap<NodeId, NodeId>) {
        if replaced.is_empty() {
            return;
        }
        let resolved = resolved_replacements(replaced, self.nodes.len());
        let settled = |mut id: NodeId| {
            if let Some(resolved) = &resolved {
                return resolved
                    .get(id.0 as usize)
                    .copied()
                    .filter(|to| to.0 != u32::MAX)
                    .unwrap_or(id);
            }
            // A chain cannot be longer than the map, and stopping there keeps a cycle from
            // spinning.
            for _ in 0..=replaced.len() {
                match replaced.get(&id) {
                    Some(&to) => id = to,
                    None => break,
                }
            }
            id
        };
        for node in &mut self.nodes {
            for input in &mut node.inputs {
                *input = settled(*input);
            }
        }
        for block in &mut self.blocks {
            block.end.rewrite_reads(&settled);
        }
        self.rewrite_tails(&settled);
    }

    /// Everything the tail of this node reads.
    ///
    /// Its frame words, put-backs and built objects, one question every pass asks.
    #[must_use]
    pub(crate) fn tail_reads(&self, node: NodeId) -> Vec<NodeId> {
        let mut held: Vec<NodeId> = Vec::new();
        self.each_tail_read(node, |value| held.push(value));
        held
    }

    /// [`Graph::tail_reads`] without the list, since every pass asks it of every node.
    pub(crate) fn each_tail_read(&self, node: NodeId, mut read: impl FnMut(NodeId)) {
        if let Some(words) = self.deopt_frame.get(&node) {
            for &(_, value) in words {
                read(value);
            }
        }
        if let Some(backs) = self.writeback.get(&node) {
            for one in backs {
                read(one.object);
                read(one.value);
            }
        }
        if let Some(made) = self.materialize.get(&node) {
            for one in made {
                one.fields.iter().for_each(|&(_, value)| read(value));
            }
        }
    }

    /// Every value a tail reads, put through `settled`, the writing half of [`Graph::tail_reads`].
    pub(crate) fn rewrite_tails(&mut self, settled: &dyn Fn(NodeId) -> NodeId) {
        // A tail may occur in all three maps, and each occurrence of a value needs one rewrite,
        // without a vector of the union of keys.
        for words in self.deopt_frame.values_mut() {
            for (_, value) in words {
                *value = settled(*value);
            }
        }
        for backs in self.writeback.values_mut() {
            for one in backs {
                one.object = settled(one.object);
                one.value = settled(one.value);
            }
        }
        for made in self.materialize.values_mut() {
            for one in made {
                one.object = settled(one.object);
                for (_, value) in &mut one.fields {
                    *value = settled(*value);
                }
            }
        }
    }

    /// The same for one node's tail, for a pass that rewrites per block.
    pub(crate) fn rewrite_tail_of(&mut self, node: NodeId, settled: &dyn Fn(NodeId) -> NodeId) {
        if let Some(words) = self.deopt_frame.get_mut(&node) {
            for (_, value) in words.iter_mut() {
                *value = settled(*value);
            }
        }
        if let Some(backs) = self.writeback.get_mut(&node) {
            for one in backs.iter_mut() {
                one.object = settled(one.object);
                one.value = settled(one.value);
            }
        }
        if let Some(made) = self.materialize.get_mut(&node) {
            for one in made.iter_mut() {
                one.object = settled(one.object);
                for (_, value) in &mut one.fields {
                    *value = settled(*value);
                }
            }
        }
    }

    /// Adds an empty block for the bytecode at `at` and returns it.
    ///
    /// # Panics
    /// Panics when the graph already holds four billion blocks.
    pub fn block(&mut self, at: u32) -> BlockId {
        let id = BlockId(u32::try_from(self.blocks.len()).expect("four billion blocks"));
        self.blocks.push(Block {
            id,
            predecessors: Vec::new(),
            phis: Vec::new(),
            nodes: Vec::new(),
            end: End::Open,
            at,
        });
        id
    }

    /// The node of this number.
    #[must_use]
    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    /// The node of this number, to change.
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.0 as usize]
    }

    /// Which `typeof` name a value known at build time answers, numbered as [`Op::TypeOfIs`] does.
    ///
    /// From a constant's bits or what the builder knew.
    #[must_use]
    pub fn type_name(&self, id: NodeId) -> Option<u8> {
        use crate::layout::{
            FALSE, NULL, TAG_BASE, TAG_BIGINT, TAG_INT, TAG_MASK, TAG_STRING, TAG_SYMBOL, TRUE,
            UNDEFINED,
        };
        let node = self.node(id);
        if let Op::Constant(bits) = node.op {
            return match bits {
                UNDEFINED => Some(0),
                NULL => Some(1),
                TRUE | FALSE => Some(2),
                _ if bits < TAG_BASE || bits & TAG_MASK == TAG_INT => Some(3),
                _ => match bits & TAG_MASK {
                    TAG_STRING => Some(4),
                    TAG_SYMBOL => Some(5),
                    TAG_BIGINT => Some(6),
                    _ => None,
                },
            };
        }
        match (node.repr, node.ty) {
            (Repr::Int32 | Repr::Float64, _) | (_, Type::Int32 | Type::Number) => Some(3),
            (Repr::Bool, _) | (_, Type::Bool) => Some(2),
            (_, Type::String) => Some(4),
            (_, Type::Undefined) => Some(0),
            (_, Type::Null) => Some(1),
            _ => None,
        }
    }

    /// A hand-back still describing the end of this block, for a check added there.
    ///
    /// Only where nothing after its node calls, writes or allocates ([`repr`],
    /// [`hoist`]).
    ///
    /// [`repr`]: super::repr
    /// [`hoist`]: super::hoist
    #[must_use]
    pub(crate) fn frame_at_end(&self, block: BlockId) -> Option<NodeId> {
        let nodes = &self.at(block).nodes;
        let last = nodes
            .iter()
            .rposition(|held| self.deopt_frame.contains_key(held))?;
        let effected = nodes[last..].iter().any(|&held| {
            let effects = super::effects::Effects::of(&self.node(held).op);
            effects.calls
                || effects.writes_field
                || effects.writes_scope
                || effects.writes_any_elements()
                || effects.writes_typed
                || effects.allocates
                || effects.reshapes
        });
        (!effected).then_some(nodes[last])
    }

    /// The checkpoints taken out once nothing borrows their hand-backs.
    pub(crate) fn drop_checkpoints(&mut self) {
        let mut any = false;
        for block in &mut self.blocks {
            let before = block.nodes.len();
            block
                .nodes
                .retain(|&held| self.nodes[held.0 as usize].op != Op::Checkpoint);
            any |= block.nodes.len() != before;
        }
        if any {
            let nodes = &self.nodes;
            self.deopt_frame
                .retain(|&held, _| nodes[held.0 as usize].op != Op::Checkpoint);
            self.materialize
                .retain(|&held, _| nodes[held.0 as usize].op != Op::Checkpoint);
            self.writeback
                .retain(|&held, _| nodes[held.0 as usize].op != Op::Checkpoint);
        }
    }

    /// The blocks the body is entered at, the first and each OSR entry.
    ///
    /// Any other block without predecessors is unreachable, not an entry.
    #[must_use]
    pub(crate) fn roots(&self) -> Vec<BlockId> {
        let mut held = vec![BlockId(0)];
        for &(_, block) in &self.entries {
            if !held.contains(&block) {
                held.push(block);
            }
        }
        held
    }

    /// The block of this number.
    #[must_use]
    pub fn at(&self, id: BlockId) -> &Block {
        &self.blocks[id.0 as usize]
    }

    /// The block of this number, to change.
    pub fn at_mut(&mut self, id: BlockId) -> &mut Block {
        &mut self.blocks[id.0 as usize]
    }

    /// Checks every way the graph can be wrong, on every compile once the passes are done.
    ///
    /// # Errors
    /// The first thing that is wrong, named.
    ///
    /// # Panics
    /// Panics when the graph holds four billion nodes, which no graph that was built can.
    pub(crate) fn verify(&self, settled: bool) -> Result<(), crate::Refusal> {
        Ok(self.faults(settled)?)
    }

    /// The first fault [`Graph::verify`] finds, in words.
    pub(crate) fn faults(&self, settled: bool) -> Result<(), String> {
        for block in &self.blocks {
            if block.end == End::Open {
                return Err(format!(
                    "block {:?} at {} was never ended",
                    block.id, block.at
                ));
            }
            // A way the block that goes there does not count is a jump with no phi moves, its phis
            // keep what the last way in left them.
            if let Some(to) = block
                .end
                .successors()
                .into_iter()
                .find(|&to| !self.at(to).predecessors.contains(&block.id))
            {
                return Err(format!(
                    "block {:?} goes to {to:?}, which does not count it among its ways in",
                    block.id
                ));
            }
            for &phi in &block.phis {
                let node = self.node(phi);
                if node.op != Op::Phi {
                    return Err(format!(
                        "{phi:?} is among block {:?}'s phis and is {:?}",
                        block.id, node.op
                    ));
                }
                if node.inputs.len() != block.predecessors.len() {
                    return Err(format!(
                        "{phi:?} has {} inputs and block {:?} has {} predecessors",
                        node.inputs.len(),
                        block.id,
                        block.predecessors.len()
                    ));
                }
            }
            for &held_id in &block.nodes {
                let held = held_id;
                let node = self.node(held);
                if node.op == Op::Phi {
                    return Err(format!(
                        "{held:?} is a phi among block {:?}'s nodes",
                        block.id
                    ));
                }
                for &input in &node.inputs {
                    if input.0 as usize >= self.nodes.len() {
                        return Err(format!("{held:?} reads {input:?}, which is not a node"));
                    }
                }
                // A reference or a cell's handle, what an address and a null check of an object
                // read.
                if matches!(
                    node.op,
                    Op::WasmObject
                        | Op::WasmBarrier
                        | Op::WasmNonNull { object: true, .. }
                        | Op::WasmCast {
                            given: (_, true),
                            ..
                        }
                ) && let Some(&reference) = node.inputs.first()
                    && !matches!(self.node(reference).repr, Repr::Tagged | Repr::Int32)
                {
                    return Err(format!(
                        "{:?} reads {reference:?}, which is {:?}",
                        node.op,
                        self.node(reference).repr
                    ));
                }
                for (which, &input) in node.inputs.iter().enumerate() {
                    if let Some(wanted) = wants_at(&node.op, which) {
                        let repr = self.node(input).repr;
                        if repr != wanted {
                            return Err(format!(
                                "{:?} wants {wanted:?} for input {which} and {input:?} is {repr:?}",
                                node.op
                            ));
                        }
                    }
                }
            }
            // A phi's inputs are in its representation, checked only after [`super::repr`] chose
            // them, since before that a phi is `Tagged` on purpose.
            for &phi in &block.phis {
                if !settled {
                    break;
                }
                let wanted = self.node(phi).repr;
                for (which, &input) in self.node(phi).inputs.iter().enumerate() {
                    let held = self.node(input).repr;
                    if held != wanted {
                        return Err(format!(
                            "phi v{} is {wanted:?} and its input {which} v{} is {held:?}",
                            phi.0, input.0
                        ));
                    }
                }
            }
            for successor in block.end.successors() {
                let held = self.at(successor);
                if !held.predecessors.contains(&block.id) {
                    return Err(format!(
                        "block {:?} goes to {successor:?}, which does not list it",
                        block.id
                    ));
                }
            }
            if let End::Switch { value, .. } = block.end
                && settled
                && self.node(value).repr != Repr::Int32
            {
                return Err(format!(
                    "block {:?} switches on v{}, which is {:?}",
                    block.id,
                    value.0,
                    self.node(value).repr
                ));
            }
        }
        // Every used node is in exactly one block, since an unplaced node is never lowered and a
        // doubly placed one is lowered at the wrong place.
        let mut placed = vec![false; self.nodes.len()];
        for block in &self.blocks {
            for &held in block.nodes.iter().chain(&block.phis) {
                if std::mem::replace(&mut placed[held.0 as usize], true) {
                    return Err(format!(
                        "v{} ({:?}) is placed twice, the second time in {:?}",
                        held.0,
                        self.node(held).op,
                        block.id
                    ));
                }
            }
        }
        let mut used = vec![false; self.nodes.len()];
        for block in &self.blocks {
            for &held in block.nodes.iter().chain(&block.phis) {
                for &input in &self.node(held).inputs {
                    used[input.0 as usize] = true;
                }
            }
            for value in block.end.reads() {
                used[value.0 as usize] = true;
            }
        }
        for block in &self.blocks {
            for &node in block.nodes.iter().chain(&block.phis) {
                self.each_tail_read(node, |value| used[value.0 as usize] = true);
            }
        }
        // An object [`super::escape`] took apart is in no block, read only by hand-back frames.
        let built: std::collections::BTreeSet<NodeId> = self
            .materialize
            .values()
            .flatten()
            .map(|one| one.object)
            .collect();
        for (index, node) in self.nodes.iter().enumerate() {
            let id = NodeId(u32::try_from(index).expect("four billion nodes"));
            if placed[index]
                || !used[index]
                || matches!(node.op, Op::Parameter(_))
                || built.contains(&id)
            {
                continue;
            }
            return Err(format!(
                "v{index} is {:?}, is used, and is in no block",
                node.op
            ));
        }
        self.verify_dominance()
    }

    /// Every value is made on every way to where it is read ([`dominance`]).
    ///
    /// [`dominance`]: super::dominance
    fn verify_dominance(&self) -> Result<(), String> {
        let dominators = super::dominance::Dominators::of(self);
        // Where each placed node is, its block, and its place there, the phis at 0, the nodes from
        // 1, and the block's end after them.
        let mut home: Vec<Option<(BlockId, usize)>> = vec![None; self.nodes.len()];
        for block in &self.blocks {
            for &phi in &block.phis {
                home[phi.0 as usize] = Some((block.id, 0));
            }
            for (at, &node) in block.nodes.iter().enumerate() {
                home[node.0 as usize] = Some((block.id, at + 1));
            }
        }
        let made_before = |value: NodeId, block: BlockId, place: usize| match home[value.0 as usize]
        {
            // Parameters, and the objects a tail builds, are in no block by design.
            None => true,
            Some((there, at)) if there == block => at < place,
            Some((there, _)) => dominators.dominates(there, block),
        };
        for block in self.blocks.iter().filter(|block| dominators.runs(block.id)) {
            for &phi in &block.phis {
                for (&input, &from) in self.node(phi).inputs.iter().zip(&block.predecessors) {
                    if !made_before(input, from, usize::MAX) {
                        return Err(format!(
                            "phi v{} in {:?} reads v{} from {from:?}, which v{} is not made on every way to",
                            phi.0, block.id, input.0, input.0
                        ));
                    }
                }
            }
            for (at, &node) in block.nodes.iter().enumerate() {
                let mut unmade = self
                    .node(node)
                    .inputs
                    .iter()
                    .copied()
                    .find(|&input| !made_before(input, block.id, at + 1));
                if unmade.is_none() {
                    self.each_tail_read(node, |input| {
                        if unmade.is_none() && !made_before(input, block.id, at + 1) {
                            unmade = Some(input);
                        }
                    });
                }
                if let Some(input) = unmade {
                    return Err(format!(
                        "v{} ({:?}) in {:?} reads v{} ({:?}), which is not made on every way there",
                        node.0,
                        self.node(node).op,
                        block.id,
                        input.0,
                        self.node(input).op
                    ));
                }
            }
            for value in block.end.reads() {
                if !made_before(value, block.id, usize::MAX) {
                    return Err(format!(
                        "the end of {:?} reads v{}, which is not made on every way there",
                        block.id, value.0
                    ));
                }
            }
        }
        Ok(())
    }
}

impl End {
    /// The same end with every target put through `to`.
    #[must_use]
    pub fn retargeted(&self, to: impl Fn(BlockId) -> BlockId) -> Self {
        match self {
            Self::Goto(target) => Self::Goto(to(*target)),
            Self::Branch {
                condition,
                then_to,
                else_to,
            } => Self::Branch {
                condition: *condition,
                then_to: to(*then_to),
                else_to: to(*else_to),
            },
            Self::Switch {
                value,
                base,
                cases,
                default,
            } => Self::Switch {
                value: *value,
                base: *base,
                cases: cases.iter().map(|&case| to(case)).collect(),
                default: to(*default),
            },
            Self::Return(value) => Self::Return(*value),
            Self::Deopt { at } => Self::Deopt { at: *at },
            Self::Open => Self::Open,
        }
    }

    /// Where control can go from here.
    ///
    /// Each successor once, however many ways lead to it, a block lists a predecessor once, and a
    /// table sends many cases to one clause.
    #[must_use]
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            Self::Goto(to) => vec![*to],
            Self::Branch {
                then_to, else_to, ..
            } => vec![*then_to, *else_to],
            Self::Switch { cases, default, .. } => {
                let mut held: Vec<BlockId> = Vec::new();
                // A long table looks a target up in a set, by the list alone it would be quadratic.
                let mut seen = std::collections::HashSet::new();
                for &to in cases.iter().chain(std::iter::once(default)) {
                    let new = if cases.len() > 16 {
                        seen.insert(to)
                    } else {
                        !held.contains(&to)
                    };
                    if new {
                        held.push(to);
                    }
                }
                held
            }
            Self::Return(_) | Self::Deopt { .. } | Self::Open => Vec::new(),
        }
    }

    /// The values this end reads.
    #[must_use]
    pub(crate) fn reads(&self) -> std::option::IntoIter<NodeId> {
        match *self {
            Self::Branch { condition, .. } => Some(condition),
            Self::Switch { value, .. } | Self::Return(value) => Some(value),
            Self::Goto(_) | Self::Deopt { .. } | Self::Open => None,
        }
        .into_iter()
    }

    /// The same end with every value it reads put through `settled`.
    #[must_use]
    pub(crate) fn reading(&self, settled: &dyn Fn(NodeId) -> NodeId) -> Self {
        let mut end = self.clone();
        end.rewrite_reads(settled);
        end
    }

    /// Rewrite values in place, switch targets and the input buffers keep their allocations.
    pub(crate) fn rewrite_reads(&mut self, settled: &dyn Fn(NodeId) -> NodeId) {
        match self {
            Self::Branch { condition, .. } => *condition = settled(*condition),
            Self::Switch { value, .. } | Self::Return(value) => *value = settled(*value),
            Self::Goto(_) | Self::Deopt { .. } | Self::Open => {}
        }
    }
}

/// The body and instruction a call to the engine was made from, for the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OperatorSite {
    /// The body the call was made from.
    pub code: u32,
    /// The instruction in that body.
    pub at: u32,
}

/// How many words a forwarded or spread `apply` passes in place.
///
/// More than this and the engine makes the call.
pub const APPLY_FORWARDED: u32 = 16;

/// The most parts one [`RuntimeCall::Concat`] joins.
pub const CONCAT_MOST: u32 = 16;

/// How many arguments a forwarded call passes before the forwarded words.
pub const APPLY_LEADING: usize = crate::backend::RUNTIME_REGISTERS - 6;

/// What one argument of an [`Op::CallFast`] is, two bits of its `kinds`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum FastKind {
    /// An integer, in a general register.
    Int32 = 0,
    /// A double, in a float register.
    Float64 = 1,
    /// A boolean, in a general register.
    Bool = 2,
    /// A machine word, an address or a count, in a general register as it is.
    ///
    /// Half of a string's or a byte view's pair, the units and how many.
    Word = 3,
}

impl FastKind {
    /// The kind of argument `at` of a packed set.
    #[must_use]
    pub(crate) fn of(kinds: u16, at: usize) -> Self {
        match kinds >> (2 * at) & 3 {
            0 => Self::Int32,
            1 => Self::Float64,
            2 => Self::Bool,
            _ => Self::Word,
        }
    }

    /// How compiled code holds an argument of this kind.
    #[must_use]
    pub(crate) const fn repr(self) -> Repr {
        match self {
            Self::Int32 => Repr::Int32,
            Self::Float64 => Repr::Float64,
            Self::Bool => Repr::Bool,
            Self::Word => Repr::Address,
        }
    }
}

/// The kinds of a call's arguments, packed for [`Op::CallFast`], eight at most.
#[must_use]
pub fn pack_fast_kinds(kinds: &[FastKind]) -> u16 {
    kinds
        .iter()
        .enumerate()
        .fold(0, |packed, (at, &kind)| packed | (kind as u16) << (2 * at))
}

/// The most arguments [`RuntimeCall::Bind`] binds, its target and `this` beside them making the
/// four inputs [`RuntimeCall::most_inputs`] gives it.
pub const BOUND_MOST: u32 = 2;

/// The most arguments [`RuntimeCall::ArgumentsOf`] takes, fitting the runtime call registers.
pub const ARGUMENTS_MOST: usize = crate::backend::RUNTIME_REGISTERS - 3;

/// What a call of a function with a list of arguments is written as ([`RuntimeCall::ApplyArray`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum ApplyKind {
    /// `f.apply(t, list)`, where a list that is `undefined` or `null` is no arguments.
    Apply,
    /// `Reflect.apply(f, t, list)`, where the list must be an array-like object, else a
    /// `TypeError`.
    Reflect,
    /// `f(...list)` with the one spread argument, read by the list's iterator.
    Spread,
}

/// Which shim an [`Op::Runtime`] calls, and the inputs each kind takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum RuntimeCall {
    /// Throws the value, never answering, `code` and `at` placing it for a report.
    Throw {
        /// The body it is thrown from.
        code: u32,
        /// The instruction it is thrown from.
        at: u32,
    },
    /// `GetSuperConstructor` of an unknown constructor.
    SuperConstructor,
    /// The object base constructor `function` makes for an unknown `new.target`, a call.
    ThisFor {
        /// The base constructor.
        function: u32,
    },
    /// What the realm's `Object` makes for a `super(…)` with an unknown `new.target`.
    ObjectFor {
        /// The realm's `Object`.
        function: u32,
    },
    /// A proxy trap's read answer, vouched for by its target (`Engine::check_invariant_read`).
    ///
    /// Inputs the target and the answer, `key` the name read.
    ProxyVouch {
        /// The name read, as a value's bits.
        key: u64,
    },
    /// The class's private methods and field initializers run on the instance `super()` answered.
    FieldInitializers,
    /// A global by name the engine's way, `undefined` for an undeclared one where `or_undefined`.
    GetGlobal {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
        /// Whether a name nothing declares answers `undefined` rather than throwing.
        or_undefined: bool,
    },
    /// A global written by name, through the site's line, the engine's way. The input is the value.
    SetGlobal {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// A private member read the engine's way.
    GetPrivate {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// A private member written the engine's way, as [`RuntimeCall::GetPrivate`] reads one.
    SetPrivate {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// A private member defined the engine's way, as [`RuntimeCall::GetPrivate`] reads one.
    DefinePrivate {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// `for…of`'s opening, the iterator, its `next` left for the [`Op::NameReceiver`] after.
    OpenIterator,
    /// `for await…of`'s, the same of the iterable's async iterator.
    OpenAsyncIterator,
    /// `for await…of`'s step, an async generator asked directly or `next` called.
    NextForAwait,
    /// An async iterator abandoned, its `return` called, [`abi::DONE`] where nothing waits.
    ///
    /// [`abi::DONE`]: crate::abi::DONE
    AsyncClose {
        /// Whether anything that goes wrong is dropped, for a throw out of the loop.
        quiet: bool,
    },
    /// What an awaited `return` gave back, a `TypeError` where it is no object. The input is that.
    AsyncCloseCheck,
    /// An awaited iterator result's `value`, or [`abi::DONE`] where it is done.
    ///
    /// [`abi::DONE`]: crate::abi::DONE
    IteratorStep,
    /// One iterator step, the element or [`abi::DONE`].
    ///
    /// [`abi::DONE`]: crate::abi::DONE
    IteratorNext,
    /// `...rest` in an array destructuring, the iterator's remaining values in an array, none where
    /// its done flag says it finished.
    IteratorRest,
    /// One iterator step whose element is dropped.
    IteratorSkip,
    /// An iterator abandoned early, closed where not finished.
    IteratorClose {
        /// Whether the loop is left by a throw, whose error outranks the close's.
        quiet: bool,
    },
    /// A template literal's parts made strings and joined in one pass, at most [`CONCAT_MOST`].
    ///
    /// All strings are joined in place, anything else by the engine. `strings` where all are known
    /// strings.
    Concat {
        /// How many parts are joined.
        count: u32,
        /// Whether every part is known to be a string.
        strings: bool,
    },
    /// `a + b` of two checked strings.
    ///
    /// `in_place` writes onto the loop's own string where it is the last turn's (`builders`).
    JoinStrings {
        /// Whether the right half may be written onto the left one in place.
        in_place: bool,
    },
    /// `startsWith`, `endsWith`, `includes`, `indexOf` or `localeCompare` of two checked strings.
    ///
    /// No argument converted.
    StringSearch {
        /// Which method, 0 to 4.
        which: u8,
    },
    /// The same searches from a checked position, clamped as the methods clamp it.
    StringSearchFrom {
        /// Which method, 0, 2 or 3.
        which: u8,
    },
    /// `s.slice(a, b)` or `s.substring(a, b)` of checked operands.
    StringSlice {
        /// Whether it is `substring` rather than `slice`.
        substring: bool,
    },
    /// `s.toLowerCase()` or `s.toUpperCase()` of a checked string.
    ChangeCase {
        /// Whether it is `toUpperCase`.
        upper: bool,
    },
    /// `a.indexOf(x)`, a run searched by bits for an object or canonical string.
    ArrayIndexOf,
    /// `a.includes(x)`, searched as [`RuntimeCall::ArrayIndexOf`] is, a boolean.
    ArrayIncludes,
    /// `a.at(i)`, an element of a dense run read in place. Inputs the receiver and the index.
    ArrayAt,
    /// `ToNumber(x)`, a number itself and a flat string of one to nine digits read in place.
    ToNumber {
        /// Whether a bigint converts, as `Number(x)` takes one, rather than throwing as `+x` does.
        bigint: bool,
    },
    /// `ToNumber(s)` of a string the code checked, a flat string of one to nine digits read in
    /// place, and no program run and nothing thrown for any other.
    StringToNumber,
    /// The one-unit string of a code unit, boxed, the kept string below `0x100` read in place and
    /// the engine's for any other, where [`Op::UnitString`]'s bet on a kept one was lost.
    UnitString,
    /// `parseInt(x)` or `parseInt(x, 10)`, an integer itself and a short digit string read in
    /// place.
    ParseInt {
        /// Whether the radix is the constant ten rather than absent, so `"0x10"` reads as zero.
        ten: bool,
    },
    /// `a.join(separator)`, a run of strings and numbers joined in one pass.
    ArrayJoin,
    /// `Object.keys(o)`, the method's own work, with no native's call around it. Input the value.
    ObjectKeys,
    /// The `toString` a primitive conversion calls, a plain array's joined string, or a
    /// primitive's own string, a symbol's `undefined`.
    PrimitiveMethod,
    /// A string joined with what an object's `toString` answered.
    ConcatPrimitive {
        /// Whether the string is the left side.
        string_left: bool,
    },
    /// `new String(value)` of the realm's own `String`, wrapped with no constructor called.
    StringWrapper,
    /// A typed array's `byteOffset`, the realm's getter's answer, its `TypeError` too.
    ViewByteOffset,
    /// A typed array's `buffer`, the realm's getter's answer, made once where none was.
    ViewBuffer,
    /// What a program's `[Symbol.iterator]` answered, opened, its `next` read.
    IteratorOpened,
    /// `s.split(t)` of checked strings.
    StringSplit,
    /// `s.split(separator)` of anything else, an expression nothing has changed split in place.
    StringSplitBy,
    /// `+`, `-`, `*`, `%`, `/`, `&`, `|`, `^`, `<<` or `>>` of two checked bigints, the engine's
    /// arithmetic called straight.
    BigIntArithmetic {
        /// Which operator, 0 to 9 in that order
        /// ([`BIGINT_OPERATORS`](crate::backend::BIGINT_OPERATORS)).
        which: u8,
        /// The body and the instruction, for the report.
        site: OperatorSite,
    },
    /// A keyed read's census entry (`ROCKJUMPER_JIT_REPORT_KEYED`).
    KeyedCensus {
        /// The body the site is in.
        code: u32,
        /// The site's instruction in the body.
        at: u32,
    },
    /// A regular expression literal, a fresh object on each evaluation, its pattern compiled once.
    NewRegExp {
        /// The body the site is in.
        code: u32,
        /// The literal's entry in the body's pool.
        index: u32,
    },
    /// A regular expression literal made on its known compiled pattern.
    MakeRegExp {
        /// The compiled pattern.
        pattern: u32,
    },
    /// `s.match(re)` of an untouched regular expression, in one pass.
    StringMatch {
        /// The realm's regexp layout and `lastIndex` offset, zero where the prototype changed.
        shape: u32,
        /// Where the layout keeps `lastIndex`, by byte offset in the record.
        last_index: u32,
        /// [`RuntimeCall::RegExpExec`]'s `result`, for a non-global match.
        result: Option<(u32, crate::layout::Capacity)>,
    },
    /// `s.replace(re, x)` of an untouched regular expression.
    ///
    /// It may call a replacement function, so it is a call in every way.
    StringReplace {
        /// The realm's regexp layout.
        shape: u32,
        /// Where the layout keeps `lastIndex`, by byte offset in the record, zero where the code
        /// may not search itself.
        last_index: u32,
    },
    /// `p.then(f, g)` reduced to its derived promise and `PerformPromiseThen`.
    PromiseThen,
    /// `p.catch(f)`, which is `p.then(undefined, f)`.
    PromiseCatch,
    /// `Promise.resolve(x)` against `%Promise%`, with no capability built.
    PromiseResolve,
    /// The promise an inlined async function that never awaits answers.
    AsyncReturn,
    /// `PerformPromiseThen` of a checked promise and a derived promise made in place.
    PerformThen,
    /// A field of a checked `Date`, read by an engine leaf that runs nothing.
    DateField {
        /// Which field, as the engine numbers them.
        which: u8,
        /// Whether the field is read in the host's zone rather than in UTC.
        local: bool,
    },
    /// `for…in`'s opening, the names it will walk, as an array. The input is the subject.
    ForInStart,
    /// One name of a `for…in` walk, or [`abi::DONE`].
    ///
    /// [`abi::DONE`]: crate::abi::DONE
    ForInNext,
    /// `delete object.name`, answering a boolean.
    DeleteProp {
        /// The body the site is in, whose strictness the delete has.
        code: u32,
        /// The pool entry of the name, for `delete object.name`.
        index: u32,
    },
    /// `delete object[key]`.
    DeleteElem {
        /// The body the site is in, whose strictness the delete has.
        code: u32,
    },
    /// The object a `super.x` starts its lookup at.
    SuperBase,
    /// The home object of the input function, a method's, what its `super` looks above.
    Home,
    /// `super.name`, inputs the base and `this`, the receiver of a getter found there.
    GetSuper {
        /// The body the site is in.
        code: u32,
        /// The pool entry of the name.
        index: u32,
    },
    /// A tagged template's strings object, made once per site.
    TemplateObject {
        /// The body the site is in.
        code: u32,
        /// The template's entry in the body's pool.
        index: u32,
    },
    /// Makes an object the home of a method. The inputs are the function and the home.
    SetHome,
    /// `[...iterable]` onto an array.
    ///
    /// With a nonzero `shape`, a packed plain array is copied in place (`append_spread_in_place`).
    AppendSpread {
        /// The realm's plain array layout, or zero.
        shape: u32,
    },
    /// The error a call threw, for a `catch` the body runs itself ([`Graph::caught`]).
    TakeError,
    /// `{...source}`, as the interpreter's `ObjectSpread`.
    ObjectSpread,
    /// `{a, ...rest}`, the rest of `source` past the keys taken, as the interpreter's `ObjectRest`.
    ObjectRest,
    /// `Object.create(p)` of a prototype not known when built, as the built-in makes it, a
    /// `TypeError` for a `p` that is neither an object nor `null`.
    ObjectCreate,
    /// `Object.prototype.toString` of its receiver, as the built-in answers.
    ObjectTag,
    /// `new Proxy(target, handler)` of the realm's own constructor, the proxy made without the
    /// general construct, a `TypeError` for a target or handler that is no object.
    NewProxy,
    /// `new Map(items)` and its kin of the realm's own constructors with an argument that is not
    /// `undefined` or `null`, made and filled as the constructor does, without the general
    /// construct.
    NewCollectionFrom {
        /// The collection kind, a [`layout::TABLE_MAP`] or its kin.
        ///
        /// [`layout::TABLE_MAP`]: crate::layout::TABLE_MAP
        kind: u32,
    },
    /// `f.bind(t, …)` of a closure the body made, the target, `this`, then `count` arguments.
    Bind {
        /// How many arguments are bound, at most [`BOUND_MOST`].
        count: u32,
    },
    /// `{__proto__: value}`, as the interpreter's `SetProto`.
    SetProto,
    /// `#x in object`, as the interpreter's `HasPrivate`.
    HasPrivate,
    /// A binding that may be in its dead zone, its value or the `ReferenceError`.
    Initialized {
        /// The body and the instruction, for the report.
        site: OperatorSite,
    },
    /// A binary operator the engine's way ([`OperatorSite`]).
    Binary {
        /// The operator's number, in the engine's operator order.
        op: u8,
        /// The body and the instruction, for the report.
        site: OperatorSite,
    },
    /// A comparison the engine's way. The inputs are the two operands. Answers a boolean, boxed.
    Compare {
        /// The operator's number, in the engine's operator order.
        op: u8,
        /// The body and the instruction, for the report.
        site: OperatorSite,
    },
    /// `left instanceof right` through the engine's table, the engine's way on a miss.
    ///
    /// A nonzero `known` names [`Graph::instance_cases`] asked first.
    InstanceOfSite {
        /// The operator's number, in the engine's operator order.
        op: u8,
        /// The body and the instruction, for the report.
        site: OperatorSite,
        /// One more than the cases the builder found for a constant right side, or zero.
        known: u16,
    },
    /// What a resume asked for, `throw`, `return` or carry on.
    ResumeCheck,
    /// `yield*`'s step, calling the inner iterator's `next`, `return` or `throw`.
    DelegateCall,
    /// The inner result of a `yield*` step looked into.
    DelegateResult {
        /// Whether the generator is an async one.
        asynchronous: bool,
    },
    /// How the last resume was made, 0 `next`, 1 `return`, 2 `throw`.
    DelegateResume,
    /// `map.get(key)` of a checked collection, the lookup alone.
    TableGet,
    /// `map.has(key)` and `set.has(key)`, the same way. Answers a boolean, boxed.
    TableHas {
        /// Whether it is a set's.
        set: bool,
    },
    /// `ToString` of a number, which runs nothing and throws nothing.
    NumberToString,
    /// `Object(value)`, an object its own answer, anything else wrapped.
    ObjectOf,
    /// One step of a collection iterator by the realm's own `next`.
    TableStep {
        /// Whether the iterator is a set's.
        set: bool,
    },
    /// `map.set(key, value)` and `set.add(key)`, the table rebuilt where full.
    ///
    /// `map` writes an existing entry in place (`Lowering::table_in_place`).
    TableSet {
        /// Whether it is a map's.
        map: bool,
    },
    /// `map.delete(key)` and `set.delete(key)`, the table rebuilt smaller where it emptied.
    TableDelete,
    /// `new Map()` and its kin of the realm's own constructors, made in place.
    NewCollection {
        /// The collection kind, a [`layout::TABLE_MAP`] or its kin.
        ///
        /// [`layout::TABLE_MAP`]: crate::layout::TABLE_MAP
        kind: u32,
    },
    /// `new Int8Array(x)` and its kin of the realm's own constructors, without a native boundary.
    NewTyped {
        /// The element kind, by `ElementKind`.
        which: u8,
    },
    /// The same with up to three arguments, for the `new.target` that is the first input, what a
    /// `super(…)` reaching one of them and `new Uint8Array(buffer, offset, length)` come to.
    ConstructTyped {
        /// The element kind, by `ElementKind`.
        which: u8,
    },
    /// `re.exec(s)` or `re.test(s)` of the realm's built-in, without a native boundary.
    ///
    /// It may call a program's own `exec`, so it is a call.
    RegExpExec {
        /// Whether it is `test`, which answers a boolean.
        test: bool,
        /// The receiver is an untouched regular expression, as the dependencies promise.
        untouched: bool,
        /// Where its `lastIndex` is in the record, zero where the code may not search itself.
        last_index: u32,
        /// The layout and room a match result is made under in the code.
        result: Option<(u32, crate::layout::Capacity)>,
    },
    /// Throws a `TypeError` with the pool's message. Never answers.
    ThrowType {
        /// The body the site is in.
        code: u32,
        /// The message's entry in the body's pool.
        index: u32,
    },
    /// A rest parameter's array of the arguments from `from` on.
    RestArgs {
        /// The first argument the rest parameter takes.
        from: u32,
    },
    /// A call with an array's elements for its arguments.
    CallSpread,
    /// `new f(...list)`, the engine's construct with the list's elements.
    NewSpread,
    /// `super(...list)`, the engine's construct of the parent with the list's elements on the
    /// new target.
    SuperConstructSpread,
    /// The activation's arguments from `from` on, forwarded.
    ///
    /// `f.apply(t, arguments)` or `f(...rest)`, inline where they fit [`APPLY_FORWARDED`].
    ApplyArguments {
        /// The first of the activation's arguments forwarded.
        from: u32,
        /// How many arguments come before the forwarded ones.
        leading: u32,
    },
    /// `f.apply(t, array)`, `Reflect.apply(f, t, array)` or `f(...array)` as a call of `f`.
    ///
    /// Inline for a plain array that is a dense run of at most [`APPLY_FORWARDED`] elements, else
    /// the engine does what `kind` says.
    ApplyArray {
        /// The realm's plain array layout.
        shape: u32,
        /// Which of the three, deciding how the engine reads a list of another kind.
        kind: ApplyKind,
    },
    /// `f(...list)` with the call's own gathered list, as [`RuntimeCall::ApplyArray`] calls `f`.
    CallSpreadArray {
        /// The realm's plain array layout.
        shape: u32,
    },
    /// The activation's `arguments` object, mapped for a sloppy simple function.
    Arguments {
        /// The body whose `arguments` object it is.
        code: u32,
    },
    /// The `arguments` object of an inlined callee.
    ///
    /// At most [`ARGUMENTS_MOST`] arguments, its `shape` what `escape` takes it apart by.
    ArgumentsOf {
        /// The callee's body.
        code: u32,
        /// The layout the realm makes an `arguments` object with.
        shape: u32,
    },
    /// A generator made by its body's own entry.
    ///
    /// The [`Op::Suspend`] after it writes the locals and the stop.
    NewGenerator {
        /// The generator's body.
        code: u32,
    },
    /// A unary operator the engine's way. The input is the operand.
    Unary {
        /// The operator's number, in the engine's operator order.
        op: u8,
        /// The body and the instruction, for the report.
        site: OperatorSite,
    },
    /// `object.name` the engine's way, through the site's line.
    GetNamed {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// `object.name = value` the engine's way, through the site's line.
    SetNamed {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
    },
    /// `object[key]` the engine's way.
    GetKeyed {
        /// The body the site is in.
        code: u32,
        /// The site's instruction in the body.
        at: u32,
    },
    /// `object[key] = value` the engine's way.
    SetKeyed {
        /// The body the site is in.
        code: u32,
        /// The site's instruction in the body.
        at: u32,
    },
    /// A name the engine searches for from the input scope (`Micro::Name`).
    GetName {
        /// The body the site is in.
        code: u32,
        /// The site's cache, which the engine's way learns in.
        cache: u32,
        /// What the search does besides, 1 keeps the receiver, 2 answers `undefined` for none.
        flags: u8,
    },
    /// `ToPropertyKey` of the key, its object checked coercible first.
    ToPropertyKey,
    /// An object literal's object with the layout pool entry `index` describes.
    NewObjectConst {
        /// The body the site is in.
        code: u32,
        /// The pool entry of the layout.
        index: u32,
    },
    /// An array with room for `capacity`.
    MakeArray {
        /// Room for this many elements.
        capacity: u32,
    },
    /// An array from the pool's immutable prefix.
    NewArrayConst {
        /// The body the site is in.
        code: u32,
        /// The pool entry of the prefix.
        index: u32,
    },
    /// The inputs after the first appended to the array that is the first. At most three values.
    Append,
    /// A literal's field named by pool entry `index`, defined on the literal.
    DefineProp {
        /// The body the site is in.
        code: u32,
        /// The pool entry of the field's name.
        index: u32,
    },
    /// A literal's value written into its layout slot, the engine's `InitProp`.
    InitProp {
        /// The field's slot.
        slot: u32,
    },
    /// A literal's field whose key is the second input, the value the third.
    DefineComputed,
    /// A literal's getter or setter, merged with the other half where there is one.
    DefineAccessor {
        /// The body the site is in.
        code: u32,
        /// The pool entry of the name.
        index: u32,
        /// Whether it is a getter.
        getter: bool,
    },
    /// The same with a computed key, converted first.
    DefineComputedAccessor {
        /// Whether it is a getter.
        getter: bool,
    },
    /// A function named from a computed key, `"get k"` or `"set k"` for `kind` 1 and 2.
    NameFromKey {
        /// The prefix, 1 for `get` and 2 for `set`.
        kind: u32,
    },
    /// The scope `Code::scope_names[index]` describes, opened inside the input scope.
    PushScope {
        /// The body the site is in.
        code: u32,
        /// The scope's entry in `Code::scope_names`.
        index: u32,
    },
    /// A copy of the input scope, for a loop's next turn.
    CopyScope,
    /// A function of pool entry `index`, closing over the input scope.
    Closure {
        /// The body the site is in.
        code: u32,
        /// The function's pool entry.
        index: u32,
    },
    /// The input function named after the pool's string `index` of the body `code`.
    SetFunctionName {
        /// The body the site is in.
        code: u32,
        /// The name's entry in the pool.
        index: u32,
    },
    /// A class the engine's way, of the inputs, its heritage, its constructor or an empty value
    /// where none is written, and the scope it closes over. Answers the class.
    MakeClass {
        /// The body the class is written in.
        code: u32,
        /// The instruction making it, where an unwritten constructor is placed.
        at: u32,
    },
    /// The `prototype` of the input, a class just made, which no program can have changed.
    ClassPrototype,
    /// A method, getter or setter defined the engine's way on the input target under the input
    /// key, the input function homed on the target.
    DefineMethod {
        /// The member's kind, `DefineMethod`'s operand.
        kind: u8,
    },
    /// A field added to the input class, its value homed on the input prototype, under the input
    /// key, the last input its initializer or value.
    DefineField {
        /// The field's kind, `DefineField`'s operand.
        kind: u32,
    },
    /// The input class's instance initializer, the last input, homed on the input prototype.
    SetInitializer,
    /// A static member of the input class kept in the input list until the class is complete,
    /// under the input key, the last input the function that makes it.
    DeferStatic,
    /// The static members of the input class run in order from the input list.
    RunStatics,
    /// A private name described by the pool's string `index` of the body `code`.
    NewPrivateName {
        /// The body the class is written in.
        code: u32,
        /// The description's entry in the pool.
        index: u32,
    },
    /// The `n`th computed field key of the input function's class.
    FieldKey {
        /// Which computed key.
        n: u32,
    },
}

impl RuntimeCall {
    /// The most inputs a call of this kind is built with.
    ///
    /// With the call's words and the engine they fill the runtime call registers, which a test
    /// checks on both machines.
    #[must_use]
    pub const fn most_inputs(self) -> usize {
        match self {
            Self::GetGlobal { .. }
            | Self::NewRegExp { .. }
            | Self::MakeRegExp { .. }
            | Self::TemplateObject { .. }
            | Self::DelegateResume
            | Self::NewCollection { .. }
            | Self::ThrowType { .. }
            | Self::NewObjectConst { .. }
            | Self::MakeArray { .. }
            | Self::NewArrayConst { .. }
            | Self::NewPrivateName { .. } => 0,
            Self::Throw { .. }
            | Self::SuperConstructor
            | Self::ThisFor { .. }
            | Self::SetGlobal { .. }
            | Self::OpenIterator
            | Self::OpenAsyncIterator
            | Self::AsyncCloseCheck
            | Self::IteratorStep
            | Self::ForInStart
            | Self::DeleteProp { .. }
            | Self::SuperBase
            | Self::Home
            | Self::Initialized { .. }
            | Self::ResumeCheck
            | Self::DelegateResult { .. }
            | Self::NumberToString
            | Self::ToNumber { .. }
            | Self::StringToNumber
            | Self::UnitString
            | Self::ParseInt { .. }
            | Self::ChangeCase { .. }
            | Self::ObjectKeys
            | Self::ObjectOf
            | Self::TableStep { .. }
            | Self::Unary { .. }
            | Self::GetNamed { .. }
            | Self::GetName { .. }
            | Self::PushScope { .. }
            | Self::CopyScope
            | Self::Closure { .. }
            | Self::SetFunctionName { .. }
            | Self::NewTyped { .. }
            | Self::NewCollectionFrom { .. }
            | Self::PrimitiveMethod
            | Self::StringWrapper
            | Self::IteratorOpened
            | Self::ViewByteOffset
            | Self::ViewBuffer
            | Self::AsyncReturn
            | Self::ClassPrototype
            | Self::ObjectCreate
            | Self::ObjectTag
            | Self::FieldKey { .. } => 1,
            Self::ObjectFor { .. }
            | Self::NewProxy
            | Self::FieldInitializers
            | Self::ProxyVouch { .. }
            | Self::GetPrivate { .. }
            | Self::AsyncClose { .. }
            | Self::IteratorClose { .. }
            | Self::JoinStrings { in_place: false }
            | Self::ConcatPrimitive { .. }
            | Self::ArrayIndexOf
            | Self::ArrayIncludes
            | Self::ArrayAt
            | Self::ArrayJoin
            | Self::StringSearch { .. }
            | Self::StringSplit
            | Self::StringSplitBy
            | Self::StringMatch { .. }
            | Self::PromiseCatch
            | Self::PromiseResolve
            | Self::DeleteElem { .. }
            | Self::GetSuper { .. }
            | Self::SetHome
            | Self::AppendSpread { .. }
            | Self::TakeError
            | Self::ObjectSpread
            | Self::ObjectRest
            | Self::SetProto
            | Self::HasPrivate
            | Self::Binary { .. }
            | Self::BigIntArithmetic { .. }
            | Self::KeyedCensus { .. }
            | Self::Compare { .. }
            | Self::InstanceOfSite { .. }
            | Self::TableGet
            | Self::TableHas { .. }
            | Self::TableDelete
            | Self::RegExpExec { .. }
            | Self::RestArgs { .. }
            | Self::NewSpread
            | Self::SetNamed { .. }
            | Self::GetKeyed { .. }
            | Self::ToPropertyKey
            | Self::DefineProp { .. }
            | Self::InitProp { .. }
            | Self::DefineAccessor { .. }
            | Self::NameFromKey { .. }
            | Self::RunStatics => 2,
            Self::SetPrivate { .. }
            | Self::DefinePrivate { .. }
            | Self::NextForAwait
            | Self::IteratorNext
            | Self::IteratorSkip
            | Self::StringSearchFrom { .. }
            | Self::StringSlice { .. }
            | Self::JoinStrings { in_place: true }
            | Self::StringReplace { .. }
            | Self::PromiseThen
            | Self::ForInNext
            | Self::TableSet { .. }
            | Self::CallSpread
            | Self::ApplyArray { .. }
            | Self::CallSpreadArray { .. }
            | Self::SetKeyed { .. }
            | Self::DefineComputed
            | Self::DefineComputedAccessor { .. }
            | Self::MakeClass { .. }
            | Self::DefineMethod { .. }
            | Self::SuperConstructSpread
            | Self::IteratorRest
            | Self::SetInitializer => 3,
            // A template's parts, which go through the frame and not the registers.
            Self::Concat { .. } => CONCAT_MOST as usize,
            // The array and three values ([`RuntimeCall::Append`]).
            Self::Append
            | Self::Bind { .. }
            | Self::DelegateCall
            | Self::Arguments { .. }
            | Self::NewGenerator { .. }
            | Self::PerformThen
            | Self::ConstructTyped { .. }
            | Self::DefineField { .. }
            | Self::DeferStatic => 4,
            Self::DateField { .. } => 1,
            Self::ArgumentsOf { .. } => 1 + ARGUMENTS_MOST,
            Self::ApplyArguments { .. } => 4 + APPLY_LEADING,
        }
    }
}

/// What representation an op wants of its input `which`.
///
/// The value an element store writes is as the engine holds it, never a bare integer.
pub(crate) fn wants_at(op: &Op, which: usize) -> Option<Repr> {
    match op {
        // The condition, and two words of the node's own representation.
        Op::Select => (which == 0).then_some(Repr::Bool),
        // A string, and an integer index into it.
        Op::CharCodeAt { .. } | Op::CodePointAt { .. } => Some(match which {
            0 => Repr::Tagged,
            2 => Repr::Address,
            _ => Repr::Int32,
        }),
        // A code unit.
        Op::UnitString => Some(Repr::Int32),
        // The value and the constant as the engine holds them, and the value's probe.
        Op::StrictEqualCanonical { .. } => Some(if which == 2 {
            Repr::Int32
        } else {
            Repr::Tagged
        }),
        // The receiver, as the engine holds it.
        Op::HostWord { .. } | Op::ProxyHandler | Op::ProxyTarget => Some(Repr::Tagged),
        // The receiver's word, and each argument as its kind says.
        Op::CallFast {
            kinds,
            receiver: true,
            ..
        } => Some(if which == 0 {
            Repr::Address
        } else {
            FastKind::of(*kinds, which - 1).repr()
        }),
        Op::CallFast {
            kinds,
            receiver: false,
            ..
        } => Some(FastKind::of(*kinds, which).repr()),
        Op::CallWasm { kinds, .. } => Some(FastKind::of(*kinds, which).repr()),
        // A reference, or a compact cell's handle where that is all its readers read
        // (`super::handles`), which [`Graph::verify`] asks of these two itself.
        Op::WasmNonNull { object: true, .. } => None,
        Op::WasmNonNull { .. } => Some(Repr::Tagged),
        Op::WasmBarrier => (which != 0).then_some(Repr::Address),
        Op::WasmCast {
            given: (_, true), ..
        } => (which != 0).then_some(Repr::Address),
        Op::WasmCast { .. } => Some(if which == 0 {
            Repr::Tagged
        } else {
            Repr::Address
        }),
        Op::WasmGc { refs, .. } if which < usize::from(*refs) => Some(Repr::Tagged),
        Op::WasmObject => (which != 0).then_some(Repr::Address),
        Op::WasmTagged => Some(Repr::Int32),
        Op::WasmImmutable { .. } | Op::FrameLoad { .. } => Some(Repr::Address),
        Op::WasmIndex { .. } | Op::WasmMemAt => Some(if which == 0 {
            Repr::Address
        } else {
            Repr::Int32
        }),
        // A length, and the element it is filled with as its type has it, then the cage.
        Op::WasmArrayRoom { .. } => Some(if which == 0 {
            Repr::Int32
        } else {
            Repr::Address
        }),
        Op::WasmArrayNew { filled, .. } => match which {
            0 => Some(Repr::Int32),
            _ if which == 1 + usize::from(*filled) => Some(Repr::Address),
            _ => None,
        },
        Op::WasmRoom { .. } | Op::WasmStructNew { .. } => Some(Repr::Address),
        // The receiver's word where the spec names a class, and the receiver and the arguments as
        // the engine holds them.
        Op::CallSpec { receiver, .. } => Some(if *receiver && which == 0 {
            Repr::Address
        } else {
            Repr::Tagged
        }),
        // A length.
        Op::NewArrayOfLength { .. } => Some(Repr::Int32),
        Op::RestArray { .. } => Some(if which == 0 {
            Repr::Address
        } else {
            Repr::Int32
        }),
        // The object, the run's pointer, the index and the value.
        Op::StoreElement { .. } => match which {
            0 | 3 => Some(Repr::Tagged),
            2 => Some(Repr::Int32),
            _ => None,
        },
        // The run's pointer and the index.
        Op::LoadElement { .. } | Op::LoadDoubleElement { .. } => {
            (which == 1).then_some(Repr::Int32)
        }
        // The run's pointer, the index and the double.
        Op::StoreDoubleElement => match which {
            1 => Some(Repr::Int32),
            2 => Some(Repr::Float64),
            _ => None,
        },
        // The object, and where its record is ([`Op::ObjectAddress`]) where it was given that.
        Op::LoadField { .. }
        | Op::LoadShape
        | Op::CheckShapes(_)
        | Op::LoadPolymorphic { .. }
        | Op::LoadByBase { .. }
        | Op::CheckElementsKind { .. }
        | Op::LoadElements => Some(if which == 1 {
            Repr::Address
        } else {
            Repr::Tagged
        }),
        Op::StoreField { .. } => Some(if which == 2 {
            Repr::Address
        } else {
            Repr::Tagged
        }),
        Op::StoreElementAppend { .. } => Some(if which == 1 {
            Repr::Int32
        } else {
            Repr::Tagged
        }),
        Op::LoadElementHoley { .. } => Some(if which == 0 {
            Repr::Address
        } else {
            Repr::Int32
        }),
        // Where the arguments are, and how many.
        Op::Runtime(RuntimeCall::RestArgs { .. }) => Some(if which == 0 {
            Repr::Address
        } else {
            Repr::Int32
        }),
        Op::Runtime(RuntimeCall::ApplyArguments { .. }) => Some(match which {
            2 => Repr::Address,
            3 => Repr::Int32,
            _ => Repr::Tagged,
        }),
        Op::Runtime(RuntimeCall::Arguments { .. } | RuntimeCall::NewGenerator { .. })
        | Op::MakeGenerator { .. } => Some(match which {
            2 => Repr::Address,
            3 => Repr::Int32,
            _ => Repr::Tagged,
        }),
        // The scope, whose card is set. Where its values are. The value going into it.
        Op::StoreScopeVar { .. } => Some(if which == 1 {
            Repr::Address
        } else {
            Repr::Tagged
        }),
        // A typed array's run is an address. Its index is an integer, and so is the value of an
        // integer kind. A floating kind takes a double.
        Op::TypedRun { .. } => Some(Repr::Tagged),
        Op::TypedLength => Some(Repr::Address),
        Op::CheckTypedView { .. } | Op::ViewBase | Op::ViewLength => Some(if which == 1 {
            Repr::Address
        } else {
            Repr::Tagged
        }),
        Op::LoadTyped { .. } => Some(if which == 0 {
            Repr::Address
        } else {
            Repr::Int32
        }),
        Op::StoreTyped { kind } => Some(match which {
            0 => Repr::Address,
            1 => Repr::Int32,
            _ => stored_repr(*kind),
        }),
        Op::LoadRaw { .. } => Some(match which {
            0 => Repr::Address,
            1 => Repr::Int32,
            _ => Repr::Bool,
        }),
        Op::StoreRaw { kind, .. } => Some(match which {
            0 => Repr::Address,
            1 => Repr::Int32,
            2 => stored_repr(*kind),
            _ => Repr::Bool,
        }),
        _ => wants(op),
    }
}

/// The byte order of a `DataView` access, known or a boolean input.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum ByteOrder {
    /// Little-endian.
    Little,
    /// Big-endian.
    Big,
    /// Little-endian where a boolean input is true, as the call gave it.
    Given,
}

/// What a typed array store of this kind takes, integer bits or a double.
#[must_use]
pub(crate) fn stored_repr(kind: u8) -> Repr {
    if kind <= 6 {
        Repr::Int32
    } else {
        Repr::Float64
    }
}

/// What representation an op wants of every input, `None` where they differ.
pub(crate) fn wants(op: &Op) -> Option<Repr> {
    Some(match op {
        Op::Int32Add
        | Op::Int32Sub
        | Op::Int32Mul
        | Op::Int32MulZero
        | Op::Int32Rem
        | Op::Uint32Rem
        | Op::Int32ExactShift(_)
        | Op::Int32Neg
        | Op::Int32And
        | Op::Int32Or
        | Op::Int32Xor
        | Op::Int32Shl
        | Op::Int32Shr
        | Op::Int32ShrLogical
        | Op::Int32LessThan
        | Op::Int32Below
        | Op::Int32Equal
        // It *takes* an integer. What it answers is a double.
        | Op::Int32ToFloat64
        | Op::Uint32ToFloat64
        | Op::Int32AddWrapped
        | Op::Int32SubWrapped
        | Op::Int32MulWrapped
        | Op::TagInt32 => Repr::Int32,
        Op::BoolNot | Op::TagBool | Op::BoolToInt32 | Op::TrapIf { .. } => Repr::Bool,
        // Not `Truthy`, which takes its operand in any form, nor the element read, whose inputs
        // differ.
        Op::CheckBounds => Repr::Int32,
        // A layout word, already loaded, so the representation pass does not box it for a consumer
        // it thinks wants a value.
        Op::ShapeIs(_) => Repr::Int32,
        // Both take a value the way the engine holds it and answer an integer. `wants` is about the
        // operands, and the answer is the node's own `repr`.
        Op::ArrayLength | Op::StringUnits | Op::StringUnitCount | Op::StringProbe | Op::BigIntSign => Repr::Tagged,
        Op::IsNullish | Op::IsNullishReference | Op::IsInt32 | Op::IsInteger | Op::TypeOfIs(_) | Op::IsProxy | Op::IsCallable | Op::ForInHolds => Repr::Tagged,
        Op::Float64Add
        | Op::Float64Sub
        | Op::Float64Mul
        | Op::Float64Div
        | Op::Float64LessThan
        | Op::Float64LessThanOrEqual
        | Op::Float64Equal
        | Op::Float64Sqrt
        | Op::Float64Abs
        | Op::Float64Floor
        | Op::Float64Ceil
        | Op::Float64Trunc
        | Op::Float64Min
        | Op::Float64Max
        | Op::Float64Call { .. }
        | Op::Float64EngineCall { .. }
        | Op::TagFloat64
        | Op::TagFloat64Bits => Repr::Float64,
        // Everything taking values as the engine holds them, `StoreField` among them, so a missing
        // entry is the error, not a stray one.
        Op::UntagToInt32
        | Op::UntagToFloat64
        | Op::NumberOrOddballToFloat64 { .. }
        | Op::PlainPromise { .. }
        | Op::PlainResolve { .. }
        | Op::NewPromise { .. }
        | Op::CheckDate
        | Op::DateValue
        | Op::CheckInt32
        | Op::CheckNumber
        | Op::CheckObject
        | Op::CheckFieldType { .. }
        | Op::FitField { .. }
        | Op::CheckNotObject
        | Op::CheckShapes(_)
        | Op::ReferenceEqual
        | Op::TextOrReferenceEqual
        | Op::InstanceIs { .. }
        | Op::CheckArray
        | Op::CheckCollection { .. }
        | Op::CheckString
        | Op::ViewWindow
        | Op::CollectionSize
        | Op::TableNext { .. }
        | Op::TableValue
        | Op::WalkTable
        | Op::Initializer
        | Op::BoundThis { .. }
        | Op::CheckCode { .. }
        | Op::CheckCallee { .. }
        | Op::CheckClosure { .. }
        | Op::CheckReference
        | Op::CheckIdentity
        | Op::ArrayPush { .. }
        | Op::ArrayPop { .. }
        | Op::ArrayShift { .. }
        | Op::CloneArray { .. }
        | Op::AppendLiteral
        | Op::IsArray
        | Op::DataIs { .. }
        | Op::TypeOfTag { .. }
        | Op::CheckHoleFill { .. }
        | Op::CheckNoElements
        | Op::LoadField { .. }
        | Op::LoadPolymorphic { .. }
        | Op::LoadByBase { .. }
        | Op::StorePolymorphic { .. }
        | Op::LoadMegamorphic { .. }
        | Op::HasMegamorphic { .. }
        | Op::HasKeyed { .. }
        | Op::HasOwn { .. }
        | Op::LoadKeyed { .. }
        | Op::StoreKeyed { .. }
        | Op::StoreMegamorphic { .. }
        | Op::StoreArrayLength { .. }
        | Op::StoreField { .. }
        | Op::CheckPlain
        | Op::ConstructAnswer
        | Op::SameBits
        | Op::StrictEqual { .. }
        | Op::StringLessThan { .. }
        | Op::BigIntLessThan { .. }
        | Op::SameValue
        | Op::TypeOf
        | Op::Runtime(_)
        | Op::AddField { .. } => Repr::Tagged,
        Op::CheckTrue => Repr::Bool,
        Op::Float64ToInt32 | Op::CheckedFloat64ToInt32 => Repr::Float64,
        Op::TruncateToInt32 | Op::IntegerToInt32 { .. } => Repr::Tagged,
        // The new compiler's, every value a call, a construct, the engine or a function record is
        // handed is a value the engine holds. A scope is named by its id.
        Op::Invoke { .. }
        | Op::CallJs { .. }
        | Op::CallNative { .. }
        | Op::CallSpec { .. }
        | Op::GeneratorResume { .. }
        | Op::GeneratorNext { .. }
        | Op::AsyncGeneratorNext { .. }
        | Op::GeneratorStepped
        | Op::SuperConstruct { .. }
        | Op::Construct { .. }
        | Op::ConstructCall { .. }
        | Op::ConstructFor { .. }
        | Op::CoerceThis { .. }
        | Op::ClosureScope
        | Op::CodeOf
        | Op::CheckElementsKind { .. }
        | Op::WidenToNumbers { .. }
        | Op::LoadElements
        | Op::ObjectAddress => Repr::Tagged,
        // The run's pointer, whose header holds the length.
        Op::LoadLength => Repr::Address,
        // A scope as compiled code holds one, tagged (`layout::TAG_SCOPE`), its id in the low word.
        Op::ParentScope | Op::ScopeValues { .. } => Repr::Tagged,
        // Where a scope's values are.
        Op::ScopeVar { .. } => Repr::Address,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_substitution_matches_bounded_reference_in_all_graph_locations() {
        use std::collections::BTreeMap;
        for seed in 0..128_u32 {
            let mut graph = Graph::default();
            let count = 32 + seed * 2;
            for i in 0..count {
                graph.add(
                    Op::Phi,
                    vec![NodeId(i / 2), NodeId((i + seed) % count)],
                    Repr::Tagged,
                    Type::Any,
                    i,
                );
            }
            for i in 0..6 {
                let block = graph.block(i);
                graph.at_mut(block).nodes = (i..count).step_by(6).map(NodeId).collect();
                graph.at_mut(block).end = match i {
                    0 => End::Return(NodeId(0)),
                    1 => End::Branch {
                        condition: NodeId(1),
                        then_to: BlockId(2),
                        else_to: BlockId(3),
                    },
                    2 => End::Switch {
                        value: NodeId(2),
                        base: 5,
                        cases: vec![BlockId(3), BlockId(4)].into(),
                        default: BlockId(5),
                    },
                    3 => End::Goto(BlockId(4)),
                    4 => End::Deopt { at: 12 },
                    _ => End::Open,
                };
                graph
                    .deopt_frame
                    .insert(NodeId(i), (0..count).map(|n| (n, NodeId(n))).collect());
                graph.writeback.insert(
                    NodeId(i),
                    vec![Writeback {
                        object: NodeId(i),
                        slot: 3,
                        value: NodeId(count - 1),
                    }],
                );
                graph.materialize.insert(
                    NodeId(i),
                    vec![Made {
                        object: NodeId(i),
                        shape: 7,
                        fields: vec![(2, NodeId(i + 1))],
                        building: Building::Object,
                    }],
                );
            }
            let mut replacements: BTreeMap<_, _> =
                (0..count - 1).map(|i| (NodeId(i), NodeId(i + 1))).collect();
            match seed % 4 {
                0 => {
                    replacements.insert(NodeId(4), NodeId(4));
                }
                1 => {
                    replacements.insert(NodeId(count - 1), NodeId(0));
                }
                2 => {
                    replacements.insert(NodeId(4), NodeId(u32::MAX));
                }
                _ => {}
            }
            let mut expected = graph.clone();
            let resolve = |mut value| {
                for _ in 0..=replacements.len() {
                    match replacements.get(&value) {
                        Some(&to) => value = to,
                        None => break,
                    }
                }
                value
            };
            for node in &mut expected.nodes {
                node.inputs = node.inputs.iter().copied().map(resolve).collect();
            }
            for block in &mut expected.blocks {
                block.end = block.end.reading(&resolve);
            }
            expected.rewrite_tails(&resolve);
            let inputs: Vec<_> = graph
                .nodes
                .iter()
                .map(|node| (node.inputs.as_ptr(), node.inputs.capacity()))
                .collect();
            let switch = match &graph.blocks[2].end {
                End::Switch { cases, .. } => cases.as_ptr(),
                _ => unreachable!(),
            };
            graph.substitute(&replacements);
            assert_eq!(format!("{graph:?}"), format!("{expected:?}"), "seed {seed}");
            assert_eq!(
                inputs,
                graph
                    .nodes
                    .iter()
                    .map(|node| (node.inputs.as_ptr(), node.inputs.capacity()))
                    .collect::<Vec<_>>()
            );
            assert!(
                matches!(&graph.blocks[2].end, End::Switch { cases, .. } if cases.as_ptr() == switch)
            );
        }
    }

    #[test]
    fn indexed_substitution_compresses_long_converging_chains_without_recursion() {
        use std::collections::BTreeMap;
        let count = 16_384_u32;
        let mut replacements: BTreeMap<_, _> =
            (0..count / 2).map(|i| (NodeId(i), NodeId(i + 1))).collect();
        replacements.extend((count / 2 + 1..count).map(|i| (NodeId(i), NodeId(i % (count / 2)))));
        let resolved = resolved_replacements(&replacements, count as usize).unwrap();
        for (i, &to) in resolved.iter().enumerate() {
            assert_eq!(
                to,
                if i == count as usize / 2 {
                    NodeId(u32::MAX)
                } else {
                    NodeId(count / 2)
                }
            );
        }
        assert!(
            resolved_replacements(&BTreeMap::from([(NodeId(u32::MAX), NodeId(0))]), 1).is_none()
        );
    }

    #[test]
    fn one_tail_in_three_maps_is_rewritten_once() {
        let mut graph = Graph::default();
        let owner = NodeId(0);
        graph.deopt_frame.insert(owner, vec![(4, NodeId(1))]);
        graph.writeback.insert(
            owner,
            vec![Writeback {
                object: NodeId(2),
                slot: 7,
                value: NodeId(3),
            }],
        );
        graph.materialize.insert(
            owner,
            vec![Made {
                object: NodeId(4),
                shape: 9,
                fields: vec![(2, NodeId(5))],
                building: Building::Object,
            }],
        );
        // A one-step rewrite may name another value that the same rewrite also replaces. Each
        // occurrence gets one step, regardless of how many maps share its tail's owner.
        graph.rewrite_tails(&|value| NodeId(value.0 + 10));
        assert_eq!(graph.deopt_frame[&owner], vec![(4, NodeId(11))]);
        assert_eq!(
            graph.writeback[&owner],
            vec![Writeback {
                object: NodeId(12),
                slot: 7,
                value: NodeId(13)
            }]
        );
        assert_eq!(
            graph.materialize[&owner],
            vec![Made {
                object: NodeId(14),
                shape: 9,
                fields: vec![(2, NodeId(15))],
                building: Building::Object,
            }]
        );
    }

    #[test]
    fn the_verifier_names_what_is_wrong() {
        let mut graph = Graph::default();
        let entry = graph.block(0);
        assert!(graph.verify(true).is_err(), "a block with no end is wrong");

        graph.at_mut(entry).end = End::Deopt { at: 0 };
        graph.verify(true).expect("one ended block is a graph");

        let one = graph.add(
            Op::Int32Constant(1),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let boxed = graph.add(Op::Constant(0), Vec::new(), Repr::Tagged, Type::Any, 0);
        let sum = graph.add(Op::Int32Add, vec![one, boxed], Repr::Int32, Type::Int32, 0);
        graph.at_mut(entry).nodes.push(sum);
        let complaint = graph
            .verify(true)
            .expect_err("an addition of a boxed value is wrong");
        assert!(complaint.why().contains("Int32Add"), "{complaint}");
        assert!(complaint.why().contains("Tagged"), "{complaint}");
    }

    #[test]
    fn the_meet_is_what_both_sides_agree_on() {
        assert_eq!(Type::Int32.meet(Type::Int32), Type::Int32);
        assert_eq!(Type::Int32.meet(Type::Number), Type::Number);
        assert_eq!(Type::Int32.meet(Type::String), Type::Any);
        assert_eq!(
            Type::Never.meet(Type::String),
            Type::String,
            "an unreachable side says nothing"
        );
    }
}
