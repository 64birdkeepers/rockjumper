// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every instruction, once, as the handful of operations it is made of.
//!
//! Fused instructions such as `AddLocalsToLocal` are taken apart into [`Micro`] operations, and
//! everything the compiler asks of the bytecode is asked of those, so the answers cannot disagree.
//! What the compiler does not model is [`Micro::Generic`], run by the engine.

use smallvec::{SmallVec, smallvec};

use crate::bytecode::{Instr, Pc};

/// The arithmetic and bitwise operators, which take two values and answer one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
}

impl Binary {
    const ALL: [Self; 12] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Rem,
        Self::Pow,
        Self::BitAnd,
        Self::BitOr,
        Self::BitXor,
        Self::Shl,
        Self::Shr,
        Self::UShr,
    ];

    /// The operator a runtime call was handed as its number. Only this crate makes the numbers.
    pub(crate) fn from_u8(op: u8) -> Self {
        Self::ALL[op as usize]
    }
}

/// The comparisons, which take two values and answer a boolean.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Compare {
    Lt,
    Le,
    Gt,
    Ge,
    StrictEq,
    StrictNe,
    LooseEq,
    LooseNe,
    In,
    InstanceOf,
}

impl Compare {
    const ALL: [Self; 10] = [
        Self::Lt,
        Self::Le,
        Self::Gt,
        Self::Ge,
        Self::StrictEq,
        Self::StrictNe,
        Self::LooseEq,
        Self::LooseNe,
        Self::In,
        Self::InstanceOf,
    ];

    /// The operator a runtime call was handed as its number. Only this crate makes the numbers.
    pub(crate) fn from_u8(op: u8) -> Self {
        Self::ALL[op as usize]
    }
}

/// The operators that take one value and answer one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Unary {
    Neg,
    /// `+x`, `ToNumber`.
    Pos,
    Not,
    BitNot,
    TypeOf,
    /// `x == null`, which is true of `undefined` and `null` and nothing else.
    IsNullish,
    /// `x != null`.
    NotNullish,
    /// Evaluates and discards, answers `undefined`.
    Void,
    /// What `++` and `--` owe first.
    ToNumeric,
    /// Plus one, on a value already numeric.
    Inc,
    /// Minus one, on a value already numeric.
    Dec,
    ToPropertyKey,
    ToString,
    ToObject,
    /// Throws where the value is `undefined` or `null`, and answers it otherwise.
    RequireCoercible,
}

impl Unary {
    const ALL: [Self; 15] = [
        Self::Neg,
        Self::Pos,
        Self::Not,
        Self::BitNot,
        Self::TypeOf,
        Self::IsNullish,
        Self::NotNullish,
        Self::Void,
        Self::ToNumeric,
        Self::Inc,
        Self::Dec,
        Self::ToPropertyKey,
        Self::ToString,
        Self::ToObject,
        Self::RequireCoercible,
    ];

    /// The operator a runtime call was handed as its number. Only this crate makes the numbers.
    pub(crate) fn from_u8(op: u8) -> Self {
        Self::ALL[op as usize]
    }
}

/// What a conditional jump tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Test {
    /// Pops one and jumps if it is truthy (`true`) or falsy (`false`).
    Truthy(bool),
    /// Pops two and jumps where the comparison holds (`true`) or does not (`false`).
    ///
    /// "Does not hold" is not the other comparison, `!(a < b)` differing from `a >= b` for `NaN`.
    Compare(Compare, bool),
    /// Jumps keeping a truthy (`true`) or falsy (`false`) value, else pops it.
    KeepIfTruthy(bool),
    /// Pops a nullish value, else jumps keeping it, for `a ?? b`.
    ///
    /// The bytecode's name says the opposite of what it does.
    KeepUnlessNullish,
    /// Jumps popping a nullish value, else keeps it, the short circuit of `a?.b`.
    Nullish,
}

/// How a store treats a binding that may still be in its dead zone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Binding {
    /// An ordinary assignment, `var`, a parameter, a `let` proved out of its dead zone.
    Plain,
    /// An assignment to a `let` that throws while the binding is in its dead zone.
    Checked,
    /// The declaration itself, which is what takes the binding out of its dead zone.
    Init,
    /// An assignment to a `const`, throws unless the binding is still in its dead zone.
    Const,
    /// A derived constructor's `this` kept in a scope, which `super()` binds, throwing where it
    /// is bound already.
    Unbound,
}

/// One operation of a stack machine with far fewer instructions than the bytecode's.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Micro {
    // values onto the stack
    Undefined,
    Null,
    Bool(bool),
    /// The hole, which only a store that immediately takes it back ever sees.
    Empty,
    Int(i32),
    /// A constant from the pool.
    Constant(u32),
    /// The realm's native for an engine operation (`Instr::PushIntrinsic`).
    Intrinsic(u32),
    /// A frame slot, and whether reading it throws in its dead zone.
    Local {
        slot: u32,
        checked: bool,
    },
    /// A captured binding, how many scopes out, and which of its slots.
    Var {
        depth: u32,
        index: u32,
        checked: bool,
    },
    /// An imported binding with its dead-zone check, through the address slot (`Instr::GetImport`).
    Import {
        depth: u32,
        index: u32,
    },
    /// A global through cache site `site`, `undefined` rather than a throw where `or_undefined`.
    Global {
        site: u32,
        or_undefined: bool,
    },
    /// The running function's own `this`.
    This,
    /// The function that is running.
    Callee,
    /// The running function's own `new.target`.
    NewTarget,
    /// The running function's home object, what its `super` looks above.
    Home,
    /// The global object, a script's `this`.
    GlobalThis,
    /// The `n`th argument the caller passed, or `undefined`.
    Argument(u32),

    /// Discards this many.
    Pop(u32),
    /// Copies the value this far down to the top, `0` is `Dup`.
    Peek(u32),
    Swap,
    /// `a b c` becomes `b c a`.
    Rot3Down,

    /// Pops into a frame slot, or writes the top without popping it where `keep`.
    SetLocal {
        slot: u32,
        binding: Binding,
        keep: bool,
    },
    /// Puts a run of frame slots into their dead zone.
    ClearLocals {
        from: u32,
        count: u32,
    },
    /// Pops into a captured binding, or writes the top without popping where `keep`.
    SetVar {
        depth: u32,
        index: u32,
        binding: Binding,
        keep: bool,
    },
    /// Pops into a global through the inline cache site `site`.
    SetGlobal {
        site: u32,
    },

    // operators
    Binary(Binary),
    Compare(Compare),
    Unary(Unary),

    /// `object.name` through inline cache site `site`, pops the object, pushes the value.
    GetProp {
        site: u32,
    },
    /// `object.name = value`, popping both, pushing the value back where `keep`.
    SetProp {
        site: u32,
        keep: bool,
    },
    /// `object[key]`, pops both, pushes the value.
    GetElem,
    /// `object[key] = value`, pops all three, and pushes the value back where `keep`.
    SetElem {
        keep: bool,
    },
    /// `object.#name`, pops the name and the object, pushes the value. `site` is the line.
    GetPrivate {
        site: u32,
    },
    /// `object.#name = value`, pops the value, the name and the object, pushes the value.
    SetPrivate {
        site: u32,
    },
    /// A new instance's private field, popping value, name and object, pushing the object back.
    DefinePrivate {
        site: u32,
    },
    /// The running class constructor's field initializer, or `undefined`.
    Initializer,
    /// A class of its heritage and constructor, popping both, pushing the class and its prototype.
    MakeClassPair,
    /// A class member of `DefineMethod`'s `kind` defined on the target under the key, popping
    /// target, key and function, pushing the target back.
    DefineMethod {
        kind: u8,
    },
    /// A class field of `DefineField`'s `kind`, popping class, prototype, key and value, pushing
    /// the class and the prototype back.
    DefineField {
        kind: u32,
    },
    /// A class's instance initializer, popping class, prototype and initializer, pushing the class
    /// and the prototype back.
    SetInitializer,
    /// A static member kept in the list local `slot` holds, popping class, prototype, key and the
    /// function that makes it, pushing the class and the prototype back.
    DeferStatic {
        slot: u32,
    },
    /// The static members the list local `slot` holds run, class and prototype popped and pushed
    /// back.
    RunStatics {
        slot: u32,
    },
    /// A private name described by the pool's string `index`.
    NewPrivateName {
        index: u32,
    },
    /// The running field initializer's `n`th computed key.
    FieldKey {
        n: u32,
    },
    /// `for…of`, replacing the iterable with its iterator, `next` and a finished flag.
    ///
    /// `@@iterator` is read through line `line` and `next` through the next line.
    GetIterator {
        line: u32,
    },
    /// `for await…of`, the same for its async iterator, a sync one wrapped.
    GetAsyncIterator {
        line: u32,
    },
    /// An async iterator's `next` called, under the three, the promise of its result pushed.
    IteratorNextRaw,
    /// `...rest` in an array destructuring, under the three, the iterator's remaining values in an
    /// array pushed and the done flag left true.
    IteratorRest,
    /// `debugger;`, nothing without a debugger, a leave for the interpreter with one.
    DebuggerKeyword,
    /// A block of precise coverage ran (`host::coverage`), its slot's count, one more, in place.
    CountBlock(u32),
    /// The awaited result looked into, its value pushed, or when done a jump to `target`.
    IteratorStep {
        target: Pc,
    },
    /// Abandons an async iterator, pushing its `return`'s answer or jumping to `target`.
    ///
    /// A `quiet` one drops what goes wrong.
    AsyncClose {
        target: Pc,
        quiet: bool,
    },
    /// What the awaited `return` gave back popped, which must be an object.
    AsyncCloseCheck,
    /// Pushes the next element, or jumps to `target` with the flag set when finished.
    IteratorNext {
        target: Pc,
    },
    /// One step taken and its element dropped, the finished flag set where done.
    ///
    /// It ends its block, so the inline array step's two exits meet at the next instruction.
    IteratorSkip,
    /// Pops the three and closes the iterator where the flag says it is not finished.
    IteratorClose,
    /// Closes the iterator a throw leaves its loop by, `IteratorCloseThrow`.
    ///
    /// Pops the three and the error, closes quietly where unfinished, and pushes the error for the
    /// [`Micro::Throw`] after it.
    IteratorCloseQuiet,
    /// Pops `count` values and pushes them joined as strings, a template literal.
    Concat {
        count: u32,
    },
    /// A regular expression literal of the pool.
    NewRegExp {
        index: u32,
    },
    /// `for…in`, replaces the subject with the subject, its names and a position.
    ForInStart,
    /// Pushes the next name and moves past it, or jumps to `target` at the end.
    ForInNext {
        target: Pc,
    },
    /// `delete object.name`, pops the object, pushes whether it went.
    DeleteProp {
        index: u32,
    },
    /// `delete object[key]`, pops both, pushes whether it went.
    DeleteElem,
    /// Pops a home object and pushes where a `super.x` looks, above it.
    SuperBase,
    /// `GetSuperConstructor`, the prototype of the function on top, which stays.
    SuperConstructor,
    /// `super(…)`, constructing the parent on the new target and `argc` arguments.
    SuperCall {
        argc: u32,
    },
    /// `super(...list)`, constructing the parent on the new target and the list's elements.
    SuperCallSpread,
    /// The instance on top bound as the running constructor's `this`. It stays.
    BindThis,
    /// Makes the function's class fields on the instance, popping both and pushing the instance.
    InitializeInstance,
    /// `super.name`, pops the receiver and the base, pushes the value.
    GetSuper {
        index: u32,
    },
    /// A tagged template's strings object.
    TemplateObject {
        index: u32,
    },
    /// Makes the object `depth` deep the home of the function on top.
    SetHome {
        depth: u32,
    },
    /// Pops an iterable onto the end of the array under it.
    AppendSpread,
    /// Pops a source whose own enumerable properties go onto the object under it, `{...source}`.
    ObjectSpread,
    /// `{a, ...rest}`, with the source and the keys taken, the rest object in their place.
    ObjectRest,
    /// Pops what `{__proto__: value}` gives the object under it as its prototype.
    SetProto,
    /// Pops a private name and an object, pushes whether the object has it, `#x in object`.
    HasPrivate {
        /// The name's line, the layouts it was found in and those it was missed in.
        site: u32,
    },

    // control
    Jump(Pc),
    Branch {
        test: Test,
        target: Pc,
    },
    /// A `switch` through one of the body's switch tables, keeping its value.
    ///
    /// Every target is also reached by the comparisons after it, where it falls through to.
    Switch {
        table: u32,
    },
    /// Leaves the body with the top of the stack.
    Return,
    Throw,

    /// The callee, the receiver and `argc` arguments off the stack, the answer on.
    Call {
        argc: u32,
    },
    /// Opens the scope `Code::scope_names[index]` describes, inside the innermost one.
    PushScope {
        index: u32,
    },
    /// Closes the innermost scope.
    PopScope,
    /// Replaces the innermost scope with a copy, a loop's `let` for the next turn.
    CopyScope,
    /// A generator's or async body's stop ([`Suspend`]), popping what it hands out.
    ///
    /// Compiled code does not carry on past it, a resume entering the next instruction afresh.
    Suspend {
        kind: u8,
    },
    /// What a resume asked for, carrying on, throwing, or jumping to `on_return`.
    ResumeCheck {
        on_return: Pc,
    },
    /// `yield*`'s step, calling the inner method the resume asked for.
    ///
    /// With the locals' mode and value, pushing its result and a tag saying what happened.
    DelegateCall {
        base: u32,
    },
    /// Pops the inner result, pushes its value, and jumps to `target` where done.
    DelegateResult {
        target: Pc,
    },
    /// After `yield*`'s stop, the sent value and its mode into the locals at `base`.
    DelegateResume {
        base: u32,
    },
    /// A `TypeError` with the pool's message, thrown.
    ThrowType {
        index: u32,
    },
    /// A rest parameter, the arguments from the `from`th on, as an array.
    RestArgs {
        from: u32,
    },
    /// The activation's `arguments` object, made the first time it is asked for.
    GetArguments,
    /// `arguments = value`, what the name means for the rest of the call.
    SetArguments,
    /// `f.apply(t, arguments)`, the callee, `f` and `t` on the stack, the answer left.
    CallArguments,
    /// `Reflect.apply(f, t, arguments)`, the callee, its receiver, `f` and `t` on the stack.
    ReflectArguments,
    /// A spread call, callee, `this` and array on the stack, the answer left.
    CallSpread,
    /// A spread `new`, callee and array on the stack, the object left.
    NewSpread,

    /// A function of the pool's body, closing over the innermost scope.
    Closure {
        index: u32,
    },
    /// Names the anonymous function on top after the pool's string.
    SetFunctionName {
        index: u32,
    },
    /// Names the function on top from the key under it, for computed keys and accessors.
    ///
    /// `kind` 1 and 2 are a computed getter's and setter's `get k` and `set k`.
    NameFromKey {
        kind: u32,
    },

    // building objects and arrays
    /// `{}`.
    NewObject,
    /// An object with the complete layout the pool describes, its slots to be filled.
    NewObjectConst {
        index: u32,
    },
    /// Pops a value into a slot of the unpublished object under it.
    InitProp {
        slot: u32,
    },
    /// An array with room for `capacity`.
    NewArray {
        capacity: u32,
    },
    /// An array from the pool's immutable prefix.
    NewArrayConst {
        index: u32,
    },
    /// Pops `count` values onto the end of the array under them.
    Append {
        count: u32,
    },
    /// Pops a value into a literal's field named by the pool.
    DefineProp {
        index: u32,
    },
    /// Pops a value and a key into a literal's field.
    DefineComputed,
    /// Pops a getter or a setter into a literal's accessor named by the pool, `get name() {…}`.
    DefineAccessor {
        index: u32,
        getter: bool,
    },
    /// Pops a getter or a setter and a key into a literal's accessor, `get [key]() {…}`.
    DefineComputedAccessor {
        getter: bool,
    },
    /// A name sought through the scopes then the global object, for `eval`'s code.
    ///
    /// `call` pushes the receiver too. `type_of` answers `undefined` for a name nowhere.
    Name {
        index: u32,
        call: bool,
        type_of: bool,
    },
    /// `new`, the constructor and `argc` arguments off, the object on.
    New {
        argc: u32,
    },

    /// An instruction taken whole, `pops` values in and `pushes` out, executed by the engine.
    Generic {
        instr: Instr,
        pops: u8,
        pushes: u8,
    },
}

/// The kinds of [`Micro::Suspend`].
pub(crate) struct Suspend;

impl Suspend {
    pub(crate) const YIELD: u8 = 0;
    pub(crate) const RESULT: u8 = 1;
    pub(crate) const AWAIT: u8 = 2;
    pub(crate) const START: u8 = 3;

    /// Whether a resume at the next instruction brings a value, every stop but the start.
    pub(crate) fn sends(kind: u8) -> bool {
        kind != Self::START
    }
}

/// The operations one instruction is made of, never empty but for [`Instr::Nop`] and markers.
pub(crate) type Micros = SmallVec<[Micro; 5]>;

impl Micro {
    /// What it takes off the stack and puts on, along the path that falls through.
    #[must_use]
    pub(crate) fn effect(self) -> (u32, u32) {
        use Micro as M;
        match self {
            M::Undefined
            | M::Null
            | M::Bool(_)
            | M::Empty
            | M::Int(_)
            | M::Constant(_)
            | M::Intrinsic(_) => (0, 1),
            M::Local { .. } | M::Var { .. } | M::Import { .. } | M::Global { .. } => (0, 1),
            M::This
            | M::Callee
            | M::NewTarget
            | M::Home
            | M::GlobalThis
            | M::Argument(_)
            | M::RestArgs { .. }
            | M::GetArguments => (0, 1),
            M::SetArguments => (1, 0),
            M::CallSpread | M::CallArguments => (3, 1),
            M::ReflectArguments => (4, 1),
            M::NewSpread => (2, 1),
            M::Pop(n) => (n, 0),
            M::Peek(n) => (n + 1, n + 2),
            M::Swap => (2, 2),
            M::Rot3Down => (3, 3),
            M::SetLocal { keep, .. } | M::SetVar { keep, .. } => (1, u32::from(keep)),
            M::ClearLocals { .. } | M::DebuggerKeyword | M::CountBlock(_) => (0, 0),
            M::SetGlobal { .. } => (1, 0),
            M::Binary(_) | M::Compare(_) => (2, 1),
            M::Unary(_) => (1, 1),
            M::GetProp { .. } => (1, 1),
            M::SetProp { keep, .. } => (2, u32::from(keep)),
            M::GetElem => (2, 1),
            M::SetElem { keep } => (3, u32::from(keep)),
            M::GetPrivate { .. } => (2, 1),
            M::SetPrivate { .. } | M::DefinePrivate { .. } => (3, 1),
            M::Initializer => (0, 1),
            // What stays of a class being made is popped and pushed back.
            M::MakeClassPair | M::RunStatics { .. } => (2, 2),
            M::DefineMethod { .. } => (3, 1),
            M::DefineField { .. } | M::DeferStatic { .. } => (4, 2),
            M::SetInitializer => (3, 2),
            M::NewPrivateName { .. } | M::FieldKey { .. } => (0, 1),
            M::GetIterator { .. } | M::GetAsyncIterator { .. } => (1, 3),
            M::IteratorNext { .. } | M::IteratorNextRaw => (0, 1),
            M::IteratorRest => (1, 2),
            M::IteratorSkip => (0, 0),
            M::IteratorStep { .. } => (1, 1),
            M::AsyncClose { .. } => (3, 1),
            M::AsyncCloseCheck => (1, 0),
            M::IteratorClose => (3, 0),
            M::IteratorCloseQuiet => (4, 1),
            M::Concat { count } => (count, 1),
            M::NewRegExp { .. } | M::TemplateObject { .. } => (0, 1),
            M::SuperBase => (1, 1),
            M::SuperConstructor => (1, 2),
            M::SuperCall { argc } => (argc + 2, 1),
            M::SuperCallSpread => (3, 1),
            M::BindThis => (1, 1),
            M::InitializeInstance => (2, 1),
            M::ForInStart => (1, 3),
            M::ForInNext { .. } => (0, 1),
            M::DeleteProp { .. } => (1, 1),
            M::GetSuper { .. } => (2, 1),
            M::DeleteElem => (2, 1),
            M::SetHome { .. } => (0, 0),
            M::AppendSpread | M::ObjectSpread | M::SetProto => (1, 0),
            M::HasPrivate { .. } | M::ObjectRest => (2, 1),
            M::Jump(_) | M::Switch { .. } => (0, 0),
            M::Branch { test, .. } => match test {
                Test::Truthy(_) => (1, 0),
                // The short circuit pops along the jump. Along the fall-through the value stays for
                // the property read after it.
                Test::Nullish => (1, 1),
                Test::Compare(..) => (2, 0),
                // Along the fall-through the value is popped. Along the jump it stays.
                Test::KeepIfTruthy(_) | Test::KeepUnlessNullish => (1, 0),
            },
            M::Return | M::Throw => (1, 0),
            M::Call { argc } => (argc + 2, 1),
            M::Name { call, .. } => (0, 1 + u32::from(call)),
            M::NewObject
            | M::NewObjectConst { .. }
            | M::NewArray { .. }
            | M::NewArrayConst { .. } => (0, 1),
            M::PushScope { .. } | M::PopScope | M::CopyScope => (0, 0),
            M::Closure { .. } => (0, 1),
            M::SetFunctionName { .. } => (1, 1),
            M::NameFromKey { .. } => (2, 2),
            // The object or the array stays, popped and pushed back.
            M::InitProp { .. } | M::DefineProp { .. } | M::DefineAccessor { .. } => (2, 1),
            M::Append { count } => (count + 1, 1),
            M::DefineComputed | M::DefineComputedAccessor { .. } => (3, 1),
            M::New { argc } => (argc + 1, 1),
            M::Suspend { kind } => (u32::from(kind != Suspend::START), 0),
            M::ResumeCheck { .. } => (0, 0),
            M::DelegateCall { .. } => (0, 2),
            M::DelegateResult { .. } => (1, 1),
            M::DelegateResume { .. } => (1, 0),
            M::ThrowType { .. } => (0, 0),
            M::Generic { pops, pushes, .. } => (u32::from(pops), u32::from(pushes)),
        }
    }

    /// What the stack's depth changes by along the jump, for an operation that jumps.
    #[must_use]
    pub(crate) fn taken_delta(self) -> i32 {
        match self {
            Micro::Branch {
                test: Test::KeepIfTruthy(_) | Test::KeepUnlessNullish,
                ..
            } => 0,
            Micro::Branch {
                test: Test::Truthy(_) | Test::Nullish,
                ..
            } => -1,
            Micro::Branch {
                test: Test::Compare(..),
                ..
            } => -2,
            // The result popped, and nothing pushed.
            Micro::IteratorStep { .. } => -1,
            // The three popped, and nothing pushed.
            Micro::AsyncClose { .. } => -3,
            _ => 0,
        }
    }

    /// Where it jumps, if it does.
    #[must_use]
    pub(crate) fn target(self) -> Option<Pc> {
        match self {
            Micro::Jump(target)
            | Micro::Branch { target, .. }
            | Micro::IteratorNext { target }
            | Micro::IteratorStep { target }
            | Micro::AsyncClose { target, .. }
            | Micro::ForInNext { target } => Some(target),
            Micro::ResumeCheck { on_return } if on_return != Pc::MAX => Some(on_return),
            Micro::DelegateResult { target } => Some(target),
            _ => None,
        }
    }

    /// Whether control never falls through, as for a suspension, entered afresh by a resume.
    #[must_use]
    pub(crate) fn ends(self) -> bool {
        matches!(
            self,
            Micro::Jump(_)
                | Micro::Return
                | Micro::Throw
                | Micro::ThrowType { .. }
                | Micro::Suspend { .. }
        )
    }

    /// The frame slots it writes, the only way locals change without `arguments` or `eval`.
    #[must_use]
    pub(crate) fn written(self) -> std::ops::Range<u32> {
        match self {
            Micro::SetLocal { slot, .. } => slot..slot + 1,
            Micro::ClearLocals { from, count } => from..from + count,
            Micro::DelegateResume { base } => base..base + 2,
            _ => 0..0,
        }
    }
}

/// Takes an instruction apart.
#[must_use]
pub(crate) fn decode(instr: Instr) -> Micros {
    use Instr as I;
    use Micro as M;
    let local = |slot: u16| M::Local {
        slot: u32::from(slot),
        checked: false,
    };
    let local8 = |slot: u8| M::Local {
        slot: u32::from(slot),
        checked: false,
    };
    let store = |slot: u32| M::SetLocal {
        slot,
        binding: Binding::Plain,
        keep: false,
    };
    let step = |up: u16| M::Unary(if up != 0 { Unary::Inc } else { Unary::Dec });
    let generic = |pops: u8, pushes: u8| M::Generic {
        instr,
        pops,
        pushes,
    };
    match instr {
        // constants
        I::PushUndefined => smallvec![M::Undefined],
        I::PushNull => smallvec![M::Null],
        I::PushTrue => smallvec![M::Bool(true)],
        I::PushFalse => smallvec![M::Bool(false)],
        I::PushInt(value) => smallvec![M::Int(value)],
        I::PushIntrinsic(id) => smallvec![M::Intrinsic(id)],
        I::PushConst(index) => smallvec![M::Constant(index)],
        I::PushEmpty => smallvec![M::Empty],

        // the stack
        I::Pop => smallvec![M::Pop(1)],
        I::PopN(n) => smallvec![M::Pop(n)],
        I::Dup => smallvec![M::Peek(0)],
        I::DupSecond => smallvec![M::Peek(1)],
        I::Swap => smallvec![M::Swap],
        I::Peek(n) => smallvec![M::Peek(n)],
        I::Rot3Down => smallvec![M::Rot3Down],

        // frame slots
        I::GetLocal(slot) => smallvec![M::Local {
            slot,
            checked: false
        }],
        I::GetLocalForCall(slot) => smallvec![
            M::Local {
                slot,
                checked: false
            },
            M::Undefined
        ],
        I::GetLocalChecked(slot) => smallvec![M::Local {
            slot,
            checked: true
        }],
        I::SetLocal(slot) => smallvec![store(slot)],
        I::SetLocalChecked(slot) => smallvec![M::SetLocal {
            slot,
            binding: Binding::Checked,
            keep: false
        }],
        I::StoreLocal(slot) => smallvec![M::SetLocal {
            slot,
            binding: Binding::Plain,
            keep: true
        }],
        I::InitLocal(slot) => smallvec![M::SetLocal {
            slot,
            binding: Binding::Init,
            keep: false
        }],
        I::SetLocalConst(slot) => smallvec![M::SetLocal {
            slot,
            binding: Binding::Const,
            keep: false
        }],
        I::ClearLocal(slot) => smallvec![M::ClearLocals {
            from: slot,
            count: 1
        }],
        I::ClearLocals { from, count } => smallvec![M::ClearLocals {
            from: u32::from(from),
            count: u32::from(count)
        }],
        I::IntLocal {
            number,
            local: slot,
        } => smallvec![M::Int(i32::from(number)), local(slot)],
        I::IntLocalChecked {
            number,
            local: slot,
        } => {
            smallvec![
                M::Int(i32::from(number)),
                M::Local {
                    slot: u32::from(slot),
                    checked: true
                }
            ]
        }
        I::StrictEqIntLocal {
            number,
            local: slot,
        } => {
            smallvec![
                M::Int(i32::from(number)),
                local(slot),
                M::Compare(Compare::StrictEq)
            ]
        }
        I::StrictEqIntLocalChecked {
            local: slot,
            number,
        } => smallvec![
            M::Local {
                slot: u32::from(slot),
                checked: true
            },
            M::Int(i32::from(number)),
            M::Compare(Compare::StrictEq)
        ],
        I::IntLocalProp {
            number,
            local: slot,
            prop,
        } => {
            smallvec![
                M::Int(i32::from(number)),
                local(slot),
                M::GetProp {
                    site: u32::from(prop)
                }
            ]
        }

        // captured bindings
        I::GetVar { depth, index } => smallvec![M::Var {
            depth: u32::from(depth),
            index,
            checked: false
        }],
        I::GetVarChecked { depth, index } => {
            smallvec![M::Var {
                depth: u32::from(depth),
                index,
                checked: true
            }]
        }
        I::GetImport { depth, index } => smallvec![M::Import {
            depth: u32::from(depth),
            index
        }],
        I::GetVarForCall { depth, index } => {
            smallvec![
                M::Var {
                    depth: u32::from(depth),
                    index,
                    checked: false
                },
                M::Undefined
            ]
        }
        I::GetVarForCallLocal {
            depth,
            index,
            local: slot,
        } => smallvec![
            M::Var {
                depth: u32::from(depth),
                index: u32::from(index),
                checked: false
            },
            M::Undefined,
            local(slot)
        ],
        I::GetVarForCallLocalChecked {
            depth,
            index,
            local: slot,
        } => smallvec![
            M::Var {
                depth: u32::from(depth),
                index: u32::from(index),
                checked: false
            },
            M::Undefined,
            M::Local {
                slot: u32::from(slot),
                checked: true
            }
        ],
        I::SetVar { depth, index } => smallvec![M::SetVar {
            depth: u32::from(depth),
            index,
            binding: Binding::Plain,
            keep: false
        }],
        I::SetVarChecked { depth, index } => smallvec![M::SetVar {
            depth: u32::from(depth),
            index,
            binding: Binding::Checked,
            keep: false
        }],
        I::StoreVar { depth, index } => smallvec![M::SetVar {
            depth: u32::from(depth),
            index,
            binding: Binding::Plain,
            keep: true
        }],
        I::InitVar { depth, index } => smallvec![M::SetVar {
            depth: u32::from(depth),
            index,
            binding: Binding::Init,
            keep: false
        }],

        // globals
        I::GetGlobal(site) => smallvec![M::Global {
            site,
            or_undefined: false
        }],
        I::GetName(index) => smallvec![M::Name {
            index,
            call: false,
            type_of: false
        }],
        I::NewObject => smallvec![M::NewObject],
        I::PushScope(index) => smallvec![M::PushScope { index }],
        I::PopScope => smallvec![M::PopScope],
        I::CopyScope => smallvec![M::CopyScope],
        I::Closure(index) => smallvec![M::Closure { index }],
        I::SetFunctionName(index) => smallvec![M::SetFunctionName { index }],
        I::NameFromKey(kind) => smallvec![M::NameFromKey { kind }],
        I::NewObjectConst(index) => smallvec![M::NewObjectConst { index }],
        I::InitProp { slot, .. } => smallvec![M::InitProp {
            slot: u32::from(slot)
        }],
        I::NewArray(capacity) => smallvec![M::NewArray { capacity }],
        I::NewArrayConst(index) => smallvec![M::NewArrayConst { index }],
        I::AppendElem => smallvec![M::Append { count: 1 }],
        I::AppendValues(count) => smallvec![M::Append { count }],
        I::DefineProp(index) => smallvec![M::DefineProp { index }],
        I::DefineComputed => smallvec![M::DefineComputed],
        I::DefineGetter(index) => smallvec![M::DefineAccessor {
            index,
            getter: true
        }],
        I::DefineSetter(index) => smallvec![M::DefineAccessor {
            index,
            getter: false
        }],
        I::DefineComputedGetter => smallvec![M::DefineComputedAccessor { getter: true }],
        I::DefineComputedSetter => smallvec![M::DefineComputedAccessor { getter: false }],
        I::GetNameForCall(index) => smallvec![M::Name {
            index,
            call: true,
            type_of: false
        }],
        I::TypeOfName(index) => smallvec![M::Name {
            index,
            call: false,
            type_of: true
        }],
        I::GetGlobalForCall(site) => smallvec![
            M::Global {
                site,
                or_undefined: false
            },
            M::Undefined
        ],
        I::GetGlobalOrUndefined(site) => smallvec![M::Global {
            site,
            or_undefined: true
        }],
        I::SetGlobal(site) => smallvec![M::SetGlobal { site }],
        I::StepGlobal { index, up } => smallvec![
            M::Global {
                site: u32::from(index),
                or_undefined: false
            },
            M::Unary(Unary::ToNumeric),
            step(up),
            M::SetGlobal {
                site: u32::from(index)
            }
        ],

        // properties
        I::GetProp(site) => smallvec![M::GetProp { site }],
        I::GetThisProp(site) => smallvec![M::This, M::GetProp { site }],
        I::GetVarProp { depth, index, prop } => {
            smallvec![
                M::Var {
                    depth: u32::from(depth),
                    index: u32::from(index),
                    checked: false
                },
                M::GetProp {
                    site: u32::from(prop)
                }
            ]
        }
        I::GetPropForCall(site) => smallvec![M::Peek(0), M::GetProp { site }, M::Swap],
        I::GetThisPropForCall(site) => smallvec![M::This, M::Peek(0), M::GetProp { site }, M::Swap],
        I::GetLocalProp { local: slot, prop } => smallvec![
            local(slot),
            M::GetProp {
                site: u32::from(prop)
            }
        ],
        I::GetLocalPropKeep { local: slot, prop } => {
            smallvec![
                local(slot),
                M::Peek(0),
                M::GetProp {
                    site: u32::from(prop)
                }
            ]
        }
        I::GetLocalPropForCall { local: slot, prop } => {
            smallvec![
                local(slot),
                M::Peek(0),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Swap
            ]
        }
        I::GetGlobalPropForCall { global, prop } => smallvec![
            M::Global {
                site: u32::from(global),
                or_undefined: false
            },
            M::Peek(0),
            M::GetProp {
                site: u32::from(prop)
            },
            M::Swap
        ],
        I::GetLocalPropToLocal {
            local: slot,
            out,
            prop,
        } => {
            smallvec![
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                store(u32::from(out))
            ]
        }
        I::GetPrivate(site) => smallvec![M::GetPrivate { site }],
        I::GetThisPrivate { depth, index, site } => smallvec![
            M::This,
            M::Var {
                depth: u32::from(depth),
                index: u32::from(index),
                checked: false
            },
            M::GetPrivate {
                site: u32::from(site)
            }
        ],
        I::SetPrivate(site) => smallvec![M::SetPrivate { site }],
        I::DefinePrivate(site) => smallvec![M::DefinePrivate { site }],
        I::GetInitializer => smallvec![M::Initializer],
        I::MakeClassPair => smallvec![M::MakeClassPair],
        I::DefineMethod(kind) => smallvec![M::DefineMethod { kind }],
        I::DefineField(kind) => smallvec![M::DefineField { kind }],
        I::SetInitializer => smallvec![M::SetInitializer],
        I::DeferStatic(slot) => smallvec![M::DeferStatic { slot }],
        I::RunStatics(slot) => smallvec![M::RunStatics { slot }],
        I::NewPrivateName(index) => smallvec![M::NewPrivateName { index }],
        I::FieldKey(n) => smallvec![M::FieldKey { n }],
        I::GetIterator(line) => smallvec![M::GetIterator { line }],
        I::GetAsyncIterator(line) => smallvec![M::GetAsyncIterator { line }],
        I::IteratorNextRaw => smallvec![M::IteratorNextRaw],
        I::IteratorRest => smallvec![M::IteratorRest],
        I::IteratorSkip => smallvec![M::IteratorSkip],
        I::IteratorStep(target) => smallvec![M::IteratorStep { target }],
        I::AsyncCloseBegin(target) => smallvec![M::AsyncClose {
            target,
            quiet: false
        }],
        I::AsyncCloseQuiet(target) => smallvec![M::AsyncClose {
            target,
            quiet: true
        }],
        I::AsyncCloseCheck => smallvec![M::AsyncCloseCheck],
        I::IteratorNext(target) => smallvec![M::IteratorNext { target }],
        I::IteratorClose => smallvec![M::IteratorClose],
        I::IteratorCloseThrow => smallvec![M::IteratorCloseQuiet, M::Throw],
        I::Concat(count) => smallvec![M::Concat { count }],
        I::NewRegExp(index) => smallvec![M::NewRegExp { index }],
        I::ForInStart => smallvec![M::ForInStart],
        I::ForInNext(target) => smallvec![M::ForInNext { target }],
        I::DeleteProp(index) => smallvec![M::DeleteProp { index }],
        I::DeleteElem => smallvec![M::DeleteElem],
        I::GetSuperBase => smallvec![M::SuperBase],
        I::GetSuperConstructor => smallvec![M::SuperConstructor],
        I::SuperCall(argc) => smallvec![M::SuperCall { argc }],
        I::SuperCallSpread => smallvec![M::SuperCallSpread],
        I::BindThis => smallvec![M::BindThis],
        // The instance stays on the stack, as the interpreter's peeks at it.
        I::BindThisVar { depth, index } => smallvec![M::SetVar {
            depth: u32::from(depth),
            index,
            binding: Binding::Unbound,
            keep: true
        }],
        I::InitializeInstance => smallvec![M::InitializeInstance],
        I::GetPropSuper(index) => smallvec![M::GetSuper { index }],
        I::TemplateObject(index) => smallvec![M::TemplateObject { index }],
        I::SetHome(depth) => smallvec![M::SetHome { depth }],
        I::AppendSpread => smallvec![M::AppendSpread],
        I::ObjectSpread => smallvec![M::ObjectSpread],
        I::ObjectRest => smallvec![M::ObjectRest],
        I::SetProto => smallvec![M::SetProto],
        I::HasPrivate(site) => smallvec![M::HasPrivate { site }],
        I::SetProp(site) => smallvec![M::SetProp { site, keep: true }],
        I::SetPropDrop(site) => smallvec![M::SetProp { site, keep: false }],
        I::AddIntoProp(site) => smallvec![M::Binary(Binary::Add), M::SetProp { site, keep: false }],
        I::SubIntoProp(site) => smallvec![M::Binary(Binary::Sub), M::SetProp { site, keep: false }],
        I::MulIntoProp(site) => smallvec![M::Binary(Binary::Mul), M::SetProp { site, keep: false }],
        I::GetElem => smallvec![M::GetElem],
        I::GetLocalElem { array, index } => smallvec![local(array), local(index), M::GetElem],
        I::GetLocalElemToLocal { array, index, out } => {
            smallvec![
                local8(array),
                local8(index),
                M::GetElem,
                store(u32::from(out))
            ]
        }
        I::SetElem => smallvec![M::SetElem { keep: true }],
        I::SetElemDrop => smallvec![M::SetElem { keep: false }],

        // arithmetic, fused
        I::AddLocalProp { local: slot, prop } => {
            smallvec![
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Add)
            ]
        }
        I::SubLocalProp { local: slot, prop } => {
            smallvec![
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Sub)
            ]
        }
        I::MulLocalProp { local: slot, prop } => {
            smallvec![
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Mul)
            ]
        }
        I::AddLocalsProp {
            a,
            local: slot,
            prop,
        } => {
            smallvec![
                local8(a),
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Add)
            ]
        }
        I::SubLocalsProp {
            a,
            local: slot,
            prop,
        } => {
            smallvec![
                local8(a),
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Sub)
            ]
        }
        I::MulLocalsProp {
            a,
            local: slot,
            prop,
        } => {
            smallvec![
                local8(a),
                local8(slot),
                M::GetProp {
                    site: u32::from(prop)
                },
                M::Binary(Binary::Mul)
            ]
        }
        I::AddLocals { a, b } => smallvec![local(a), local(b), M::Binary(Binary::Add)],
        I::SubLocals { a, b } => smallvec![local(a), local(b), M::Binary(Binary::Sub)],
        I::MulLocals { a, b } => smallvec![local(a), local(b), M::Binary(Binary::Mul)],
        I::AddLocalNumber { a, number } => smallvec![
            local(a),
            M::Constant(u32::from(number)),
            M::Binary(Binary::Add)
        ],
        I::SubLocalNumber { a, number } => smallvec![
            local(a),
            M::Constant(u32::from(number)),
            M::Binary(Binary::Sub)
        ],
        I::MulLocalNumber { a, number } => smallvec![
            local(a),
            M::Constant(u32::from(number)),
            M::Binary(Binary::Mul)
        ],
        I::AddLocal { b } => smallvec![local(b), M::Binary(Binary::Add)],
        I::SubLocal { b } => smallvec![local(b), M::Binary(Binary::Sub)],
        I::MulLocal { b } => smallvec![local(b), M::Binary(Binary::Mul)],
        I::AddMulLocals { a, b } => smallvec![
            local(a),
            local(b),
            M::Binary(Binary::Mul),
            M::Binary(Binary::Add)
        ],
        I::SubMulLocals { a, b } => smallvec![
            local(a),
            local(b),
            M::Binary(Binary::Mul),
            M::Binary(Binary::Sub)
        ],
        I::AddLocalsToLocal { a, b, out } => {
            smallvec![
                local8(a),
                local8(b),
                M::Binary(Binary::Add),
                store(u32::from(out))
            ]
        }
        I::SubLocalsToLocal { a, b, out } => {
            smallvec![
                local8(a),
                local8(b),
                M::Binary(Binary::Sub),
                store(u32::from(out))
            ]
        }
        I::MulLocalsToLocal { a, b, out } => {
            smallvec![
                local8(a),
                local8(b),
                M::Binary(Binary::Mul),
                store(u32::from(out))
            ]
        }
        I::AddLocalNumberToLocal { a, out, number } => smallvec![
            local8(a),
            M::Constant(u32::from(number)),
            M::Binary(Binary::Add),
            store(u32::from(out))
        ],
        I::SubLocalNumberToLocal { a, out, number } => smallvec![
            local8(a),
            M::Constant(u32::from(number)),
            M::Binary(Binary::Sub),
            store(u32::from(out))
        ],
        I::AddLocalPropToLocal {
            local: slot,
            out,
            prop,
        } => smallvec![
            local8(slot),
            M::GetProp {
                site: u32::from(prop)
            },
            M::Binary(Binary::Add),
            store(u32::from(out))
        ],
        I::SubLocalPropToLocal {
            local: slot,
            out,
            prop,
        } => smallvec![
            local8(slot),
            M::GetProp {
                site: u32::from(prop)
            },
            M::Binary(Binary::Sub),
            store(u32::from(out))
        ],
        I::MulLocalPropToLocal {
            local: slot,
            out,
            prop,
        } => smallvec![
            local8(slot),
            M::GetProp {
                site: u32::from(prop)
            },
            M::Binary(Binary::Mul),
            store(u32::from(out))
        ],
        I::AddMulLocalsToLocal { a, b, out } => smallvec![
            local8(a),
            local8(b),
            M::Binary(Binary::Mul),
            M::Binary(Binary::Add),
            store(u32::from(out))
        ],
        I::SubMulLocalsToLocal { a, b, out } => smallvec![
            local8(a),
            local8(b),
            M::Binary(Binary::Mul),
            M::Binary(Binary::Sub),
            store(u32::from(out))
        ],
        I::DivToLocal(out) => smallvec![M::Binary(Binary::Div), store(out)],
        I::StepLocal { slot, up } => {
            let slot = u32::from(slot);
            smallvec![
                M::Local {
                    slot,
                    checked: false
                },
                M::Unary(Unary::ToNumeric),
                step(up),
                store(slot)
            ]
        }
        I::PostStepLocal { slot, up } => {
            let slot = u32::from(slot);
            smallvec![
                M::Local {
                    slot,
                    checked: false
                },
                M::Unary(Unary::ToNumeric),
                M::Peek(0),
                step(up),
                store(slot)
            ]
        }

        // operators
        I::Add => smallvec![M::Binary(Binary::Add)],
        I::Sub => smallvec![M::Binary(Binary::Sub)],
        I::Mul => smallvec![M::Binary(Binary::Mul)],
        I::Div => smallvec![M::Binary(Binary::Div)],
        I::Rem => smallvec![M::Binary(Binary::Rem)],
        I::Pow => smallvec![M::Binary(Binary::Pow)],
        I::BitAnd => smallvec![M::Binary(Binary::BitAnd)],
        I::BitOr => smallvec![M::Binary(Binary::BitOr)],
        I::BitXor => smallvec![M::Binary(Binary::BitXor)],
        I::Shl => smallvec![M::Binary(Binary::Shl)],
        I::Shr => smallvec![M::Binary(Binary::Shr)],
        I::UShr => smallvec![M::Binary(Binary::UShr)],
        I::EqNull => smallvec![M::Unary(Unary::IsNullish)],
        I::NeNull => smallvec![M::Unary(Unary::NotNullish)],
        I::LooseEq => smallvec![M::Compare(Compare::LooseEq)],
        I::LooseNe => smallvec![M::Compare(Compare::LooseNe)],
        I::StrictEq => smallvec![M::Compare(Compare::StrictEq)],
        I::StrictNe => smallvec![M::Compare(Compare::StrictNe)],
        I::Lt => smallvec![M::Compare(Compare::Lt)],
        I::Le => smallvec![M::Compare(Compare::Le)],
        I::Gt => smallvec![M::Compare(Compare::Gt)],
        I::Ge => smallvec![M::Compare(Compare::Ge)],
        I::In => smallvec![M::Compare(Compare::In)],
        I::InstanceOf => smallvec![M::Compare(Compare::InstanceOf)],
        I::Neg => smallvec![M::Unary(Unary::Neg)],
        I::Pos => smallvec![M::Unary(Unary::Pos)],
        I::Not => smallvec![M::Unary(Unary::Not)],
        I::BitNot => smallvec![M::Unary(Unary::BitNot)],
        I::TypeOf => smallvec![M::Unary(Unary::TypeOf)],
        I::Void => smallvec![M::Unary(Unary::Void)],
        I::ToNumeric => smallvec![M::Unary(Unary::ToNumeric)],
        I::Inc => smallvec![M::Unary(Unary::Inc)],
        I::Dec => smallvec![M::Unary(Unary::Dec)],
        I::RequireCoercible => smallvec![M::Unary(Unary::RequireCoercible)],
        I::ToPropertyKey => smallvec![M::Unary(Unary::ToPropertyKey)],
        I::ToStringOp => smallvec![M::Unary(Unary::ToString)],
        I::ToObject => smallvec![M::Unary(Unary::ToObject)],

        // control
        I::Jump(target) => smallvec![M::Jump(target)],
        I::JumpIfLt(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Lt, true),
            target
        }],
        I::JumpIfLe(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Le, true),
            target
        }],
        I::JumpIfGt(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Gt, true),
            target
        }],
        I::JumpIfGe(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Ge, true),
            target
        }],
        I::JumpIfNotLt(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Lt, false),
            target
        }],
        I::JumpIfNotLe(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Le, false),
            target
        }],
        I::JumpIfNotGt(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Gt, false),
            target
        }],
        I::JumpIfNotGe(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::Ge, false),
            target
        }],
        I::JumpIfTrue(target) => smallvec![M::Branch {
            test: Test::Truthy(true),
            target
        }],
        I::JumpIfFalse(target) => smallvec![M::Branch {
            test: Test::Truthy(false),
            target
        }],
        I::JumpIfTrueElsePop(target) => smallvec![M::Branch {
            test: Test::KeepIfTruthy(true),
            target
        }],
        I::JumpIfFalseElsePop(target) => smallvec![M::Branch {
            test: Test::KeepIfTruthy(false),
            target
        }],
        I::JumpIfNullishElsePop(target) => smallvec![M::Branch {
            test: Test::KeepUnlessNullish,
            target
        }],
        I::JumpIfNullish(target) => smallvec![M::Branch {
            test: Test::Nullish,
            target
        }],
        I::JumpIfStrictEq(target) => smallvec![M::Branch {
            test: Test::Compare(Compare::StrictEq, true),
            target
        }],
        I::JumpIfNotStrictEq(target) => {
            smallvec![M::Branch {
                test: Test::Compare(Compare::StrictEq, false),
                target
            }]
        }
        // A jump through the table where the value is an integer, and the comparison chain after
        // it, which still answers the same, where it is not.
        I::Switch(table) => smallvec![M::Switch { table }],
        I::Return => smallvec![M::Return],
        I::ReturnUndefined => smallvec![M::Undefined, M::Return],
        I::ReturnLocal(slot) => smallvec![
            M::Local {
                slot,
                checked: false
            },
            M::Return
        ],
        I::Throw => smallvec![M::Throw],

        // calls
        I::Call(argc) => smallvec![M::Call { argc }],
        I::New(argc) => smallvec![M::New { argc }],

        // the running function
        I::GetCallee => smallvec![M::Callee],
        // `this`, in a derived constructor it throws before `super()`, which the builder refuses.
        I::GetThis => smallvec![M::This],
        I::GetNewTarget => smallvec![M::NewTarget],
        I::GetHome => smallvec![M::Home],
        I::GetGlobalThis => smallvec![M::GlobalThis],
        I::GetArg(index) => smallvec![M::Argument(index)],

        I::Nop => SmallVec::new(),
        // A statement marker exists only under a debugger, which needs an interpreter frame, so the
        // body stays interpreted.
        I::Debugger(false) => smallvec![M::Generic {
            instr,
            pops: 0,
            pushes: 0
        }],
        I::Debugger(true) => smallvec![M::DebuggerKeyword],
        I::CountBlock(slot) => smallvec![M::CountBlock(slot)],

        // suspending
        I::Yield => smallvec![M::Suspend {
            kind: Suspend::YIELD
        }],
        I::YieldResult => smallvec![M::Suspend {
            kind: Suspend::RESULT
        }],
        I::Await => smallvec![M::Suspend {
            kind: Suspend::AWAIT
        }],
        I::GeneratorStart => smallvec![M::Suspend {
            kind: Suspend::START
        }],
        I::ResumeCheck(on_return) => smallvec![M::ResumeCheck { on_return }],
        I::DelegateCall(base) => smallvec![M::DelegateCall { base }],
        I::DelegateResult(target) => smallvec![M::DelegateResult { target }],
        I::DelegateResume(base) => smallvec![M::DelegateResume { base }],
        I::ThrowType(index) => smallvec![M::ThrowType { index }],
        I::RestArgs(from) => smallvec![M::RestArgs { from }],
        I::GetArguments => smallvec![M::GetArguments],
        I::SetArguments => smallvec![M::SetArguments],
        I::CallArguments => smallvec![M::CallArguments],
        I::ReflectArguments => smallvec![M::ReflectArguments],
        I::CallSpread => smallvec![M::CallSpread],
        I::NewSpread => smallvec![M::NewSpread],

        // A script's global declarations are the engine's, their stack effects letting the shape be
        // walked through them.
        I::CheckGlobalVar(_)
        | I::CheckGlobalLexical(_)
        | I::DeclareGlobalLexical(_)
        | I::CheckGlobalFunction(_)
        | I::DeclareGlobalVar(_) => {
            smallvec![M::Generic {
                instr,
                pops: 0,
                pushes: 0
            }]
        }
        I::DeclareGlobalFunction(_) | I::InitReplLexical(_) => smallvec![M::Generic {
            instr,
            pops: 1,
            pushes: 0
        }],

        // taken whole
        _ => {
            if let Some((pops, pushes)) = whole(instr) {
                smallvec![generic(pops, pushes)]
            } else {
                smallvec![M::Generic {
                    instr,
                    pops: u8::MAX,
                    pushes: u8::MAX
                }]
            }
        }
    }
}

/// What an instruction taken whole does to the stack, `None` where it depends on more.
///
/// As for a suspension, an interpreter jump or a direct `eval`, which refuse the body.
fn whole(instr: Instr) -> Option<(u8, u8)> {
    use Instr as I;
    Some(match instr {
        I::GetArguments | I::GetInitializer => (0, 1),
        I::Closure(_)
        | I::TemplateObject(_)
        | I::NewRegExp(_)
        | I::NewObject
        | I::NewObjectConst(_) => (0, 1),
        I::NewArray(_)
        | I::NewArrayConst(_)
        | I::RestArgs(_)
        | I::FieldKey(_)
        | I::NewPrivateName(_) => (0, 1),
        I::MakeClass(_) | I::ImportMeta | I::ForInStart => (1, 1),
        I::Concat(n) => (u8::try_from(n).ok()?, 1),
        I::SetFunctionName(_) | I::NameLikeCallee | I::InferClassName(_) | I::SetHome(_) => (0, 0),
        I::NameFromKey(_) => (0, 0),
        I::InitProp { .. } => (1, 0),
        I::DefineProp(_)
        | I::DefineGetter(_)
        | I::DefineSetter(_)
        | I::AppendElem
        | I::AppendSpread => (1, 0),
        I::SetProto | I::ObjectSpread => (1, 0),
        I::DefineComputed | I::DefineComputedGetter | I::DefineComputedSetter => (2, 0),
        I::AppendValues(n) => (u8::try_from(n).ok()?, 0),
        I::DeleteProp(_) => (1, 1),
        I::DeleteElem => (2, 1),
        I::GetElemSuper => (3, 1),
        I::SetPropSuper(_) => (3, 1),
        I::SetElemSuper => (4, 1),
        I::GetPrivate(_) => (2, 1),
        I::SetPrivate(_) => (3, 1),
        I::HasPrivate(_) => (2, 1),
        I::DefinePrivate(_) => (3, 1),
        I::DefineField(_) => (3, 1),
        I::DefineMethod(_) => (2, 0),
        I::MakeClassPair => (2, 2),
        I::SetInitializer => (1, 0),
        I::DeferStatic(_) => (2, 0),
        I::RunStatics(_) => (0, 0),
        I::ObjectRest => (2, 1),
        I::GetIterator(_) | I::GetAsyncIterator(_) => (1, 3),
        I::IteratorClose => (3, 0),
        I::IteratorCloseThrow => (4, 0),
        I::CallArguments => (3, 1),
        I::ReflectArguments => (4, 1),
        I::CallSpread => (3, 1),
        I::NewSpread => (2, 1),
        I::SuperCallSpread => (3, 1),
        I::ThrowReference(_) | I::ThrowType(_) => (0, 0),
        I::CheckResolvable(_) => (0, 1),
        I::SetGlobalChecked(_) => (2, 1),
        I::NewDisposal(_) | I::DisposeNormal(_) => (0, 0),
        I::AddDisposable { .. } => (0, 0),
        I::DisposeThrow(_) => (1, 0),
        I::ImportCall { argc, .. } => (u8::try_from(argc).ok()?, 1),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fused_instruction_is_what_it_fuses() {
        let net = |instr: Instr| -> i32 {
            decode(instr)
                .iter()
                .map(|&micro| {
                    let (pops, pushes) = micro.effect();
                    pushes as i32 - pops as i32
                })
                .sum()
        };
        assert_eq!(net(Instr::AddLocalsToLocal { a: 1, b: 2, out: 3 }), 0);
        assert_eq!(net(Instr::GetLocalPropForCall { local: 1, prop: 2 }), 2);
        assert_eq!(net(Instr::GetGlobalPropForCall { global: 1, prop: 2 }), 2);
        assert_eq!(net(Instr::AddMulLocals { a: 1, b: 2 }), 0);
        assert_eq!(net(Instr::PostStepLocal { slot: 1, up: 1 }), 1);
        assert_eq!(net(Instr::StepLocal { slot: 1, up: 1 }), 0);
        assert_eq!(net(Instr::StepGlobal { index: 1, up: 0 }), 0);
        assert_eq!(net(Instr::AddIntoProp(4)), -3);
        assert_eq!(net(Instr::GetLocalPropKeep { local: 1, prop: 2 }), 2);
        assert_eq!(
            net(Instr::GetVarForCallLocal {
                depth: 0,
                index: 1,
                local: 2
            }),
            3
        );
        assert_eq!(
            net(Instr::StrictEqIntLocalChecked {
                local: 1,
                number: 2
            }),
            1
        );
        assert_eq!(net(Instr::ReturnUndefined), 0);
    }
}
