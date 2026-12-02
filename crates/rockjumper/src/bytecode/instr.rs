// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The instruction set and the code a function's body compiles to.

use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::ShapeId;
use crate::heap::string::StringId;

/// An offset into an instruction stream.
pub(crate) type Pc = u32;

/// One instruction, named for what it does to the operand stack.
///
/// The tag is `u16`, free since the largest operand wants four-byte alignment, and the instruction
/// stays eight bytes (`the_tables_are_the_size_they_are_meant_to_be`).
#[derive(Clone, Copy, PartialEq, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
#[repr(u16)]
#[non_exhaustive]
pub(crate) enum Instr {
    /// Pushes `undefined`.
    PushUndefined,
    /// Pushes `null`.
    PushNull,
    /// Pushes `true`.
    PushTrue,
    /// Pushes `false`.
    PushFalse,
    /// Pushes a small integer, which is most of the numbers in a program.
    PushInt(i32),
    /// Pushes a constant from the pool, a double, a string, a bigint, a regular expression.
    PushConst(u32),
    /// Pushes the realm's native for a privileged `%Name` (`builtins::twins::INTRINSICS`).
    PushIntrinsic(u32),
    /// Pushes the empty value, which is how an uninitialized `let` binding starts.
    PushEmpty,

    /// Discards the top.
    Pop,
    /// Discards `n` values.
    PopN(u32),
    /// Duplicates the top.
    Dup,
    /// Duplicates the value one below the top, leaving `a b` as `a b a`.
    DupSecond,
    /// Exchanges the top two.
    Swap,
    /// Copies the value `n` deep to the top, without removing it.
    Peek(u32),
    /// `a b c` becomes `b c a`, which puts an assignment's value under its object and key.
    Rot3Down,

    /// Pushes a frame slot.
    GetLocal(u32),
    /// Pushes a frame slot and then `undefined`, the receiver a plain call wants.
    GetLocalForCall(u32),
    /// Pushes a frame slot, throwing a `ReferenceError` in its dead zone.
    GetLocalChecked(u32),
    /// Pops into a frame slot.
    SetLocal(u32),
    /// The same, refusing a binding that is still in its dead zone.
    SetLocalChecked(u32),
    /// Writes the top into a frame slot without popping it, for an assignment expression.
    StoreLocal(u32),
    /// Writes a `let` or `const` for the first time, which leaves the dead zone.
    InitLocal(u32),
    /// Pops into a `const`, or throws if it already holds something.
    SetLocalConst(u32),
    /// Pushes a small constant and then a frame slot, as a scanner's comparisons do.
    IntLocal {
        /// The constant, sixteen bits so the instruction stays eight bytes.
        number: i16,
        /// The frame slot.
        local: u16,
    },
    /// The same, for a slot that may still be in its dead zone.
    IntLocalChecked {
        /// The constant. See [`Instr::IntLocal`].
        number: i16,
        /// The frame slot.
        local: u16,
    },
    /// `k === local`, which [`Instr::IntLocal`] and a `StrictEq` are together.
    ///
    /// Strict equality is symmetric, so which side the constant was written on does not matter.
    StrictEqIntLocal {
        /// The constant. See [`Instr::IntLocal`].
        number: i16,
        /// The frame slot.
        local: u16,
    },
    /// A captured name, a plain call's receiver, and a first argument from a slot.
    GetVarForCallLocal {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u16,
        /// The frame slot holding the argument.
        local: u16,
    },
    /// `local === k` for a slot that may still be in its dead zone.
    StrictEqIntLocalChecked {
        /// The frame slot.
        local: u16,
        /// The constant. See [`Instr::IntLocal`].
        number: i16,
    },
    /// A small constant and then a property of a frame slot, `k`, then `local.name`.
    IntLocalProp {
        /// The constant. See [`Instr::IntLocal`].
        number: i16,
        /// The frame slot holding the object.
        local: u16,
        /// The cache line and the name, as [`Instr::GetLocalProp`] has them.
        prop: u16,
    },
    /// The same, the first argument's slot possibly in its dead zone.
    GetVarForCallLocalChecked {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u16,
        /// The frame slot holding the argument.
        local: u16,
    },
    /// Joins the top `n` values, all strings already, into one.
    ///
    /// A template literal, made once rather than one string per pair joined.
    Concat(u32),
    /// Puts a local slot back in its dead zone, as declaring a `let` does.
    ClearLocal(u32),
    /// A run of consecutive frame slots put into their dead zone at once, `let a, b, c;`.
    ClearLocals {
        /// The first slot.
        from: u16,
        /// How many, at least two.
        count: u16,
    },

    /// Pushes a variable from an enclosing scope, how many scopes out, and which slot.
    GetVar {
        /// How many scopes to walk out. Zero is the current one.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// The same, with a temporal-dead-zone check.
    GetVarChecked {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// Pushes a captured variable and then the receiver a plain call wants.
    GetVarForCall {
        /// How many scopes to walk out. Zero is the current one.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// Pushes a binding a module imports, through the address its scope slot holds.
    ///
    /// With a dead-zone check, since a cycle can run before the owner initializes it.
    GetImport {
        /// How many scopes to walk out, to the module's.
        depth: u16,
        /// The slot within the module's scope.
        index: u32,
    },
    /// Pops into a variable in an enclosing scope.
    SetVar {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// The same, refusing a binding that is still in its dead zone.
    ///
    /// `x = 1; let x;` is a `ReferenceError` and not a write, a `let` cannot be assigned to before
    /// its declaration has run, any more than it can be read.
    SetVarChecked {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// Writes the top into an enclosing scope without popping.
    StoreVar {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// Initializes a `let` or `const` in an enclosing scope.
    InitVar {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u32,
    },
    /// Reads a name by searching the running scope chain, then the global object.
    ///
    /// For a direct `eval`'s body, which cannot know its caller's slots.
    GetName(u32),
    /// Resolves a name once and pushes where it lives with what it holds.
    ///
    /// So `x += 1` inside a `with` writes where it read. The base is `Value::EMPTY` for a
    /// declarative binding.
    GetNameRef(u32),
    /// The same without reading it, for an assignment target.
    ResolveName(u32),
    /// Writes back through what [`Instr::GetNameRef`] resolved, leaving the value.
    SetNameRef(u32),
    /// The same, giving `undefined` for a name that is nowhere, which is what `typeof` needs.
    TypeOfName(u32),
    /// Assigns to a name found the same way, a sloppy global where it is nowhere.
    SetName(u32),
    /// `delete x` in code that could not resolve `x`.
    DeleteName(u32),

    /// Opens an empty `[[DisposeCapability]]` in a frame slot for a block's `using` declarations.
    NewDisposal(u32),
    /// Records the value on top as a resource of that capability, leaving it there.
    AddDisposable {
        /// The frame slot holding the capability.
        slot: u16,
        /// Whether the resource was declared with `await using`.
        waiting: u16,
    },
    /// Disposes of everything a capability holds, leaving a block normally, throwing what results.
    DisposeNormal(u32),
    /// The same leaving a block that threw, throwing it or a `SuppressedError` around it.
    DisposeThrow(u32),
    /// Makes the popped error what an asynchronous disposal starts out carrying.
    DisposeSeed(u32),
    /// One step of an asynchronous disposal, pushing what to wait for and `true`.
    ///
    /// `undefined` and `false` where nothing is left. The function waits with its own `Await`.
    DisposeStep(u32),
    /// Joins the popped error to what the disposal is carrying.
    DisposeFail(u32),
    /// Ends an asynchronous disposal, throws what it carried, if anything.
    DisposeFinish(u32),
    /// The same for one that was handed an error to carry, which it always throws.
    DisposeRethrow(u32),
    /// Refuses, in strict code, an assignment to a name that resolves nowhere.
    ///
    /// The reference is taken before the right-hand side runs, so it throws even where that side
    /// creates the name.
    CheckResolvable(u32),
    /// The write [`Instr::CheckResolvable`] took the reference for, refused if it resolved nowhere.
    SetGlobalChecked(u32),
    /// Declares a `var` from a direct `eval` in the calling function's variable environment.
    DeclareEvalVar(u32),
    /// The same for a hoisted function declaration, taking the closure off the stack.
    DeclareEvalFunction(u32),
    /// Assigns to a name in the nearest variable environment, skipping the blocks between.
    ///
    /// Annex B's block function declaration in an `eval` body.
    SetEvalVar(u32),
    /// [`Instr::GetName`] falling back to the frame's `arguments` object.
    ///
    /// What `arguments` means inside an arrow, unless an `eval` declared a `var` of the name.
    GetNameOrArguments(u32),
    /// The same as [`Instr::GetName`], leaving the receiver a call needs on top of it.
    ///
    /// `with (o) { f() }` calls `f` with `o` as its `this`, and only a name found in a `with` has a
    /// receiver at all, everything else pushes `undefined`.
    GetNameForCall(u32),
    /// Pops an object and opens a `with` scope around it.
    PushWith,
    /// Opens the scope described by `Code::scope_names[n]`. Closures made inside capture it.
    PushScope(u32),
    /// Closes the innermost scope.
    PopScope,
    /// Replaces the innermost scope with a copy.
    ///
    /// What makes `for (let i = 0; …)` give each iteration its own `i`, the loop's scope is copied
    /// at the top of every turn, so a closure made in the body captures that turn's copy.
    CopyScope,

    /// Pushes a global by name, throwing a `ReferenceError` if there is none.
    GetGlobal(u32),
    /// Pushes a global by name and then `undefined`. See [`Instr::GetLocalForCall`].
    ///
    /// A top-level function of a script is a global property, so this is how a script calls one.
    GetGlobalForCall(u32),
    /// Pushes a global by name, or `undefined` for `typeof`.
    GetGlobalOrUndefined(u32),
    /// Pops into a global. In strict mode, throws if it does not exist.
    SetGlobal(u32),
    /// Creates a global `var` where missing, refusing one the global object will not take.
    CheckGlobalVar(u32),
    /// The same for a script's top-level `let`, `const` or `class`.
    CheckGlobalLexical(u32),
    /// Records where one of those lives, so a later script or `eval` can find it.
    DeclareGlobalLexical(u32),
    /// A console's lexical declaration again in REPL mode, written into the old binding.
    InitReplLexical(u32),
    /// The same for a global function declaration, whose conditions are stricter.
    CheckGlobalFunction(u32),
    DeclareGlobalVar(u32),
    /// Creates a global function binding.
    DeclareGlobalFunction(u32),

    /// `obj.name`, where the object is on the stack. The operand names the constant.
    GetProp(u32),
    /// `this.name`, [`Instr::GetThis`] and [`Instr::GetProp`] in one.
    GetThisProp(u32),
    /// `this.name(…)`, the method and the receiver, in the order a call wants them.
    GetThisPropForCall(u32),
    /// `x.name` of a frame slot, [`Instr::GetLocal`] and [`Instr::GetProp`] in one.
    ///
    /// Operands are sixteen bits, larger ones keep the pair.
    GetLocalProp {
        /// The frame slot holding the object.
        local: u16,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// `x.name` of a captured name, [`Instr::GetVar`] and [`Instr::GetProp`] in one.
    ///
    /// Operands are sixteen bits, larger ones keep the pair.
    GetVarProp {
        /// How many scopes to walk out.
        depth: u16,
        /// The slot within that scope.
        index: u16,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// The same, leaving the object underneath, what `x.name += 1` reads through.
    GetLocalPropKeep {
        /// The frame slot holding the object.
        local: u16,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// `stack top + locals[local].name`, and the same for `-` and `*`.
    ///
    /// One byte for the frame slot, larger ones keep the pair.
    AddLocalProp {
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// `-`. See [`Instr::AddLocalProp`].
    SubLocalProp {
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `*`. See [`Instr::AddLocalProp`].
    MulLocalProp {
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `locals[a] + locals[local].name`, and the same for `-` and `*`.
    ///
    /// The fast path's misses push both operands and let `step` finish.
    AddLocalsProp {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// `-`. See [`Instr::AddLocalsProp`].
    SubLocalsProp {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `*`. See [`Instr::AddLocalsProp`].
    MulLocalsProp {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the object.
        local: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `locals[a] + locals[b]`, and the same for `-` and `*`.
    ///
    /// A miss pushes both operands and falls through to the ordinary operator.
    AddLocals {
        /// The frame slot holding the left operand.
        a: u16,
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `locals[a] + <a number literal>`, and the same for `-` and `*`.
    AddLocalNumber {
        /// The frame slot holding the left operand.
        a: u16,
        /// The constant holding the right one, which is always a number.
        number: u16,
    },
    /// `-`. See [`Instr::AddLocalNumber`].
    SubLocalNumber {
        /// The frame slot holding the left operand.
        a: u16,
        /// The constant holding the right one.
        number: u16,
    },
    /// `*`. See [`Instr::AddLocalNumber`].
    MulLocalNumber {
        /// The frame slot holding the left operand.
        a: u16,
        /// The constant holding the right one.
        number: u16,
    },
    /// `<top> + locals[b]`, and the same for `-` and `*`.
    AddLocal {
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `<top> - locals[b]`.
    SubLocal {
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `<top> * locals[b]`.
    MulLocal {
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `locals[a] - locals[b]`.
    SubLocals {
        /// The frame slot holding the left operand.
        a: u16,
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `locals[a] * locals[b]`.
    MulLocals {
        /// The frame slot holding the left operand.
        a: u16,
        /// The frame slot holding the right operand.
        b: u16,
    },
    /// `<top> + locals[a] * locals[b]`, and the same for `-`, a sum of products.
    ///
    /// A miss writes the two loads out, and `step` multiplies and then adds.
    AddMulLocals {
        /// The frame slot holding the left factor.
        a: u16,
        /// The frame slot holding the right factor.
        b: u16,
    },
    /// `-`. See [`Instr::AddMulLocals`].
    SubMulLocals {
        /// The frame slot holding the left factor.
        a: u16,
        /// The frame slot holding the right factor.
        b: u16,
    },
    /// `obj.name` for a call, leaving the method and then the object, as [`Instr::Call`] wants.
    GetPropForCall(u32),
    /// `locals[local].name` left as the method and then the receiver.
    GetLocalPropForCall {
        /// The frame slot holding the object.
        local: u16,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// The same for a global, `Math.sqrt(x)`, `JSON.parse(t)`, `Object.keys(o)`.
    GetGlobalPropForCall {
        /// The cache site for the global's own name.
        global: u16,
        /// The cache site for the property.
        prop: u16,
    },
    /// `locals[out] = locals[a] + locals[b]`, and the same for `-` and `*`.
    ///
    /// A miss falls through to the two-instruction form, see [`Instr::AddLocals`].
    AddLocalsToLocal {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the right operand.
        b: u8,
        /// The frame slot the answer goes in.
        out: u8,
    },
    /// `-`. See [`Instr::AddLocalsToLocal`].
    SubLocalsToLocal {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the right operand.
        b: u8,
        /// The frame slot the answer goes in.
        out: u8,
    },
    /// `*`. See [`Instr::AddLocalsToLocal`].
    MulLocalsToLocal {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot holding the right operand.
        b: u8,
        /// The frame slot the answer goes in.
        out: u8,
    },
    /// `locals[out] = locals[a] + <a number written in the source>`, and the same for `-`.
    ///
    /// `i = i + 1` written as an assignment rather than as `i++`. See [`Instr::AddLocalsToLocal`]
    /// for why the store is part of the instruction.
    AddLocalNumberToLocal {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot the answer goes in.
        out: u8,
        /// The constant holding the right operand, which is always a number.
        number: u16,
    },
    /// `-`. See [`Instr::AddLocalNumberToLocal`].
    SubLocalNumberToLocal {
        /// The frame slot holding the left operand.
        a: u8,
        /// The frame slot the answer goes in.
        out: u8,
        /// The constant holding the right operand.
        number: u16,
    },
    /// `locals[out] = locals[array][locals[index]]`, see [`Instr::GetLocalElem`].
    GetLocalElemToLocal {
        /// The frame slot holding the object.
        array: u8,
        /// The frame slot holding the index.
        index: u8,
        /// The frame slot the element goes in.
        out: u8,
    },
    /// `locals[out] = <top> + locals[local].name`, see [`Instr::AddLocalProp`].
    AddLocalPropToLocal {
        /// The frame slot holding the object.
        local: u8,
        /// The frame slot the answer goes in.
        out: u8,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// `-`. See [`Instr::AddLocalPropToLocal`].
    SubLocalPropToLocal {
        /// The frame slot holding the object.
        local: u8,
        /// The frame slot the answer goes in.
        out: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `*`. See [`Instr::AddLocalPropToLocal`].
    MulLocalPropToLocal {
        /// The frame slot holding the object.
        local: u8,
        /// The frame slot the answer goes in.
        out: u8,
        /// The inline cache site.
        prop: u16,
    },
    /// `locals[out] = <the value on the stack> + locals[a] * locals[b]`, and the same for `-`.
    ///
    /// The end of a dot product, `dx * dx + dy * dy + dz * dz` written to a name. See
    /// [`Instr::AddMulLocals`].
    AddMulLocalsToLocal {
        /// The frame slot holding the left factor.
        a: u8,
        /// The frame slot holding the right factor.
        b: u8,
        /// The frame slot the answer goes in.
        out: u8,
    },
    /// `-`. See [`Instr::AddMulLocalsToLocal`].
    SubMulLocalsToLocal {
        /// The frame slot holding the left factor.
        a: u8,
        /// The frame slot holding the right factor.
        b: u8,
        /// The frame slot the answer goes in.
        out: u8,
    },
    /// `locals[out] = <the two values on the stack divided>`. See [`Instr::AddLocalsToLocal`].
    DivToLocal(u32),
    /// `locals[out] = locals[local].name`.
    ///
    /// `var v = o.x`. See [`Instr::GetLocalProp`] for the read.
    GetLocalPropToLocal {
        /// The frame slot holding the object.
        local: u8,
        /// The frame slot the value goes in.
        out: u8,
        /// The inline cache site, which is also the constant naming the property.
        prop: u16,
    },
    /// Returns a frame slot, [`Instr::GetLocal`] and [`Instr::Return`] in one.
    ReturnLocal(u32),
    /// `obj[key]`, where both are on the stack.
    GetElem,
    /// `locals[a][locals[b]]`, [`Instr::GetLocal`] twice and [`Instr::GetElem`] in one.
    ///
    /// A miss falls through to the general element read.
    GetLocalElem {
        /// The frame slot holding the object.
        array: u16,
        /// The frame slot holding the index.
        index: u16,
    },
    /// `obj.name op= value` as a statement, the operator and the write in one.
    AddIntoProp(u32),
    /// `-=`. See [`Instr::AddIntoProp`].
    SubIntoProp(u32),
    /// `*=`. See [`Instr::AddIntoProp`].
    MulIntoProp(u32),
    /// `obj.name = value` as a statement, the value dropped rather than left behind.
    SetPropDrop(u32),
    /// `obj.name = value`, pops the value and the object, leaves the value.
    SetProp(u32),
    /// `obj[key] = value` as a statement. See [`Instr::SetPropDrop`].
    SetElemDrop,
    /// `obj[key] = value`.
    SetElem,
    /// `delete obj.name`.
    DeleteProp(u32),
    /// `delete obj[key]`.
    DeleteElem,
    /// Pushes a fresh `{}`.
    NewObject,
    /// Pushes a fresh ordinary object with the complete named layout described by the pool.
    NewObjectConst(u32),
    /// Writes a value to its reserved slot in the unpublished object below it.
    InitProp {
        /// The slot, which the literal's layout keeps for the field.
        slot: u16,
        /// The literal's own site, whose line covers its first fields ([`Cache::literal_mask`]).
        site: u32,
    },
    /// Pushes a fresh array with room for `n`.
    NewArray(u32),
    /// Pushes a fresh array initialized from an immutable array descriptor in the pool.
    NewArrayConst(u32),
    /// Defines an own property on the object below the value, `{a: 1}`.
    DefineProp(u32),
    /// Defines an own property whose key is on the stack, `{[k]: v}`.
    DefineComputed,
    /// Appends to the array below, for an element of an array literal.
    AppendElem,
    /// Appends `n` operands to the fresh array below them, preserving their order.
    AppendValues(u32),
    /// Spreads an iterable into the array below.
    AppendSpread,
    /// Defines a getter on the object below.
    DefineGetter(u32),
    /// Defines a setter on the object below.
    DefineSetter(u32),
    /// Defines a getter whose key is on the stack.
    DefineComputedGetter,
    /// Defines a setter whose key is on the stack.
    DefineComputedSetter,
    /// `{__proto__: x}`, which sets the prototype rather than a property.
    SetProto,
    /// `{...x}`, copies every own enumerable property onto the object below.
    ObjectSpread,

    /// Calls with `n` arguments. The stack holds the function, then `this`, then the arguments.
    Call(u32),
    /// Calls with the current function's `arguments` as the second argument.
    ///
    /// A built-in `apply` forwards the argument slots directly, other calls get the object.
    CallArguments,
    /// Calls with two arguments and then the current function's `arguments` as the third.
    ///
    /// The built-in `Reflect.apply` forwards the argument slots to its first argument with its
    /// second as the receiver, other calls get the object.
    ReflectArguments,
    /// Calls with an argument list built on the heap, for a call containing `...`.
    CallSpread,
    /// `new f(…)` with `n` arguments.
    New(u32),
    /// `new f(...args)`.
    NewSpread,
    /// `super(…)` with `n` arguments, constructing the parent and leaving the function and object.
    ///
    /// [`Instr::BindThis`] and [`Instr::InitializeInstance`] follow.
    SuperCall(u32),
    /// The same with the arguments in an array, `super(...args)`.
    SuperCallSpread,
    /// Returns the top of the stack.
    Return,
    /// Returns `undefined`.
    ReturnUndefined,

    /// `+`, which is the only operator that may concatenate.
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `**`
    Pow,
    /// `&`
    BitAnd,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `>>>`
    UShr,
    /// `x == null` and `x != null`, one tag test.
    EqNull,
    /// `!=` against `null`. See [`Instr::EqNull`].
    NeNull,
    /// `==`
    LooseEq,
    /// `!=`
    LooseNe,
    /// `===`
    StrictEq,
    /// `!==`
    StrictNe,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `in`
    In,
    /// `instanceof`
    InstanceOf,
    /// Unary `-`.
    Neg,
    /// Unary `+`, which is `ToNumber`.
    Pos,
    /// `!`
    Not,
    /// `~`
    BitNot,
    /// `typeof` an expression.
    TypeOf,
    /// `void`, which evaluates and discards.
    Void,
    /// `ToNumeric`, which `++` and `--` need before they add.
    ToNumeric,
    /// Adds one to a frame slot in place, `i++` where nothing wants the old value.
    StepLocal {
        /// The frame slot.
        slot: u16,
        /// One to add, zero to subtract.
        up: u16,
    },
    /// `i++` and `i--` where the old value is wanted, `while (n--)`.
    ///
    /// The load, `ToNumeric` (`"1"++` gives `1`), copy, step and store in one.
    PostStepLocal {
        /// The frame slot.
        slot: u16,
        /// One to add, zero to subtract.
        up: u16,
    },
    /// The same for a property of the global object, a top-level `var`.
    ///
    /// One cache site for the read and the write.
    StepGlobal {
        /// The cache site for the name, used for the read and the write alike.
        index: u16,
        /// One to add, zero to subtract.
        up: u16,
    },
    /// Adds one, on a value already made numeric.
    Inc,
    /// Subtracts one.
    Dec,
    /// `RequireObjectCoercible` on the value on top, which it leaves there.
    ///
    /// What an object pattern does before it reads anything, `function ({}) {}` called with `null`
    /// throws even though there is nothing to read.
    RequireCoercible,
    /// `ToPropertyKey`, for a computed member access whose key is an expression.
    ToPropertyKey,
    /// `ToString`, for a template substitution.
    ToStringOp,
    /// `ToObject`, for the receiver of a `with` or a `for…in`.
    ToObject,

    /// Jumps.
    Jump(Pc),
    /// Pops two, compares them, and jumps if the comparison holds.
    ///
    /// Four instructions, since a jump target fills the room beside the operator. A miss is
    /// finished the ordinary way.
    JumpIfLt(Pc),
    /// `<=`. See [`Instr::JumpIfLt`].
    JumpIfLe(Pc),
    /// `>`. See [`Instr::JumpIfLt`].
    JumpIfGt(Pc),
    /// `>=`. See [`Instr::JumpIfLt`].
    JumpIfGe(Pc),
    /// `<`, jumping when it does not hold. See [`Instr::JumpIfLt`].
    ///
    /// Its own instruction, since `!(a < b)` is not `a >= b` when either side is `NaN`.
    JumpIfNotLt(Pc),
    /// `<=`, jumping when it does not hold. See [`Instr::JumpIfNotLt`].
    JumpIfNotLe(Pc),
    /// `>`, jumping when it does not hold. See [`Instr::JumpIfNotLt`].
    JumpIfNotGt(Pc),
    /// `>=`, jumping when it does not hold. See [`Instr::JumpIfNotLt`].
    JumpIfNotGe(Pc),
    /// Pops, and jumps if it was truthy.
    JumpIfTrue(Pc),
    /// Pops, and jumps if it was falsy.
    JumpIfFalse(Pc),
    /// Jumps if the top is truthy, leaving it. Pops otherwise. `a || b`.
    JumpIfTrueElsePop(Pc),
    /// Jumps if the top is falsy, leaving it. Pops otherwise. `a && b`.
    JumpIfFalseElsePop(Pc),
    /// Pops a nullish top and goes on, else jumps leaving it, `a ?? b`.
    JumpIfNullishElsePop(Pc),
    /// Jumps if the top is `null` or `undefined`, popping it. The short circuit of `a?.b`.
    JumpIfNullish(Pc),
    /// Pops two and jumps if they are strictly equal. A `switch` case, and `if (a !== b)`.
    JumpIfStrictEq(Pc),
    /// Pops two and jumps if they are not strictly equal.
    JumpIfNotStrictEq(Pc),
    /// A `switch` of numbers, the discriminant looked up in [`Code::switches`].
    ///
    /// The comparison chain stays and answers the same, which the second tier runs
    /// ([`SwitchTable`]).
    ///
    /// [`Code::switches`]: BodyTables::switches
    Switch(u32),

    /// Throws the top of the stack.
    Throw,
    /// Enters a guarded region, by an index into the handler table.
    TryStart(u32),
    /// Leaves the innermost guarded region.
    TryEnd,
    /// Runs the innermost `finally` and then continues the pending completion.
    FinallyEnd,

    /// Replaces the top with its iterator, its `next` and a done flag.
    ///
    /// `@@iterator` is read through the line of the pool entry named, `next` through the one after.
    GetIterator(u32),
    /// The async form, falling back to wrapping a sync iterator.
    GetAsyncIterator(u32),
    /// Calls `next` and pushes the value, jumping when the iterator is done.
    IteratorNext(Pc),
    /// Calls `next` and pushes whatever it returned, unread.
    ///
    /// An async iterator's result is read only after an `Await`.
    IteratorNextRaw,
    /// Steps the iterator for an element nobody asked for, `[, a] = it`, pushing nothing.
    IteratorSkip,
    /// Reads `{value, done}` off an iterator result, jumping when done.
    ///
    /// After a `for…of`'s `IteratorNext` it is the step's continuation, where a hand-back resumes.
    IteratorStep(Pc),
    /// Closes an iterator that is being abandoned early.
    IteratorClose,
    /// Begins closing an async iterator, calls `return` and pushes what it gave back.
    ///
    /// Jumps to the offset instead, having popped the triple and pushed nothing, when there is
    /// nothing to wait for, the iterator said it was done, or it has no `return`.
    AsyncCloseBegin(Pc),
    /// The same, for an iterator being abandoned because something else threw.
    ///
    /// Whatever the close reports is dropped, here and at the end, the reason for closing outranks
    /// anything the closing can say about itself.
    AsyncCloseQuiet(Pc),
    /// Finishes closing an async iterator, what `return` gave back must have been an object.
    AsyncCloseCheck,
    /// Closes an iterator being abandoned *because* something threw, and rethrows.
    ///
    /// The stack holds the iterator triple and the thrown value on top. Whatever the close says is
    /// dropped, the reason for closing outranks anything the closing can report.
    IteratorCloseThrow,
    /// Pushes the list of names a `for…in` will walk.
    ForInStart,
    /// Takes the next name, jumping to the offset when there are none left.
    ForInNext(Pc),

    /// Makes a closure over the current scope from a body in the pool.
    Closure(u32),
    /// A direct `eval`, `eval(x)` written with that name.
    ///
    /// It inherits the caller's strict mode, once the name is checked to be the built-in.
    /// [`Instr::EVAL_STRICT`] marks strict code inside sloppy code.
    DirectEval(u32),
    /// Pushes the strings object a tagged template's tag is called with.
    ///
    /// The *same* object every time this site runs, which a program can check with `===` and which
    /// is what lets a tag use it as a cache key.
    TemplateObject(u32),
    /// Builds a fresh regular expression object from a pattern and flags in the pool.
    ///
    /// Not a constant, every evaluation of `/a/g` makes a new object, with its own `lastIndex`.
    NewRegExp(u32),
    /// Gives an anonymous function the name of the binding it is being assigned to.
    SetFunctionName(u32),
    /// Names a function from the property key under it on the stack.
    ///
    /// `1` names a getter `"get x"`, `2` a setter `"set x"`, `0` anything else.
    NameFromKey(u32),
    /// Builds a class. The details are in the pool entry.
    MakeClass(u32),
    /// Pushes the running function's own `this`, throwing before a derived `super()`.
    GetThis,
    /// Pushes the running function's own `new.target`.
    GetNewTarget,
    /// Pushes the running function's home object, what its `super` looks above.
    GetHome,
    /// Pops a home object and pushes what `super` looks at, its prototype, or `null`.
    GetSuperBase,
    /// `super.name`, pops the receiver, `this`, on top, pushed just before, and the base.
    ///
    /// The receiver is an operand rather than the frame's, because an arrow has none of its own to
    /// read, it pushes its function's, as the captured binding that is.
    GetPropSuper(u32),
    /// `super[key]`, pops the receiver, the key and the base.
    GetElemSuper,
    /// `super.name = v`, pops the receiver, the value and the base, and pushes the value.
    SetPropSuper(u32),
    /// `super[key] = v`, pops the receiver, the value, the key and the base, and pushes the value.
    SetElemSuper,
    /// Pushes the realm's global `this`, the global object or a browser's proxy.
    GetGlobalThis,
    /// Pushes a binding every function has implicitly, found by name, for a direct `eval`'s text.
    ///
    /// `this`, `new.target`, the home object or the function itself.
    GetImplicit(u32),
    /// Binds the object on top as a derived constructor's `this`, refusing a second.
    BindThis,
    /// The same for a `this` kept in a scope.
    BindThisVar {
        /// How many scopes out.
        depth: u16,
        /// The slot.
        index: u32,
    },
    /// The same for a direct `eval`'s text, found by name.
    BindThisImplicit,
    /// Defines the class fields on the object a `super()` made.
    InitializeInstance,
    /// Pushes the `arguments` object, building it on first use.
    GetArguments,
    /// The function object that is running, for a named function expression's own name.
    GetCallee,
    /// Replaces a sloppy function's `arguments` binding.
    SetArguments,
    /// The same, unless the running scope chain binds the name, for a direct `eval`.
    SetNameOrArguments(u32),
    /// Pushes an array of the arguments from an index onward, for a rest parameter.
    RestArgs(u32),
    /// Pushes the `n`th argument the caller passed, or `undefined`.
    ///
    /// For parameter lists with defaults or patterns, whose slots start in their dead zone.
    GetArg(u32),
    /// Pushes the parent a `super()` will call, taken before the arguments.
    ///
    /// The order the specification gives and a program can see.
    GetSuperConstructor,
    /// Sets up a class, leaving the constructor and its prototype.
    MakeClassPair,
    /// Records an instance member on the class pair below.
    ///
    /// `1` a private method, `2` a getter, `3` a setter, `5` a computed field's key
    /// ([`Instr::FieldKey`]).
    DefineField(u32),
    /// Makes the function on top the class's field initializer, the prototype its home.
    SetInitializer,
    /// Pushes the running function's field initializer, or `undefined` where it has none.
    GetInitializer,
    /// Pushes the key of the running function's `n`th computed field.
    FieldKey(u32),
    /// Defines a private field on the object below, learning its layout transition.
    ///
    /// A `TypeError` where it already has the field or takes no new properties.
    DefinePrivate(u32),
    /// Names the anonymous function on top after the running function, a field initializer's.
    NameLikeCallee,
    /// Notes the name inferred for the anonymous class on top, for traces.
    InferClassName(u32),
    /// Puts a static field or block aside until the class body is complete.
    ///
    /// The operand is the list's frame slot.
    DeferStatic(u32),
    /// Runs everything [`Instr::DeferStatic`] put aside, in the order it was written.
    RunStatics(u32),
    /// `eval(...args)`, a direct `eval` with gathered arguments, as [`Instr::DirectEval`].
    DirectEvalSpread(bool),
    /// Makes a fresh private name and pushes it.
    ///
    /// Fresh *per evaluation of the class*, two instances of the same class expression evaluated
    /// twice have different `#x`, and neither can reach the other's.
    NewPrivateName(u32),
    /// Reads a private member through its site's line, as a public read does.
    ///
    /// A `TypeError` where the object lacks it, since a private name claims which class made it.
    GetPrivate(u32),
    /// `this.#x`, [`Instr::GetThis`], [`Instr::GetVar`] for the name and [`Instr::GetPrivate`] in
    /// one, a public `this.x` being one instruction too.
    ///
    /// Operands are sixteen bits, larger ones keep the three.
    GetThisPrivate {
        /// How many scopes out the class's scope holding the name is.
        depth: u16,
        /// The name's slot within that scope.
        index: u16,
        /// The read's site.
        site: u16,
    },
    /// Writes a private member, which it cannot create.
    SetPrivate(u32),
    /// `#x in obj`, pops the name and the object, pushes whether it is there.
    ///
    /// The operand is the name's line, which a read of the name shares, so a layout either taught
    /// answers the check.
    HasPrivate(u32),
    /// Makes the object `n` deep the home of the function on top, without disturbing either.
    ///
    /// A class method gets its home from `DefineMethod`. An object literal's methods are defined
    /// three different ways depending on how the key was written, so they say it separately.
    SetHome(u32),
    /// Defines a method on the object below and makes it the method's home.
    ///
    /// The operand says a plain method, a getter or a setter.
    DefineMethod(u8),
    /// Collects the rest of an iterator into an array.
    IteratorRest,
    /// `{...rest}` in a pattern, the object's other own enumerable properties copied.
    ObjectRest,

    /// Suspends and yields the top of the stack.
    Yield,
    /// Suspends a `yield*`, handing out the inner result object as it is.
    ///
    /// A sync generator's `yield*` passes the inner `next`'s object on unwrapped.
    YieldResult,
    /// Acts on how the generator was resumed, throwing at the `yield` for `throw(e)`.
    ///
    /// So a `try` around the `yield` catches it.
    ResumeCheck(Pc),
    /// Stops a generator's frame once its parameters are bound, before its body runs.
    ///
    /// So `function* f([a]) {}` called as `f(null)` throws from the call.
    GeneratorStart,
    /// `yield*`.
    YieldStar,
    /// Suspends and awaits the top of the stack.
    Await,
    /// `import(specifier)`, or `import(specifier, options)`, a promise for a module's namespace.
    ImportCall {
        /// How many arguments were written, which is one or two.
        argc: u16,
        /// How far the import goes, `import.defer` or `import.source`.
        phase: rockjumper_syntax::ast::ImportPhase,
    },
    /// `import.meta`, the object a module is given to hang whatever the host offers on.
    ImportMeta,
    /// Discards a resume that arrived as a throw.
    ResumeIgnore,
    /// One turn of a `yield*`, calling the inner iterator's method.
    ///
    /// The operand names two locals, the mode and its value. Pushes the answer and a tag
    /// ([`DELEGATE_STEP`]).
    DelegateCall(u32),
    /// Reads `{value, done}` off what a `yield*`'s inner method returned, jumping when done.
    DelegateResult(Pc),
    /// Records how a `yield*` was resumed, into the two locals [`Instr::DelegateCall`] reads.
    DelegateResume(u32),

    /// `debugger`, or a statement marker where a debugger may stop.
    ///
    /// `true` for the statement itself, `false` for a marker that stops only at a breakpoint or
    /// step.
    Debugger(bool),
    /// Throws a `ReferenceError` naming a constant.
    ThrowReference(u32),
    /// Throws a `TypeError` naming a constant.
    ThrowType(u32),
    /// Does nothing. Left behind by the peephole pass rather than shifting every jump target.
    Nop,
    /// Counts a block of precise coverage (`host::coverage`).
    CountBlock(u32),
}

/// A constant in a function's pool.
///
/// Immutable primitives belong to the engine's heap and are shared by executions of this code.
/// Object-producing instructions use descriptors to create fresh objects each time.
#[derive(Debug)]
#[non_exhaustive]
pub enum Constant {
    /// A number that did not fit in [`Instr::PushInt`].
    Number(f64),
    /// A string, already internalized if it is used as a property name.
    String(StringId),
    /// A well-known symbol by its number ([`WellKnown`]).
    ///
    /// [`WellKnown`]: crate::realm::WellKnown
    Symbol(u8),
    /// An immutable bigint literal, parsed once when its code is compiled.
    BigInt(crate::heap::bigint::BigIntId),
    /// The initial contents of an array literal, boxed to keep constants small.
    Array(Box<ArrayConstant>),
    /// Unique named data properties in insertion order. The values are evaluated normally.
    Object {
        /// No indexed keys, accessors, or prototype definitions. One slot per key.
        keys: Box<[StringId]>,
    },
    /// A regular expression, the source and the flags, both as written.
    RegExp {
        /// The pattern between the slashes.
        pattern: StringId,
        /// The letters after them.
        flags: StringId,
        /// The pattern they compiled to, or [`Constant::NOT_COMPILED`].
        compiled: std::sync::atomic::AtomicU32,
    },
    /// A nested function, ready to be closed over.
    Function(crate::function::CodeId),
    /// The literal parts of a tagged template, raw and cooked.
    ///
    /// An invalid escape has no cooked value, `undefined` in the array.
    TemplateStrings(Box<TemplateConstant>),
}

/// [`Constant::Array`]'s contents.
#[derive(Debug)]
#[non_exhaustive]
pub struct ArrayConstant {
    /// Primitives and holes, never mutable objects.
    pub values: Box<[crate::value::Value]>,
    /// Room for the rest of the literal, which is evaluated normally.
    pub capacity: u32,
    /// The elements kind the values make together, worked out at compile time.
    pub kind: u8,
    /// The run the literal's arrays share, or zero since the last collection.
    ///
    /// Atomic so another thread's compile may take its address.
    pub shared: std::sync::atomic::AtomicU64,
    /// The classes the literal's arrays became, only ever widened.
    ///
    /// Read by [`ArrayConstant::made_kind`].
    pub became: std::sync::atomic::AtomicU8,
}

impl ArrayConstant {
    /// A literal's constants, its arrays sharing no run yet.
    #[must_use]
    pub fn new(values: Box<[crate::value::Value]>, capacity: u32, kind: u8) -> Self {
        Self {
            values,
            capacity,
            kind,
            shared: std::sync::atomic::AtomicU64::new(0),
            became: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// The kind the literal's arrays are made of, maybe a double run at once.
    #[must_use]
    pub(crate) fn made_kind(&self) -> u8 {
        use crate::heap::object::kind;
        let became = self.became.load(std::sync::atomic::Ordering::Relaxed);
        if crate::heap::object::raw_doubles()
            && became & kind::DOUBLE_CLASS != 0
            && became & kind::VALUE_CLASS == 0
        {
            kind::join(self.kind, kind::PACKED_DOUBLE)
        } else {
            self.kind
        }
    }
}

/// [`Constant::TemplateStrings`]'s parts.
#[derive(Debug)]
#[non_exhaustive]
pub struct TemplateConstant {
    /// The cooked values. [`StringId::NONE`] where an escape was invalid.
    pub(crate) cooked: Vec<StringId>,
    /// The raw text of each part.
    pub raw: Vec<StringId>,
}

const _: () = assert!(
    size_of::<Constant>() <= 24,
    "a constant stays three words, the size the pool was measured at"
);

impl Constant {
    /// [`Constant::RegExp`]'s `compiled` before any evaluation has asked.
    pub(crate) const NOT_COMPILED: u32 = u32::MAX;

    /// A regular expression literal's constant, not yet compiled.
    #[must_use]
    pub fn regexp(pattern: StringId, flags: StringId) -> Self {
        Self::RegExp {
            pattern,
            flags,
            compiled: std::sync::atomic::AtomicU32::new(Self::NOT_COMPILED),
        }
    }
}

/// Where a `try` sends control, and how deep the stack was when it started.
#[derive(Clone, Copy, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
#[non_exhaustive]
pub struct Handler {
    /// The first instruction of the guarded region.
    pub start: Pc,
    /// One past its last instruction.
    pub end: Pc,
    /// Where the `catch` is, or `u32::MAX`.
    pub catch: Pc,
    /// Twice the creation order, kept by every fragment, which breaks ties of equal spans, plus
    /// one where the landing throws on ([`Handler::rethrows`]).
    pub priority: u32,
    /// How deep the operand stack was on entry, so unwinding can put it back.
    pub stack_depth: u32,
    /// How many scopes were open, so unwinding can close the ones the region opened.
    pub(crate) scope_depth: u32,
}

impl Handler {
    /// The priority of the `order`th handler made, which `rethrows` or catches.
    #[must_use]
    pub(crate) fn rank(order: usize, rethrows: bool) -> u32 {
        ((order as u32) << 1) | u32::from(rethrows)
    }

    /// Whether what it lands on throws on once done (a `finally`, a disposal, an iterator's close).
    #[must_use]
    pub fn rethrows(&self) -> bool {
        self.priority & 1 != 0
    }
}

/// What one property-access site has learned, guarded by the layout.
///
/// A matching shape means a correct slot, and any change to a property changes the shape. The line
/// is per site, so `o.x + p.x` learns one layout each.
#[derive(Clone, Copy, PartialEq, Debug)]
#[non_exhaustive]
pub struct Cache {
    /// The property key the constant names, interned once.
    pub key: PropertyKey,
    /// The layout the slot was found in, or [`ShapeId::NONE`].
    pub shape: ShapeId,
    /// Where the value is in that layout.
    pub slot: u32,
    /// For a site that found its property on a prototype, the object it was on.
    ///
    /// [`ObjectId::NONE`] for an own property. For an object initializer, its intrinsic prototype.
    pub holder: ObjectId,
    /// The value of [`Engine::protos`] when a prototype hit was learned.
    ///
    /// A line that writes its own slot keeps the store's field type here.
    ///
    /// [`Engine::protos`]: crate::engine::Engine::protos
    pub generation: u32,
    /// For a site that defines a property, the layout the object has afterwards.
    pub next: ShapeId,
    /// Which value classes a write may store straight to the slot, a bit each.
    ///
    /// Another class takes the engine's way, which widens the field and learns again.
    pub store: u8,
    /// What the site has worked out about where its property lives.
    pub learned: Learned,
    /// This cache has met more than one receiver shape or kind.
    pub(crate) polymorphic: bool,
}

/// Where a property site has found its property, so far.
///
/// A computed count such as `length` is remembered too, so it is answered without a lookup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum Learned {
    /// Nothing yet. The site may still learn a slot.
    Nothing,
    /// A slot in the layout named by [`Cache::shape`].
    Slot,
    /// A definition, the object taking the layout in [`Cache::next`] and [`Cache::slot`] written.
    Definition,
    /// An assignment that adds the property, the layout before and after the write.
    ///
    /// A setter or read-only name up the chain would take the write, so [`Cache::shape`] fixes the
    /// prototype and [`Cache::generation`] everything above.
    AddProp,
    /// An array's `length`.
    ArrayLength,
    /// A string's `length`, on a primitive or on a `String` object.
    StringLength,
    /// Either count, a site that read both an array's and a string's `length`.
    Length,
    /// A getter found on a prototype, in [`Cache::slot`] of [`Cache::holder`].
    ///
    /// The receiver's layout is kept in [`Cache::next`] with [`Cache::shape`] empty, so no reader
    /// takes the getter for the value.
    Getter,
    /// An accessor of the receiver's own, as a bundled module's exports are.
    ///
    /// The getter in [`Cache::slot`], the setter after it, the layout in [`Cache::next`].
    OwnAccessor,
    /// A setter found on a prototype, as [`Learned::Getter`] for a store.
    Setter,
    /// A typed array's `length` through its built-in getter, the view's count now.
    ViewLength,
    /// The site has run on a primitive, whose properties no line names.
    Primitive,
    /// Somewhere no slot or shortcut describes, an accessor, a typed element, a proxy's trap.
    Elsewhere,
    /// A proxy's `get` trap, read off its handler, the handler's layout in [`Cache::next`].
    ///
    /// [`Cache::holder`] holds the trap the site last called.
    ProxyTrap,
    /// A complete object-literal layout, from its empty root to its final layout.
    ObjectLiteral,
    /// A script's top-level `let`, `const` or `class`, its slot in the realm's lexical scope.
    Lexical,
    /// A name read by name that resolved to the global object's own data property.
    ///
    /// Guarded by the name epoch ([`Engine::name_epoch`]), which a direct `eval`
    /// moves.
    ///
    /// [`Engine::name_epoch`]: crate::engine::Engine::name_epoch
    NameGlobal,
    /// A name read by name that resolved to a binding on the site's chain.
    NameSlot,
}

impl Cache {
    /// How many scopes out from the site's own a [`Learned::NameSlot`] line found its binding.
    #[inline]
    #[must_use]
    pub(crate) fn name_hops(&self) -> u32 {
        u32::from(self.store)
    }
}

impl Learned {
    /// Whether a site with this much learned should be asked to learn more.
    #[inline]
    #[must_use]
    pub(crate) const fn teachable(self) -> bool {
        matches!(self, Self::Nothing | Self::Slot | Self::Primitive)
    }
}

impl Code {
    /// The innermost covering handler, equal spans broken by their creation order.
    #[must_use]
    pub(crate) fn handler_at(&self, at: Pc) -> Option<&Handler> {
        self.handlers
            .iter()
            .filter(|handler| at >= handler.start && at < handler.end && handler.catch != Pc::MAX)
            .min_by_key(|handler| {
                (
                    handler.end - handler.start,
                    std::cmp::Reverse(handler.priority),
                )
            })
    }

    /// Forgets the layouts line `index` moved on from, as a line emptied of its key is.
    pub(crate) fn forget_seen(&self, index: u32) {
        if let Some(profile) = self.profile() {
            profile.seen.borrow_mut().0.remove(&index);
        }
    }

    /// How many layouts a line remembers having moved on from.
    pub const SEEN: usize = 8;

    /// Gives a line a new value, remembering the layout it held (`Code::seen`).
    pub(crate) fn relearn(&self, index: u32, fresh: Cache) {
        let Some(line) = self.caches.get(index as usize) else {
            return;
        };
        let old = line.get();
        // Slot, transition and getter lines are kept, since the site may need each again.
        let read = old.learned == Learned::Slot || old.learned == Learned::Getter;
        let store = old.learned == Learned::Definition || old.learned == Learned::AddProp;
        if (read || store)
            && old.receiver().is_some()
            && old.receiver() != fresh.receiver()
            && let Some(profile) = self.profile()
            && (store || profile.reads)
        {
            Self::remember_seen(profile, index, old);
        }
        line.set(fresh);
    }

    /// In [`Code::arithmetic`], a number that is not an int32 was met.
    pub(crate) const SAW_DOUBLE: u8 = 1;
    /// In [`Code::arithmetic`], an operand was not a number at all, a string added, almost always.
    pub(crate) const SAW_OTHER: u8 = 2;
    /// In [`Code::arithmetic`], an element read was answered by a typed array's view.
    pub(crate) const SAW_TYPED: u8 = 4;
    /// In [`Code::arithmetic`], a numeric operand was `undefined`, `null` or a boolean.
    ///
    /// A number bet converts these in place.
    pub(crate) const SAW_ODDBALL: u8 = 4;
    /// In [`Code::arithmetic`], an element read was answered by neither a dense run nor a view.
    pub(crate) const SAW_EXOTIC: u8 = 8;
    /// In [`Code::arithmetic`], a numeric operand was neither a number, an oddball nor a string.
    pub(crate) const SAW_NON_STRING: u8 = 8;
    /// In [`Code::arithmetic`], a numeric operand was an object or symbol, not only a bigint.
    pub(crate) const SAW_NOT_BIGINT: u8 = 64;
    /// In [`Code::arithmetic`], at the same sites, the left operand was a string.
    pub(crate) const SAW_TEXT_LEFT: u8 = 16;
    /// The same for the right operand, on [`Code::SAW_HOLE`]'s bit.
    pub(crate) const SAW_TEXT_RIGHT: u8 = 32;
    /// In [`Code::arithmetic`], an equality compared two objects or nullish values.
    pub(crate) const SAW_REFERENCE: u8 = 16;
    /// In [`Code::arithmetic`], a loose equality compared two symbols.
    pub(crate) const SAW_SYMBOLS: u8 = 8;
    /// In [`Code::arithmetic`], a loose equality met another pair.
    pub(crate) const SAW_NOT_TEXT: u8 = 4;
    /// In [`Code::arithmetic`], a loose equality met a pair it converts or that is neither strings
    /// nor references, which a string beside `null` or `undefined` is not.
    pub(crate) const SAW_COERCED: u8 = 32;
    /// In [`Code::arithmetic`], an element read was answered by a string's unit.
    pub(crate) const SAW_STRING: u8 = 16;
    /// In [`Code::arithmetic`], an element write filled a hole inside an array's dense run.
    pub(crate) const SAW_HOLE: u8 = 32;
    /// In [`Code::arithmetic`], an element write appended to a dense run.
    pub(crate) const SAW_APPEND: u8 = 64;
    /// In [`Code::arithmetic`], an element read met a literal's shared run.
    pub(crate) const SAW_SHARED: u8 = 64;
    /// In [`Code::arithmetic`], a strict equality's left side was compared by content.
    pub(crate) const SAW_LEFT_VALUE: u8 = 4;
    /// The same for the right side, on [`Code::SAW_EXOTIC`]'s bit.
    pub(crate) const SAW_RIGHT_VALUE: u8 = 8;
    /// In [`Code::arithmetic`], a strict equality's left side was not comparable by its bits.
    pub(crate) const SAW_LEFT_LOOSE: u8 = 16;
    /// The same for the right side, on [`Code::SAW_HOLE`]'s bit.
    pub(crate) const SAW_RIGHT_LOOSE: u8 = 32;
    /// In [`Code::arithmetic`], a `for…of` stepped an intact array iterator.
    pub(crate) const SAW_ARRAY_STEP: u8 = 4;
    /// The same for any other step, on [`Code::SAW_EXOTIC`]'s bit.
    pub(crate) const SAW_OTHER_STEP: u8 = 8;
    /// In [`Code::arithmetic`], a call met a bound array iterator `next` without arguments.
    pub(crate) const SAW_BOUND_NEXT: u8 = 1;
    /// The same for a generator stepped by its own `next`, on [`Code::SAW_STRING`]'s bit.
    pub(crate) const SAW_GENERATOR_STEP: u8 = 16;
    /// The same for a map's iterator stepped by its realm's own `next`.
    pub(crate) const SAW_MAP_STEP: u8 = 32;
    /// The same for a set's, on [`Code::SAW_APPEND`]'s bit.
    pub(crate) const SAW_SET_STEP: u8 = 64;
    /// What a map's or set's step handed out, keys, values or entries.
    pub(crate) const SAW_KEYS: u8 = 1;
    pub(crate) const SAW_VALUES: u8 = 2;
    pub(crate) const SAW_ENTRIES: u8 = 128;

    /// In [`Code::arithmetic`], an addition joined two strings.
    pub(crate) const SAW_JOIN: u8 = 4;
    /// The same, an operand was not a number and the pair no string join.
    pub(crate) const SAW_MIXED: u8 = 8;
    /// In [`Code::arithmetic`], an addition joined a string with a number on its right.
    pub(crate) const SAW_STRING_LEFT: u8 = 16;
    /// The same, a number with a string on its right, `i + "px"`, on [`Code::SAW_HOLE`]'s bit.
    pub(crate) const SAW_STRING_RIGHT: u8 = 32;
    /// In [`Code::arithmetic`], a mixed addition met an object, symbol, bigint or string.
    pub(crate) const SAW_MIXED_VALUE: u8 = 128;

    /// Which sides of a strict equality were compared by content.
    ///
    /// And whether every operand was a number and every number an integer.
    #[inline(always)]
    pub(crate) fn note_strict_before(
        &self,
        next: *const Instr,
        left: crate::value::Value,
        right: crate::value::Value,
        strings: &crate::heap::string::Strings,
    ) {
        self.note_before(next, crate::observations::strict(left, right, strings));
    }

    /// What `Code::fill_layouts` holds for a site that has filled holes of arrays of two layouts.
    pub(crate) const MIXED_LAYOUTS: u32 = u32::MAX;

    /// Notes the layout of an array the previous instruction filled a hole of.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_fill_layout_before(&self, next: *const Instr, layout: u32) {
        // SAFETY: as `note_before`.
        let pc = unsafe { next.offset_from(self.instrs.as_ptr()) } as u32 - 1;
        let Some(profile) = self.profile() else {
            return;
        };
        let table = profile.fill_layouts.get_or_init(|| {
            (0..self.instrs.len())
                .map(|_| std::cell::Cell::new(0))
                .collect()
        });
        let Some(held) = table.get(pc as usize) else {
            return;
        };
        match held.get() {
            0 => held.set(layout.wrapping_add(1)),
            was if was == layout.wrapping_add(1) => {}
            _ => held.set(Self::MIXED_LAYOUTS),
        }
    }

    /// Whether the arithmetic at `pc` has seen `what`.
    #[inline]
    #[must_use]
    pub fn saw(&self, pc: u32, what: u8) -> bool {
        Feedback::saw(self, pc, what)
    }

    /// Where a view site's element kind is kept, `kind + 1`, or [`Code::MIXED_KINDS`].
    pub(crate) const KIND_SHIFT: u32 = 7;
    pub(crate) const MIXED_KINDS: u16 = 0xf;

    /// The one element kind the typed arrays at `pc` have had.
    #[must_use]
    pub(crate) fn kind_at(&self, pc: u32) -> Option<u8> {
        Feedback::kind_at(self, pc)
    }

    /// Notes the element kind a typed array at the previous instruction had.
    #[cold]
    #[inline(never)]
    pub(crate) fn note_kind_before(&self, next: *const Instr, kind: u8) {
        // SAFETY: as `note_before`.
        let pc = unsafe { next.offset_from(self.instrs.as_ptr()) } as u32 - 1;
        let seen = self.arithmetic.get_or_init(|| {
            (0..self.instrs.len())
                .map(|_| std::cell::Cell::new(0))
                .collect()
        });
        let Some(held) = seen.get(pc as usize) else {
            return;
        };
        let was = held.get() >> Self::KIND_SHIFT & 0xf;
        let now = match was {
            0 => u16::from(kind) + 1,
            same if same == u16::from(kind) + 1 => same,
            _ => Self::MIXED_KINDS,
        };
        held.set(
            held.get() & !(0xf << Self::KIND_SHIFT)
                | now << Self::KIND_SHIFT
                | u16::from(Self::SAW_TYPED),
        );
    }

    /// Records that the arithmetic at `pc` has seen `what`.
    #[cold]
    #[inline(never)]
    pub fn note(&self, pc: u32, what: u8) {
        if what == 0 {
            return;
        }
        let seen = self.arithmetic_cells();
        if let Some(held) = seen.get(pc as usize) {
            held.set(held.get() | u16::from(what));
        }
    }

    /// The current instance's arithmetic cells, each realm's copy its own.
    pub(crate) fn arithmetic_cells(&self) -> &[std::cell::Cell<u16>] {
        self.arithmetic.get_or_init(|| {
            (0..self.instrs.len())
                .map(|_| std::cell::Cell::new(0))
                .collect()
        })
    }

    /// [`Code::forget_callees`] where a minor collection needs it.
    ///
    /// Answers whether a minor collection still has a callee of this body's to answer for.
    pub(crate) fn has_young_callees(&self) -> bool {
        self.profile()
            .is_some_and(|profile| profile.callees_since.get().0 != 0)
    }

    pub(crate) fn forget_young_callees(
        &self,
        alive: impl FnMut(u32) -> bool,
        body_of: impl FnMut(u32) -> Option<u32>,
        epoch: u8,
    ) {
        let Some(profile) = self.profile() else {
            return;
        };
        let (left, seen) = profile.callees_since.get();
        if left > 0 {
            self.forget_callees(alive, body_of);
            profile
                .callees_since
                .set((if seen == epoch { left } else { left - 1 }, epoch));
        }
    }

    /// Clears the weak call identities before the sweep can hand a dead callee's id on.
    ///
    /// Keeps, where `body_of` names one, the body the dead callee ran ([`Code::dead_callee_body`]).
    pub(crate) fn forget_callees(
        &self,
        mut alive: impl FnMut(u32) -> bool,
        mut body_of: impl FnMut(u32) -> Option<u32>,
    ) {
        // The call sites are made with the profile, a body without one has noted no callee.
        let Some(profile) = self.profile() else {
            return;
        };
        profile
            .callees_since
            .set((0, profile.callees_since.get().1));
        for cell in self.calls.iter() {
            let site = cell.get();
            if site.function < Self::CALL_MANY && !alive(site.function) {
                if let Some(body) = body_of(site.function) {
                    profile
                        .dead_bodies
                        .borrow_mut()
                        .get_or_insert_default()
                        .insert(site.pc, body);
                }
                cell.set(CallSite {
                    function: u32::MAX,
                    sure: 0,
                    ..site
                });
            }
        }
        if let Some(sites) = profile.called.borrow_mut().0.as_mut() {
            sites.retain(|_, held| {
                held.retain(|id| *id == Self::CALL_MANY || alive(*id));
                !held.is_empty()
            });
        }
        let (_, function) = profile.remembered.get();
        if function < Self::CALL_MANY && !alive(function) {
            profile.remembered.set((u32::MAX, u32::MAX));
        }
    }

    /// Notes an arithmetic site that met a non-integer number.
    #[inline(always)]
    pub(crate) fn note_double_before(&self, next: *const Instr) {
        self.note_before(next, Self::SAW_DOUBLE);
    }

    /// Where an element site's dense run classes are kept.
    pub(crate) const DENSE_SHIFT: u32 = 11;

    /// The element classes the site at `pc` has met, as a set.
    ///
    /// Zero where it met none.
    #[must_use]
    pub(crate) fn dense_kind_at(&self, pc: u32) -> u8 {
        Feedback::dense_kind_at(self, pc)
    }

    /// Notes the elements kind the previous element site met.
    #[inline(always)]
    pub(crate) fn note_dense_before(&self, next: *const Instr, kind: u8) {
        // SAFETY: as `note_before`.
        let pc = unsafe { next.offset_from(self.instrs.as_ptr()) } as u32 - 1;
        let was = self.dense_kind_at(pc);
        let now = was | crate::heap::object::kind::classes(kind);
        if now != was {
            self.note_dense(pc, now);
        }
    }

    /// Widens the classes the instruction at `pc` met, after a twin's lost bet.
    pub(crate) fn note_dense_at(&self, pc: u32, classes: u8) {
        let was = self.dense_kind_at(pc);
        if was | classes != was {
            self.note_dense(pc, was | classes);
        }
    }

    /// The most room a site asks for its next array ([`Code::room_at`]).
    pub(crate) const ROOM_MOST: usize = 16;
    /// Where an array-making site keeps that room.
    pub(super) const ROOM_MASK: u16 = 0x1f;
    /// Beside the room, the array before the last was as long as the last.
    pub(super) const ROOM_SURE: u16 = 0x20;

    /// How long the site's arrays came to be, where the last two agreed.
    ///
    /// At most [`Code::ROOM_MOST`]. Zero where they differ.
    #[must_use]
    pub(crate) fn room_at(&self, pc: u32) -> usize {
        Feedback::room_at(self, pc)
    }

    /// Notes that the array the site at `pc` made last is `length` long now.
    pub(crate) fn note_room_at(&self, pc: u32, length: usize) {
        let now = length.min(Self::ROOM_MOST) as u16;
        let was =
            Feedback::arithmetic_word(self, pc).unwrap_or(0) & (Self::ROOM_MASK | Self::ROOM_SURE);
        let next = if was & Self::ROOM_MASK == now {
            now | Self::ROOM_SURE
        } else {
            now
        };
        if next == was {
            return;
        }
        let seen = self.arithmetic.get_or_init(|| {
            (0..self.instrs.len())
                .map(|_| std::cell::Cell::new(0))
                .collect()
        });
        if let Some(held) = seen.get(pc as usize) {
            held.set(held.get() & !(Self::ROOM_MASK | Self::ROOM_SURE) | next);
        }
    }

    /// The same, out of line, the site's kind widened to `now`.
    #[cold]
    #[inline(never)]
    pub(super) fn note_dense(&self, pc: u32, now: u8) {
        let seen = self.arithmetic.get_or_init(|| {
            (0..self.instrs.len())
                .map(|_| std::cell::Cell::new(0))
                .collect()
        });
        if let Some(held) = seen.get(pc as usize) {
            held.set(
                held.get() & !(0x1f << Self::DENSE_SHIFT) | u16::from(now) << Self::DENSE_SHIFT,
            );
        }
    }

    /// Notes `what` at the instruction before `next`, the dispatch loop's position.
    #[inline(always)]
    pub(crate) fn note_before(&self, next: *const Instr, what: u8) {
        // SAFETY: `next` is one past an instruction of this body (`Code::holds`), so both are in or
        // one past the same allocation.
        let pc = unsafe { next.offset_from(self.instrs.as_ptr()) } as u32 - 1;
        let held = self
            .arithmetic
            .get()
            .and_then(|seen| seen.get(pc as usize))
            .map_or(0, std::cell::Cell::get);
        if held & u16::from(what) != u16::from(what) {
            self.note(pc, what);
        }
    }

    /// The fewest and most call sites the interpreter's table remembers at once.
    ///
    /// Sized to the body's calls in [`Code::fit_call_sites`].
    pub(crate) const CALL_SITES_LEAST: usize = 8;
    pub(crate) const CALL_SITES_MOST: usize = 512;
    /// The callee a site remembers once it has called two functions ([`Code::note_call`]).
    pub(crate) const CALL_MANY: u32 = u32::MAX - 1;
    /// How sure of its callee a site must be before the second tier bets.
    pub(crate) const CALL_SURE: u32 = 4;
    /// How many callees a site remembers.
    pub(crate) const CALLEES: usize = 4;
    /// A cap on the sites the table keeps.
    pub(super) const CALLED_SITES: usize = 32;

    /// Where a pc's entry is. A power of two, so the mask is the size.
    #[inline]
    #[must_use]
    pub(super) fn call_slot(&self, pc: u32) -> usize {
        pc as usize & (self.calls.len().max(1) - 1)
    }

    /// The function the call at `pc` has called every time so far.
    #[cfg(test)]
    #[cfg_attr(
        miri,
        expect(
            dead_code,
            reason = "read only where code is compiled, which Miri leaves out"
        )
    )]
    pub(crate) fn only_callee(&self, pc: u32) -> Option<u32> {
        Feedback::only_callee(self, pc)
    }

    /// How many calls the site at `pc` recorded.
    ///
    /// `None` where the table holds another site in its entry.
    #[must_use]
    pub fn call_count(&self, pc: u32) -> Option<u32> {
        Feedback::call_count(self, pc)
    }

    /// Notes that `count` more functions of this body have been made.
    #[inline]
    pub(crate) fn note_closures(&self, count: usize) {
        self.closures.set(
            self.closures
                .get()
                .saturating_add(count.min(2) as u8)
                .min(2),
        );
    }

    /// Records that the call at `pc` called `function`.
    ///
    /// A dominant callee is kept by a confidence count, so a mostly-one site is inlined for most
    /// calls. Answers whether a minor collection has a new callee to answer for.
    #[inline(always)]
    #[must_use = "a body that noted a fresh callee is named to the engine"]
    pub(crate) fn note_call(&self, pc: u32, function: u32) -> bool {
        if let Some(cell) = self.calls.get(self.call_slot(pc)) {
            let site = cell.get();
            if site.pc == pc && site.function == function {
                cell.set(CallSite {
                    sure: site.sure.saturating_add(1),
                    count: site.count.saturating_add(1),
                    ..site
                });
                return false;
            }
        }
        self.note_call_changed(pc, function)
    }

    /// [`Code::note_call`] for a site that holds another callee or none.
    #[cold]
    #[inline(never)]
    pub(super) fn note_call_changed(&self, pc: u32, function: u32) -> bool {
        // Made with the call sites, a body without them notes nothing.
        let Some(profile) = self.profile() else {
            return false;
        };
        let quiet = profile.callees_since.get().0 == 0;
        self.note_call_site(profile, pc, function);
        quiet && profile.callees_since.get().0 != 0
    }

    #[inline]
    pub(super) fn note_call_site(&self, profile: &Profile, pc: u32, function: u32) {
        let Some(cell) = self.calls.get(self.call_slot(pc)) else {
            return;
        };
        let site = cell.get();
        if site.pc != pc || site.function == u32::MAX {
            cell.set(CallSite {
                pc,
                function,
                sure: 1,
                count: 1,
            });
            profile
                .callees_since
                .set((CALLEES_FRESH, profile.callees_since.get().1));
            return;
        }
        let count = site.count.saturating_add(1);
        if site.function == function {
            cell.set(CallSite {
                sure: site.sure.saturating_add(1),
                count,
                ..site
            });
        } else if site.sure > 0 {
            // A met callee is remembered the first time, not only once it takes the slot.
            Self::remember_once(profile, pc, function);
            cell.set(CallSite {
                sure: site.sure - 1,
                count,
                ..site
            });
        } else {
            Self::remember_callee(profile, pc, site.function);
            Self::remember_once(profile, pc, function);
            cell.set(CallSite {
                pc,
                function,
                sure: 1,
                count,
            });
            profile
                .callees_since
                .set((CALLEES_FRESH, profile.callees_since.get().1));
        }
    }

    /// [`Code::remember_callee`], unless it was the last pair remembered.
    pub(super) fn remember_once(profile: &Profile, pc: u32, function: u32) {
        if profile.remembered.get() != (pc, function) {
            Self::remember_callee(profile, pc, function);
            profile.remembered.set((pc, function));
        }
    }

    /// Every callee the site at `pc` is known to have called, newest last.
    #[must_use]
    pub(crate) fn callees_at(&self, pc: u32) -> Vec<u32> {
        Feedback::callees_at(self, pc)
    }

    /// The body the site last called a now dead closure of, a hint only.
    #[must_use]
    pub(crate) fn dead_callee_body(&self, pc: u32) -> Option<crate::function::CodeId> {
        Feedback::dead_callee_body(self, pc).map(crate::function::CodeId::from_raw)
    }

    /// Whether [`Code::callees_at`] names every function the site at `pc` called.
    #[must_use]
    pub(crate) fn callees_complete(&self, pc: u32) -> bool {
        Feedback::callees_complete(self, pc)
    }

    /// Remembers a callee for [`Code::callees_at`], or that the site met more.
    pub(super) fn remember_callee(profile: &Profile, pc: u32, function: u32) {
        if function == u32::MAX || function == Self::CALL_MANY {
            return;
        }
        profile
            .callees_since
            .set((CALLEES_FRESH, profile.callees_since.get().1));
        let mut called = profile.called.borrow_mut();
        let full = called.sites() >= Self::CALLED_SITES;
        let held = match called.0.get_or_insert_default().entry(pc) {
            std::collections::hash_map::Entry::Occupied(held) => held.into_mut(),
            std::collections::hash_map::Entry::Vacant(_) if full => return,
            std::collections::hash_map::Entry::Vacant(site) => {
                site.insert(smallvec::SmallVec::new())
            }
        };
        if held
            .iter()
            .any(|&kept| kept == function || kept == Self::CALL_MANY)
        {
            return;
        }
        held.push(if held.len() >= Self::CALLEES {
            Self::CALL_MANY
        } else {
            function
        });
    }

    /// Sizes the table to the body's own calls, once its instructions are final.
    pub(crate) fn fit_call_sites(&mut self) {
        let calls = self
            .instrs
            .iter()
            .filter(|instr| Self::is_call(**instr))
            .count();
        // At least eight entries, so a call `is_call` misses still keeps feedback, and otherwise
        // the smallest size at which no two sites share an entry, up to sixteen times their count.
        let sites: Vec<usize> = self
            .instrs
            .iter()
            .enumerate()
            .filter(|(_, instr)| Self::is_call(**instr))
            .map(|(at, _)| at)
            .collect();
        let least = calls
            .next_power_of_two()
            .clamp(Self::CALL_SITES_LEAST, Self::CALL_SITES_MOST);
        let most = (least * 16).min(Self::CALL_SITES_MOST);
        let apart = |size: usize| {
            let mut taken = vec![false; size];
            sites
                .iter()
                .all(|&at| !std::mem::replace(&mut taken[at & (size - 1)], true))
        };
        let wanted = std::iter::successors(Some(least), |&size| (size < most).then_some(size * 2))
            .find(|&size| apart(size))
            .unwrap_or(most);
        self.call_table =
            u16::try_from(wanted).expect("a call table is at most `CALL_SITES_MOST` entries");
    }

    /// The entries [`Code::calls`] is made with.
    #[cfg(test)]
    pub(crate) fn call_table(&self) -> u16 {
        self.call_table
    }

    /// How many entries a body takes to get its feedback.
    pub(crate) const FEED_AT: u32 = 8;

    /// Makes the body's feedback, a line per constant and [`Code::call_table`] call sites.
    ///
    /// A property line names its key from the start. `compiling` keeps what read lines move on
    /// from.
    pub(crate) fn feed(&self, strings: &crate::heap::string::Strings, compiling: bool) {
        let profile = self.profile.get_or_init(|| {
            Box::new(Profile {
                reads: compiling,
                keyed: self.keyed_sites(),
                ..Profile::default()
            })
        });
        let sites = profile.keyed.iter().filter(|line| line.get() != 0).count();
        self.caches.make(|| {
            self.constants
                .iter()
                .map(|constant| match *constant {
                    Constant::String(id) if strings.is_name(id) => {
                        Cache::named(PropertyKey::Name(id))
                    }
                    _ => Cache::EMPTY,
                })
                .chain(std::iter::repeat_n(Cache::EMPTY, sites))
                .map(std::cell::Cell::new)
                .collect()
        });
        self.calls.make(|| {
            (0..self.call_table)
                .map(|_| std::cell::Cell::new(CallSite::NONE))
                .collect()
        });
    }

    /// Whether an instruction reads or writes a computed member, which a key line may describe.
    #[must_use]
    pub(crate) const fn is_keyed(instr: Instr) -> bool {
        matches!(
            instr,
            Instr::GetElem
                | Instr::GetLocalElem { .. }
                | Instr::GetLocalElemToLocal { .. }
                | Instr::SetElem
                | Instr::SetElemDrop
        )
    }

    /// Each instruction's keyed site as one more than its cache line, 0 for one that has none.
    ///
    /// The lines of the sites follow the constants' in order. A body whose lines would pass what a
    /// `u16` holds has no keyed sites.
    fn keyed_sites(&self) -> Box<[std::cell::Cell<u16>]> {
        let sites = self
            .instrs
            .iter()
            .copied()
            .filter(|&instr| Self::is_keyed(instr))
            .count();
        if sites == 0 || self.constants.len() + sites >= usize::from(u16::MAX) {
            return Box::default();
        }
        let mut next = self.constants.len() as u16;
        self.instrs
            .iter()
            .map(|&instr| {
                if Self::is_keyed(instr) {
                    next += 1;
                    std::cell::Cell::new(next)
                } else {
                    std::cell::Cell::new(0)
                }
            })
            .collect()
    }

    /// Takes the instruction at `at` out of the keyed sites, as one that served two keys is.
    pub(crate) fn forget_keyed_site(&self, at: u32) {
        if let Some(line) = self
            .profile()
            .and_then(|profile| profile.keyed.get(at as usize))
        {
            line.set(0);
        }
    }

    /// The cache line of the keyed site whose instruction ends just before `next`.
    ///
    /// `None` where the body has no lines yet or the instruction is none of the sites.
    #[inline(always)]
    #[must_use]
    pub(crate) fn keyed_line_before(&self, next: *const Instr) -> Option<usize> {
        // SAFETY: `next` is one past an instruction of this body (`Code::holds`), so both are in or
        // one past the same allocation.
        let at = unsafe { next.offset_from(self.instrs.as_ptr()) } as usize - 1;
        let line = self.profile()?.keyed.get(at)?.get();
        (line != 0).then(|| usize::from(line) - 1)
    }

    /// The same for the instruction at `at`.
    #[inline]
    #[must_use]
    pub(crate) fn keyed_line_at(&self, at: u32) -> Option<usize> {
        let line = self.profile()?.keyed.get(at as usize)?.get();
        (line != 0).then(|| usize::from(line) - 1)
    }

    /// Whether an instruction can reach [`Code::note_call`], anything that calls a function.
    pub(crate) fn is_call(instr: Instr) -> bool {
        matches!(
            instr,
            Instr::Call(_)
                | Instr::New(_)
                | Instr::CallSpread
                | Instr::NewSpread
                | Instr::CallArguments
                | Instr::ReflectArguments
                | Instr::IteratorNext(_)
        )
    }

    /// The layout a site found its name absent from, kept with the line's old layouts.
    ///
    /// So a compilation answers `undefined` for it ([`Cache::absence`]).
    pub(crate) fn note_elsewhere(&self, index: u32, shape: ShapeId) {
        let Some(profile) = self.profile() else {
            return;
        };
        if profile
            .seen
            .borrow()
            .at(index)
            .iter()
            .any(|held| held.learned == Learned::Elsewhere)
        {
            return;
        }
        Self::remember_seen(
            profile,
            index,
            Cache {
                shape,
                learned: Learned::Elsewhere,
                ..Cache::EMPTY
            },
        );
    }

    /// A proxy's trap met at a site whose line learned something else, kept once.
    pub(crate) fn note_proxy_trap(&self, index: u32, trap: Cache) {
        let Some(profile) = self.profile() else {
            return;
        };
        let mut seen = profile.seen.borrow_mut();
        let kept = seen.0.get_mut(&index).and_then(|held| {
            held.iter_mut()
                .find(|held| held.learned == Learned::ProxyTrap)
        });
        match kept {
            Some(kept) if kept.holder == trap.holder => {
                if kept.next != trap.next || kept.slot != trap.slot {
                    *kept = trap;
                    profile
                        .feedback_changes
                        .set(profile.feedback_changes.get().wrapping_add(1));
                }
            }
            Some(_) => {
                drop(seen);
                self.note_elsewhere(index, ShapeId::NONE);
            }
            None => {
                drop(seen);
                Self::remember_seen(profile, index, trap);
            }
        }
    }

    pub(crate) fn note_absent(
        &self,
        index: u32,
        shape: ShapeId,
        key: PropertyKey,
        generation: u32,
    ) {
        let Some(profile) = self.profile() else {
            return;
        };
        let mut seen = profile.seen.borrow_mut();
        let held = seen
            .0
            .get_mut(&index)
            .and_then(|held| held.iter_mut().find(|held| held.shape == shape));
        if let Some(held) = held {
            // Found absent again since a prototype moved, which the compiler asks the generation.
            if held.is_absence() && held.generation != generation {
                held.generation = generation;
                profile
                    .feedback_changes
                    .set(profile.feedback_changes.get().wrapping_add(1));
            }
            return;
        }
        drop(seen);
        Self::remember_seen(profile, index, Cache::absence(shape, key, generation));
    }

    /// Whether the record beside line `index` knows the layout `shape` as it stands.
    ///
    /// A layout the line moved on from, or one found without the name under these prototypes.
    pub(crate) fn knows_beside(&self, index: u32, shape: ShapeId, generation: u32) -> bool {
        self.profile().is_some_and(|profile| {
            profile.seen.borrow().at(index).iter().any(|held| {
                held.receiver() == shape && !(held.is_absence() && held.generation != generation)
            })
        })
    }

    /// An addition the shared table made at a site, kept for the compiler (`Code::seen`).
    pub(crate) fn note_addition(&self, index: u32, addition: Cache) {
        if let Some(profile) = self.profile() {
            Self::remember_seen(profile, index, addition);
        }
    }

    pub(super) fn remember_seen(profile: &Profile, index: u32, old: Cache) {
        if profile.seen.borrow_mut().remember(index, old) {
            profile
                .feedback_changes
                .set(profile.feedback_changes.get().wrapping_add(1));
        }
    }

    /// What the body's runs taught beyond its lines ([`Profile`]), once it has its feedback.
    #[inline]
    #[must_use]
    pub fn profile(&self) -> Option<&Profile> {
        self.profile.get().map(|held| &**held)
    }

    /// How many times a line of the body met a new layout ([`Profile::feedback_changes`]).
    #[must_use]
    pub(crate) fn feedback_changes(&self) -> u32 {
        self.profile()
            .map_or(0, |profile| profile.feedback_changes.get())
    }
}

/// The bit a table step of `kind` is noted with.
#[must_use]
pub(crate) const fn saw_kind(kind: crate::heap::ordered::IterKind) -> u8 {
    match kind {
        crate::heap::ordered::IterKind::Key => Code::SAW_KEYS,
        crate::heap::ordered::IterKind::Value => Code::SAW_VALUES,
        crate::heap::ordered::IterKind::Entry => Code::SAW_ENTRIES,
    }
}

/// The callees each call site met past its entry's ([`Code::callees_at`]), by site.
///
/// At most [`Code::CALLEES`], then [`Code::CALL_MANY`]. Made at the first site that moves on.
#[derive(Default, Debug)]
pub struct Called(
    pub(super) Option<Box<rustc_hash::FxHashMap<u32, smallvec::SmallVec<[u32; Code::CALLEES + 1]>>>>,
);

impl Called {
    /// What the site at `pc` has met, oldest first.
    #[must_use]
    pub fn at(&self, pc: u32) -> &[u32] {
        self.0
            .as_ref()
            .and_then(|sites| sites.get(&pc))
            .map_or(&[], |held| held.as_slice())
    }

    /// How many sites it has something for.
    pub(super) fn sites(&self) -> usize {
        self.0.as_ref().map_or(0, |sites| sites.len())
    }

    /// How many bytes it holds.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.0.as_ref().map_or(0, |sites| {
            size_of_val(&**sites)
                + sites.capacity()
                    * (size_of::<u32>() + size_of::<smallvec::SmallVec<[u32; Code::CALLEES + 1]>>())
        })
    }
}

/// What each line has held and moved on from, by line, at most [`Code::SEEN`].
#[derive(Default, Debug)]
pub struct Seen(pub(super) rustc_hash::FxHashMap<u32, smallvec::SmallVec<[Cache; 2]>>);

impl Seen {
    /// What line `index` moved on from, oldest first.
    #[must_use]
    pub fn at(&self, index: u32) -> &[Cache] {
        self.0.get(&index).map_or(&[], |held| held.as_slice())
    }

    /// Remembers a layout line `index` moved on from, answering whether it did.
    pub(super) fn remember(&mut self, index: u32, old: Cache) -> bool {
        let held = self.0.entry(index).or_default();
        if held.len() >= Code::SEEN || held.iter().any(|kept| kept.receiver() == old.receiver()) {
            return false;
        }
        held.push(old);
        true
    }

    /// Keeps what `keep` accepts, forgetting a line left with nothing.
    pub fn retain(&mut self, mut keep: impl FnMut(&Cache) -> bool) {
        self.0.retain(|_, held| {
            held.retain(|entry| keep(entry));
            !held.is_empty()
        });
    }

    /// Whether no line has moved on from anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Bytes held, for the memory report.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.0.capacity() * (size_of::<u32>() + size_of::<smallvec::SmallVec<[Cache; 2]>>())
            + self
                .0
                .values()
                .filter(|held| held.spilled())
                .map(|held| held.capacity() * size_of::<Cache>())
                .sum::<usize>()
    }
}

impl Cache {
    /// How many of an object literal's fields its line covers ([`Cache::literal_mask`]).
    pub(crate) const LITERAL_FIELDS: u32 = 8;

    /// What an object literal's line lets its field at `slot` take straight.
    ///
    /// A mask of [`Fit::classes`], never more than the field holds.
    ///
    /// [`Fit::classes`]: crate::heap::shape::Fit::classes
    #[inline(always)]
    #[must_use]
    pub(crate) const fn literal_mask(self, slot: u32) -> u8 {
        let masks = self.slot as u64 | (self.generation as u64) << 32;
        (masks >> (slot * 8)) as u8
    }

    /// The same line, its field at `slot` taking `mask`.
    #[must_use]
    pub(crate) const fn with_literal_mask(self, slot: u32, mask: u8) -> Self {
        let masks = self.slot as u64 | (self.generation as u64) << 32;
        let shift = slot * 8;
        let masks = masks & !(0xff << shift) | (mask as u64) << shift;
        Self {
            slot: masks as u32,
            generation: (masks >> 32) as u32,
            ..self
        }
    }

    /// Whether a write may go straight to the slot at all.
    #[inline]
    #[must_use]
    pub const fn writable(self) -> bool {
        self.store != 0
    }

    /// A line that writes straight to its slot what the field `fit` holds.
    #[must_use]
    pub const fn storing(self, writable: bool, fit: crate::heap::shape::Fit) -> Self {
        let store = if writable { fit.classes() } else { 0 };
        if store != 0 {
            Self {
                store,
                generation: fit.field_type.raw(),
                ..self
            }
        } else {
            Self { store: 0, ..self }
        }
    }

    /// The layout a value written straight to the slot must have.
    ///
    /// Kept in [`Cache::generation`], which a line writing its own slot does not use.
    #[cfg(test)]
    pub(crate) const fn store_type(self) -> ShapeId {
        if self.store & crate::heap::shape::Fit::TYPED != 0 {
            ShapeId::from_raw(self.generation)
        } else {
            ShapeId::NONE
        }
    }

    /// Whether this line may write `value` straight to its slot.
    #[inline]
    #[must_use]
    pub fn stores(
        self,
        value: crate::value::Value,
        layout: impl FnOnce(crate::value::Value) -> ShapeId,
    ) -> bool {
        crate::heap::shape::fit_admits(self.store, value)
            || self.store & crate::heap::shape::Fit::TYPED != 0
                && value.is_object()
                && layout(value).raw() == self.generation
    }

    /// The receiver's layout the line was learned for.
    #[must_use]
    pub fn receiver(self) -> ShapeId {
        if matches!(self.learned, Learned::Getter | Learned::OwnAccessor) {
            self.next
        } else {
            self.shape
        }
    }

    /// What [`Code::note_absent`] keeps, the layout and the generation.
    #[must_use]
    pub const fn absence(shape: ShapeId, key: PropertyKey, generation: u32) -> Self {
        Self {
            key,
            shape,
            generation,
            ..Self::EMPTY
        }
    }

    /// A line that has learned nothing but the name its site reads.
    #[must_use]
    pub const fn named(key: PropertyKey) -> Self {
        Self { key, ..Self::EMPTY }
    }

    /// Whether this is one of those.
    #[must_use]
    pub(crate) fn is_absence(self) -> bool {
        self.learned == Learned::Nothing && self.shape.is_some()
    }

    /// A line that has learned nothing, its key one no object can have.
    pub const EMPTY: Self = Self {
        key: PropertyKey::Index(u32::MAX),
        shape: ShapeId::NONE,
        slot: 0,
        holder: ObjectId::NONE,
        generation: 0,
        next: ShapeId::NONE,
        store: 0,
        learned: Learned::Nothing,
        polymorphic: false,
    };

    /// Record receiver diversity only on a cache miss. Hits add no profiling work.
    #[inline]
    pub(crate) fn with_shape(self, shape: ShapeId) -> Self {
        let polymorphic = self.polymorphic
            || (self.shape.is_some() && self.shape != shape)
            || self.learned == Learned::Primitive;
        Self {
            shape,
            polymorphic,
            ..self
        }
    }

    /// Whether the key has been worked out yet.
    #[inline]
    #[must_use]
    pub(crate) const fn has_key(self) -> bool {
        !matches!(self.key, PropertyKey::Index(u32::MAX))
    }
}

// What a `yield*` does next

/// [`Instr::DelegateCall`] called the inner method, wait for what it gave back and look inside.
///
/// The value it eventually produces is the value of the `yield*` expression.
pub(crate) const DELEGATE_STEP: i32 = 0;

/// The inner iterator has no `return`, so the outer generator finishes here.
///
/// The value on the stack is the one `return()` was given, and it is the outer generator's return
/// value, after being awaited, in an async generator.
pub(crate) const DELEGATE_FINISH: i32 = 1;

/// The inner `return` was called, wait for it, finishing the outer generator if done.
///
/// As [`DELEGATE_STEP`], but done means a return completion.
pub(crate) const DELEGATE_STEP_RETURN: i32 = 2;

/// The inner iterator has no `throw`, a `TypeError` once it may close.
pub(crate) const DELEGATE_NO_THROW: i32 = 3;

/// What one call site has called, an entry of [`Code::calls`], see [`Code::note_call`].
#[derive(Clone, Copy, Debug)]
#[repr(C)]
#[non_exhaustive]
pub struct CallSite {
    /// The site's instruction. `u32::MAX` where the entry holds none.
    pub pc: u32,
    /// The function it calls most, or [`Code::CALL_MANY`].
    pub function: u32,
    /// How sure it is of that function.
    pub sure: u32,
    /// How many calls it has made, whatever each called, see [`Code::call_count`].
    pub count: u32,
}

impl CallSite {
    /// An entry no site holds.
    pub const NONE: Self = Self {
        pc: u32::MAX,
        function: u32::MAX,
        sure: 0,
        count: 0,
    };
}

/// What a body's runs teach the second tier beyond its lines and call sites.
#[derive(Debug)]
#[non_exhaustive]
pub struct Profile {
    /// The layouts a line has held and moved on from, up to [`Code::SEEN`] each.
    ///
    /// So the second tier compiles a site for every layout it alternates between.
    pub seen: std::cell::RefCell<Seen>,
    /// How many times a line met a new layout.
    ///
    /// A compile then waits until the feedback holds still (`jit::STABLE`).
    pub(crate) feedback_changes: std::cell::Cell<u32>,
    /// The `switch`es over a script's `const`s this body has looked up ([`SwitchTable::bindings`]).
    pub(crate) const_switches: std::cell::RefCell<rustc_hash::FxHashMap<u32, ConstSwitch>>,
    /// Whether [`Profile::seen`] keeps what read lines move on from, for a compiler.
    pub reads: bool,
    /// The layout of the arrays each element write filled a hole of, by instruction.
    pub(crate) fill_layouts: std::cell::OnceCell<Box<[std::cell::Cell<u32>]>>,
    /// The callees each call site met past the one its entry holds ([`Code::callees_at`]).
    pub called: std::cell::RefCell<Called>,
    /// The last site and callee [`Code::remember_once`] remembered.
    pub(super) remembered: std::cell::Cell<(u32, u32)>,
    /// How many minor collections still have a callee of this body's to answer for.
    pub(super) callees_since: std::cell::Cell<(u8, u8)>,
    /// The body a call site's dead callee ran, by instruction ([`Code::dead_callee_body`]).
    pub(super) dead_bodies: std::cell::RefCell<Option<rustc_hash::FxHashMap<u32, u32>>>,
    /// Each instruction's keyed site as one more than its line ([`Code::keyed_line_before`]).
    ///
    /// A site that served two keys is none from then on.
    pub(crate) keyed: Box<[std::cell::Cell<u16>]>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            seen: std::cell::RefCell::new(Seen::default()),
            feedback_changes: std::cell::Cell::new(0),
            const_switches: std::cell::RefCell::default(),
            reads: true,
            fill_layouts: std::cell::OnceCell::new(),
            called: std::cell::RefCell::new(Called::default()),
            remembered: std::cell::Cell::new((u32::MAX, u32::MAX)),
            callees_since: std::cell::Cell::new((0, 0)),
            dead_bodies: std::cell::RefCell::new(None),
            keyed: Box::default(),
        }
    }
}

impl Profile {
    /// What it holds beyond its record, for the memory report.
    pub(super) fn memory(&self) -> usize {
        // SAFETY: read only where [`Code::memory_parts`] reads it, between two steps of the program
        // or in a collection's pause, where nothing holds either cell mutably.
        size_of::<Self>()
            + unsafe { self.seen.try_borrow_unguarded() }.map_or(0, Seen::memory)
            + unsafe { self.called.try_borrow_unguarded() }.map_or(0, Called::memory)
            + self
                .fill_layouts
                .get()
                .map_or(0, |held| held.len() * size_of::<u32>())
            + self.keyed.len() * size_of::<std::cell::Cell<u16>>()
    }
}

/// A body's feedback table, made once the body runs enough.
///
/// Made at the [`Code::FEED_AT`]th entry or a loop's first turn ([`Code::feed`]).
pub struct LazyTable<T>(pub(super) std::cell::OnceCell<Box<[std::cell::Cell<T>]>>);

impl<T> Default for LazyTable<T> {
    fn default() -> Self {
        Self(std::cell::OnceCell::new())
    }
}

impl<T> std::fmt::Debug for LazyTable<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LazyTable")
            .field(&self.0.get().map(|held| held.len()))
            .finish()
    }
}

impl<T: Copy> LazyTable<T> {
    /// The entry at `index`, where the table is made and has one.
    #[inline(always)]
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&std::cell::Cell<T>> {
        self.0.get()?.get(index)
    }

    /// Writes the entry at `index`, where the table is made and has one.
    #[inline]
    pub fn set(&self, index: usize, value: T) {
        if let Some(held) = self.get(index) {
            held.set(value);
        }
    }

    /// Every entry. None before the table is made.
    pub fn iter(&self) -> std::slice::Iter<'_, std::cell::Cell<T>> {
        self.0.get().map_or(&[][..], |held| &**held).iter()
    }

    /// How many entries it has, none before it is made.
    #[inline(always)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.get().map_or(0, |held| held.len())
    }

    /// Whether it has no entries, made or not.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether it is made.
    #[inline(always)]
    #[must_use]
    pub(crate) fn is_made(&self) -> bool {
        self.0.get().is_some()
    }

    /// Makes it of what `entries` gives, unless it is made already.
    pub(crate) fn make(&self, entries: impl FnOnce() -> Box<[std::cell::Cell<T>]>) {
        let _ = self.0.get_or_init(entries);
    }
}

impl LazyTable<Cache> {
    /// What line `index` holds, or [`Cache::EMPTY`] where the body has no lines yet, a miss.
    #[inline(always)]
    #[must_use]
    pub fn line(&self, index: usize) -> Cache {
        self.get(index).map_or(Cache::EMPTY, std::cell::Cell::get)
    }
}

/// What the second tier reads of a body's feedback.
pub(crate) trait Feedback {
    /// Cache line `index`, if the body has one.
    fn line(&self, index: usize) -> Option<Cache>;
    /// The layouts line `index` moved on from, oldest first.
    fn seen_at(&self, index: u32) -> smallvec::SmallVec<[Cache; 2]>;
    /// The arithmetic and element word of the instruction at `pc`.
    fn arithmetic_word(&self, pc: u32) -> Option<u16>;
    /// The hole-filling layout word of the instruction at `pc`, where noted.
    fn fill_word(&self, pc: u32) -> Option<u32>;
    /// The cache line of the computed member access at `pc`, past the constants' lines.
    fn keyed_line(&self, pc: u32) -> Option<usize>;
    /// The call table's entry `slot`, and how many entries it has.
    fn call_entry(&self, slot: usize) -> Option<CallSite>;
    fn call_entries(&self) -> usize;
    /// The callees site `pc` moved on from ([`Called`]).
    fn called_list(&self, pc: u32) -> Option<smallvec::SmallVec<[u32; Code::CALLEES + 1]>>;
    fn called_sites(&self) -> usize;
    /// How many functions have been made of the body, up to two.
    fn closures(&self) -> u8;
    /// The body site `pc`'s dead callee ran ([`Code::dead_callee_body`]).
    fn dead_callee_body(&self, pc: u32) -> Option<u32>;

    /// Whether the arithmetic at `pc` has seen `what`.
    fn saw(&self, pc: u32, what: u8) -> bool {
        self.arithmetic_word(pc)
            .is_some_and(|held| held & u16::from(what) != 0)
    }
    /// The names a `typeof` at `pc` has answered, a bit each.
    fn type_of_answers(&self, pc: u32) -> u8 {
        self.arithmetic_word(pc).map_or(0, |held| held as u8)
    }
    /// See [`Code::kind_at`].
    fn kind_at(&self, pc: u32) -> Option<u8> {
        let held = self.arithmetic_word(pc)? >> Code::KIND_SHIFT & 0xf;
        (held != 0 && held != Code::MIXED_KINDS).then(|| held as u8 - 1)
    }
    /// See [`Code::dense_kind_at`].
    fn dense_kind_at(&self, pc: u32) -> u8 {
        self.arithmetic_word(pc)
            .map_or(0, |held| (held >> Code::DENSE_SHIFT) as u8)
    }
    /// See [`Code::room_at`].
    fn room_at(&self, pc: u32) -> usize {
        self.arithmetic_word(pc)
            .filter(|held| held & Code::ROOM_SURE != 0)
            .map_or(0, |held| usize::from(held & Code::ROOM_MASK))
    }
    /// See [`Code::fill_layout_at`].
    fn fill_layout_at(&self, pc: u32) -> Option<u32> {
        let held = self.fill_word(pc)?;
        (held != 0 && held != Code::MIXED_LAYOUTS).then(|| held - 1)
    }
    /// The entry the call at `pc` is kept at.
    fn call_site(&self, pc: u32) -> Option<CallSite> {
        let site = self.call_entry(pc as usize & (self.call_entries().max(1) - 1))?;
        (site.pc == pc).then_some(site)
    }
    /// See [`Code::called_by`].
    fn called_by(&self, pc: u32) -> Option<u32> {
        let site = self.call_site(pc)?;
        (site.function != Code::CALL_MANY
            && site.function != u32::MAX
            && site.sure >= Code::CALL_SURE)
            .then_some(site.function)
    }
    /// See [`Code::only_callee`].
    fn only_callee(&self, pc: u32) -> Option<u32> {
        let site = self.call_site(pc)?;
        let id = site.function;
        // Every counted call was of it, though sureness fell behind, as a fresh bound function each
        // loop.
        let every = site.sure == site.count;
        (id != Code::CALL_MANY
            && id != u32::MAX
            && every
            && !self.callees_at(pc).iter().any(|&other| other != id))
        .then_some(id)
    }
    /// See [`Code::call_count`].
    fn call_count(&self, pc: u32) -> Option<u32> {
        self.call_site(pc).map(|site| site.count)
    }
    /// See [`Code::one_closure`].
    fn one_closure(&self) -> bool {
        self.closures() <= 1
    }
    /// See [`Code::callees_at`].
    fn callees_at(&self, pc: u32) -> Vec<u32> {
        let mut held: Vec<u32> = self
            .called_list(pc)
            .unwrap_or_default()
            .into_iter()
            .filter(|&function| function != Code::CALL_MANY)
            .collect();
        if let Some(site) = self.call_site(pc)
            && site.function != Code::CALL_MANY
            && site.function != u32::MAX
            && !held.contains(&site.function)
        {
            held.push(site.function);
        }
        held.truncate(Code::CALLEES);
        held
    }
    /// See [`Code::callees_complete`].
    fn callees_complete(&self, pc: u32) -> bool {
        match self.called_list(pc) {
            Some(held) => !held.contains(&Code::CALL_MANY),
            None => self.called_sites() < Code::CALLED_SITES,
        }
    }
}

impl Feedback for Code {
    fn line(&self, index: usize) -> Option<Cache> {
        self.caches.get(index).map(std::cell::Cell::get)
    }
    fn seen_at(&self, index: u32) -> smallvec::SmallVec<[Cache; 2]> {
        self.profile()
            .map_or_default(|profile| profile.seen.borrow().at(index).iter().copied().collect())
    }
    fn arithmetic_word(&self, pc: u32) -> Option<u16> {
        self.arithmetic
            .get()?
            .get(pc as usize)
            .map(std::cell::Cell::get)
    }
    fn fill_word(&self, pc: u32) -> Option<u32> {
        self.profile()?
            .fill_layouts
            .get()?
            .get(pc as usize)
            .map(std::cell::Cell::get)
    }
    fn keyed_line(&self, pc: u32) -> Option<usize> {
        self.keyed_line_at(pc)
    }
    fn call_entry(&self, slot: usize) -> Option<CallSite> {
        self.calls.get(slot).map(std::cell::Cell::get)
    }
    fn call_entries(&self) -> usize {
        self.calls.len()
    }
    fn called_list(&self, pc: u32) -> Option<smallvec::SmallVec<[u32; Code::CALLEES + 1]>> {
        self.profile()?
            .called
            .borrow()
            .0
            .as_ref()
            .and_then(|sites| sites.get(&pc))
            .cloned()
    }
    fn called_sites(&self) -> usize {
        self.profile()
            .map_or(0, |profile| profile.called.borrow().sites())
    }
    fn closures(&self) -> u8 {
        self.closures.get()
    }
    fn dead_callee_body(&self, pc: u32) -> Option<u32> {
        if self
            .call_site(pc)
            .is_some_and(|site| site.function != u32::MAX)
        {
            return None;
        }
        self.profile()?
            .dead_bodies
            .borrow()
            .as_ref()?
            .get(&pc)
            .copied()
    }
}

/// A body's feedback as copied at a request, for a graph built on another thread.
///
/// It holds no handle a collection could move.
#[derive(Debug, Default)]
pub(crate) struct FeedbackCopy {
    pub(super) lines: Box<[Cache]>,
    pub(super) seen: rustc_hash::FxHashMap<u32, smallvec::SmallVec<[Cache; 2]>>,
    pub(super) arithmetic: Option<Box<[u16]>>,
    pub(super) fills: Option<Box<[u32]>>,
    pub(super) keyed: Box<[u16]>,
    pub(super) calls: Box<[CallSite]>,
    pub(super) called:
        Option<rustc_hash::FxHashMap<u32, smallvec::SmallVec<[u32; Code::CALLEES + 1]>>>,
    pub(super) called_sites: usize,
    pub(super) closures: u8,
    pub(super) dead_bodies: Option<rustc_hash::FxHashMap<u32, u32>>,
}

impl FeedbackCopy {
    /// The body's feedback, now.
    pub(crate) fn of(code: &Code) -> Self {
        let profile = code.profile();
        let called = profile.map(|profile| profile.called.borrow());
        Self {
            lines: code.caches.iter().map(std::cell::Cell::get).collect(),
            seen: profile.map_or_default(|profile| profile.seen.borrow().0.clone()),
            arithmetic: code
                .arithmetic
                .get()
                .map(|held| held.iter().map(std::cell::Cell::get).collect()),
            fills: profile
                .and_then(|profile| profile.fill_layouts.get())
                .map(|held| held.iter().map(std::cell::Cell::get).collect()),
            keyed: profile
                .map_or_default(|profile| profile.keyed.iter().map(std::cell::Cell::get).collect()),
            calls: code.calls.iter().map(std::cell::Cell::get).collect(),
            called: called
                .as_ref()
                .and_then(|called| called.0.as_deref().cloned()),
            called_sites: called.as_ref().map_or(0, |called| called.sites()),
            closures: code.closures.get(),
            dead_bodies: profile.and_then(|profile| profile.dead_bodies.borrow().clone()),
        }
    }
}

impl FeedbackCopy {
    /// The bodies the call sites' dead callees ran ([`Code::dead_callee_body`]).
    pub(crate) fn dead_bodies(&self) -> impl Iterator<Item = crate::function::CodeId> + '_ {
        self.dead_bodies
            .iter()
            .flat_map(|bodies| bodies.values().copied())
            .map(crate::function::CodeId::from_raw)
    }

    /// Every function the body's call sites have met.
    pub(crate) fn callees(&self) -> impl Iterator<Item = u32> + '_ {
        self.calls
            .iter()
            .map(|site| site.function)
            .chain(
                self.called
                    .iter()
                    .flat_map(|sites| sites.values().flatten().copied()),
            )
            .filter(|&function| function < Code::CALL_MANY)
    }

    /// Lines naming a dead object, emptied as a major collection empties them in the body.
    pub(crate) fn forget_dead_holders(&mut self, mut live: impl FnMut(ObjectId) -> bool) {
        let mut dead = |line: &Cache| line.holder.is_some() && !live(line.holder);
        for line in &mut self.lines {
            if dead(line) {
                *line = Cache {
                    key: line.key,
                    polymorphic: line.polymorphic,
                    ..Cache::EMPTY
                };
            }
        }
        for lines in self.seen.values_mut() {
            lines.retain(|line| !dead(line));
        }
    }

    /// Every line the body holds, and every one its lines moved on from (`Code::seen`).
    pub(crate) fn lines(&self) -> impl Iterator<Item = &Cache> + '_ {
        self.lines.iter().chain(self.seen.values().flatten())
    }

    /// How many [`FeedbackCopy::lines`] gives.
    pub(crate) fn line_count(&self) -> usize {
        self.lines.len()
            + self
                .seen
                .values()
                .map(smallvec::SmallVec::len)
                .sum::<usize>()
    }
}

impl Feedback for FeedbackCopy {
    fn line(&self, index: usize) -> Option<Cache> {
        self.lines.get(index).copied()
    }
    fn seen_at(&self, index: u32) -> smallvec::SmallVec<[Cache; 2]> {
        self.seen.get(&index).cloned().unwrap_or_default()
    }
    fn arithmetic_word(&self, pc: u32) -> Option<u16> {
        self.arithmetic.as_ref()?.get(pc as usize).copied()
    }
    fn fill_word(&self, pc: u32) -> Option<u32> {
        self.fills.as_ref()?.get(pc as usize).copied()
    }
    fn keyed_line(&self, pc: u32) -> Option<usize> {
        let line = *self.keyed.get(pc as usize)?;
        (line != 0).then(|| usize::from(line) - 1)
    }
    fn call_entry(&self, slot: usize) -> Option<CallSite> {
        self.calls.get(slot).copied()
    }
    fn call_entries(&self) -> usize {
        self.calls.len()
    }
    fn called_list(&self, pc: u32) -> Option<smallvec::SmallVec<[u32; Code::CALLEES + 1]>> {
        self.called.as_ref()?.get(&pc).cloned()
    }
    fn called_sites(&self) -> usize {
        self.called_sites
    }
    fn closures(&self) -> u8 {
        self.closures
    }
    fn dead_callee_body(&self, pc: u32) -> Option<u32> {
        if self
            .call_site(pc)
            .is_some_and(|site| site.function != u32::MAX)
        {
            return None;
        }
        self.dead_bodies.as_ref()?.get(&pc).copied()
    }
}

/// Where in its source each instruction of a body is, a byte offset each.
///
/// Four bytes while the compiler writes them, two once finished where the offsets fit 64 KB.
#[derive(Clone, Debug)]
pub enum Spans {
    Wide(Vec<u32>),
    Narrow { base: u32, at: Box<[u16]> },
}

impl Default for Spans {
    fn default() -> Self {
        Self::Wide(Vec::new())
    }
}

impl Spans {
    /// The two-byte distance that stands for [`report::RETHROW`].
    ///
    /// [`report::RETHROW`]: crate::host::report::RETHROW
    pub(super) const NARROW_RETHROW: u16 = u16::MAX;

    /// Where instruction `at` is.
    #[must_use]
    pub fn get(&self, at: usize) -> Option<u32> {
        match self {
            Self::Wide(spans) => spans.get(at).copied(),
            Self::Narrow { base, at: spans } => spans.get(at).map(|&distance| {
                if distance == Self::NARROW_RETHROW {
                    crate::host::report::RETHROW
                } else {
                    base + u32::from(distance)
                }
            }),
        }
    }

    /// How many instructions it places.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Wide(spans) => spans.len(),
            Self::Narrow { at, .. } => at.len(),
        }
    }

    /// Whether it places none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every instruction's place, in order.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        (0..self.len()).filter_map(|at| self.get(at))
    }

    /// The list the compiler writes, widened back first where the body was finished.
    pub fn building(&mut self) -> &mut Vec<u32> {
        if let Self::Narrow { .. } = self {
            *self = Self::Wide(self.iter().collect());
        }
        let Self::Wide(spans) = self else {
            unreachable!("widened above")
        };
        spans
    }

    /// Two bytes an instruction where the body's offsets lie within 64 KB of each other.
    pub fn narrow(&mut self) {
        let Self::Wide(spans) = self else { return };
        let placed = || {
            spans
                .iter()
                .copied()
                .filter(|&span| span != crate::host::report::RETHROW)
        };
        let (Some(base), Some(most)) = (placed().min(), placed().max()) else {
            return;
        };
        if most - base >= u32::from(Self::NARROW_RETHROW) {
            return;
        }
        let at = spans
            .iter()
            .map(|&span| {
                if span == crate::host::report::RETHROW {
                    Self::NARROW_RETHROW
                } else {
                    (span - base) as u16
                }
            })
            .collect();
        *self = Self::Narrow { base, at };
    }

    /// The bytes it holds.
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Wide(spans) => spans.capacity() * size_of::<u32>(),
            Self::Narrow { at, .. } => at.len() * size_of::<u16>(),
        }
    }
}

/// A body's instruction and control-flow tables, immutable once published.
///
/// Operands index this body's pools and scopes only, so realm copies share them.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct BodyTables {
    pub(crate) instrs: Vec<Instr>,
    pub spans: Spans,
    pub(crate) mapped_params: Vec<u32>,
    pub handlers: Vec<Handler>,
    pub strict_sites: Vec<(Pc, Pc)>,
    pub switches: Vec<SwitchTable>,
    /// The reads of a binding that only ever holds one body's closures.
    ///
    /// A call of such a read's answer needs no callee check.
    pub(crate) fixed_reads: Box<[(Pc, u16, u32)]>,
    /// The reads of a parameter nothing writes, set before any closure could read it.
    ///
    /// In a closure's scope it holds what the call passed for good, so a read there is that value.
    pub(crate) settled_reads: Box<[(Pc, u16, u32)]>,
    /// The second tier's analysis of the bytecode, shared by every realm's copy.
    pub(crate) analysis:
        std::cell::OnceCell<std::rc::Rc<Result<crate::jit::build::Analysis, String>>>,
}

impl Clone for BodyTables {
    fn clone(&self) -> Self {
        Self {
            instrs: self.instrs.clone(),
            spans: self.spans.clone(),
            mapped_params: self.mapped_params.clone(),
            handlers: self.handlers.clone(),
            strict_sites: self.strict_sites.clone(),
            switches: self.switches.clone(),
            fixed_reads: self.fixed_reads.clone(),
            settled_reads: self.settled_reads.clone(),
            analysis: std::cell::OnceCell::new(),
        }
    }
}

impl BodyTables {
    pub(super) fn memory_parts(&self) -> [usize; 8] {
        let mut parts = [0; 8];
        parts[1] = self.instrs.capacity() * size_of::<Instr>();
        parts[2] = self.spans.bytes();
        parts[7] = size_of::<Self>()
            + 2 * size_of::<usize>()
            + self.mapped_params.capacity() * size_of::<u32>()
            + self.handlers.capacity() * size_of::<Handler>()
            + self.strict_sites.capacity() * size_of::<(Pc, Pc)>()
            + self.switches.capacity() * size_of::<SwitchTable>()
            + self.switches.iter().map(SwitchTable::memory).sum::<usize>();
        parts
    }
}

/// A capacity ledger for arena and source-cache holders.
#[derive(Default)]
pub(crate) struct MemoryLedger {
    pub(super) codes: rustc_hash::FxHashSet<*const Code>,
    pub(super) tables: rustc_hash::FxHashSet<*const BodyTables>,
    pub(crate) parts: [usize; 8],
    pub(crate) storage: crate::host::BytecodeStorage,
}

impl MemoryLedger {
    pub(crate) fn include(&mut self, code: &Code, cached: bool) {
        if !self.codes.insert(std::ptr::from_ref(code)) {
            return;
        }
        self.storage.records += 1;
        self.storage.cache_only_records += usize::from(cached);
        let table_parts = code.tables.0.memory_parts();
        let table_bytes = table_parts.iter().sum::<usize>();
        self.storage.logical_tables += table_bytes;
        let mut parts = code.memory_parts();
        if self.tables.insert(std::rc::Rc::as_ptr(&code.tables.0)) {
            self.storage.tables += 1;
            self.storage.unique_tables += table_bytes;
        } else {
            for (part, shared) in parts.iter_mut().zip(table_parts) {
                *part -= shared;
            }
        }
        for (sum, part) in self.parts.iter_mut().zip(parts) {
            *sum += part;
        }
    }

    pub(crate) fn total(&self) -> usize {
        self.parts.iter().sum()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Tables(pub(crate) std::rc::Rc<BodyTables>);

impl Default for Tables {
    fn default() -> Self {
        // Lazy stubs need no private empty-table allocation. Detach on the builder's first write.
        thread_local! { static EMPTY: std::rc::Rc<BodyTables> = std::rc::Rc::new(BodyTables::default()); }
        Self(EMPTY.with(std::rc::Rc::clone))
    }
}

impl std::ops::Deref for Code {
    type Target = BodyTables;
    fn deref(&self) -> &BodyTables {
        &self.tables.0
    }
}

impl std::ops::DerefMut for Code {
    fn deref_mut(&mut self) -> &mut BodyTables {
        let tables = std::rc::Rc::make_mut(&mut self.tables.0);
        tables.analysis.take();
        tables
    }
}

/// One compiled function, or one script.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Code {
    pub(crate) tables: Tables,
    /// The pool.
    pub constants: Vec<Constant>,
    /// How many frame slots the function needs.
    pub locals: u32,
    /// How deep the operand stack can get.
    pub(crate) max_stack: u32,
    /// How deep it is at a generator's deepest stop, or `u32::MAX` where not worked out.
    pub(crate) suspend_stack: u32,
    /// The declared parameter count `Function.prototype.length` reports.
    pub arity: u32,
    /// How many parameters were written.
    pub(crate) param_count: u32,
    /// Where the parameter prologue ends.
    ///
    /// A direct `eval` in a default value may say less, `var arguments` is a `SyntaxError` there.
    pub(crate) params_end: Pc,
    /// Where a module's body begins, past the declarations the linker runs.
    ///
    /// So functions in a cycle exist before any module body runs.
    pub hoist_end: Pc,
    /// Where a frame for this code starts running, past an unneeded scope placeholder.
    pub entry: Pc,
    /// The module this code belongs to, or `u32::MAX`.
    ///
    /// `import.meta` is the module the code was written in, so it lives on the code.
    pub module: std::cell::Cell<u32>,
    /// The function's name, for `Function.prototype.name` and for stack traces.
    pub name: StringId,
    /// The name inferred for an anonymous function, which traces use.
    pub inferred: StringId,
    /// What kind of code this is, which decides what `this` and `arguments` mean.
    pub flags: CodeFlags,
    /// One inline cache line per constant, made once the body runs enough ([`LazyTable`]).
    ///
    /// A `Cell`, since the interpreter holds the code through an `Rc` while the engine is borrowed.
    pub caches: LazyTable<Cache>,
    /// What its runs teach the second tier beyond the lines, made with them ([`Profile`]).
    pub(super) profile: std::cell::OnceCell<Box<Profile>>,
    /// How many functions have been made of this body.
    ///
    /// A site calling the one function of a body made once can check it by identity.
    pub closures: std::cell::Cell<u8>,
    /// What the interpreter's arithmetic and element reads met, a byte per instruction.
    pub arithmetic: std::cell::OnceCell<Box<[std::cell::Cell<u16>]>>,
    /// Call-site observations, dominant callee, confidence and count, made with the lines.
    pub calls: LazyTable<CallSite>,
    /// How many entries [`Code::calls`] is made with ([`Code::fit_call_sites`]).
    pub(super) call_table: u16,
    /// Recorded body entries, the denominator of [`CallSite::count`].
    pub invoked: std::cell::Cell<u32>,
    /// The state its interpreted instructions are counted under (`interp-states`).
    #[cfg(feature = "interp-states")]
    pub(crate) state: std::cell::Cell<u8>,
    /// How many instructions its last compile inlined.
    pub inlined: std::cell::Cell<u32>,
    /// Whether a throw has landed in one of its `catch`es.
    pub caught: std::cell::Cell<bool>,
    /// Whether the compiler might still take this body, cleared at its first refusal.
    ///
    /// So a body the tier gave up on costs its calls no lookup.
    pub(crate) tierable: std::cell::Cell<bool>,
    /// The interpreted work the body has left before the compiler takes it (`crate::jit`).
    ///
    /// Kept on the body.
    pub(crate) heat: std::cell::Cell<crate::jit::Heat>,
    /// How many properties the body puts on `this`.
    ///
    /// What a constructor's first instances are sized by (`Engine::expected_properties`).
    pub expected_properties: u8,
    /// The source text, kept so that `Function.prototype.toString` can return it.
    pub source: StringId,
    /// The exact function text, extracted lazily and shared by closures of this body.
    pub(crate) source_text: std::cell::Cell<StringId>,
    /// The function state every ordinary closure of this body shares, made with the first.
    ///
    /// A write goes through [`Engine::own_state`], which copies it first.
    ///
    /// [`FunctionState`]: crate::function::FunctionState
    /// [`Engine::own_state`]: crate::engine::Engine::own_state
    pub(crate) shared_state: std::cell::Cell<crate::heap::object::FunctionId>,
    /// Where in its source text this function was written, as a range of the text's WTF-8 bytes,
    /// which for a text kept as a string, all ASCII, are its units too.
    ///
    /// `Function.prototype.toString` must give back the source exactly.
    pub span: (u32, u32),
    /// What each `PushScope` opens, indexed by that instruction's operand.
    pub(crate) scope_names: Vec<ScopeShape>,
    /// For module code, which of `scope_names` describes the module's environment, else `u32::MAX`.
    ///
    /// The linker builds it before any of the module runs.
    pub(crate) module_scope: u32,
    /// A body not yet compiled, what its first call compiles ([`Lazy`]).
    ///
    /// [`Lazy`]: crate::compile::Lazy
    pub(crate) lazy: Option<std::rc::Rc<crate::compile::Lazy>>,
    /// How many major collections passed since a frame last ran this body.
    pub(crate) age: std::cell::Cell<u8>,
    /// What reading this function's text again needs ([`Code::again`]), from its parse.
    ///
    /// For an error message naming the failed expression, and to turn a body back into its stub
    /// ([`Code::relazy`]). `None` for anything that is not one function's body.
    pub(crate) origin: Option<Box<Origin>>,
    /// For a direct `eval`'s body, what the text it came from was allowed to say.
    ///
    /// An `eval` inside an `eval` is written where the outer one was, so the permission is handed
    /// on.
    pub(crate) eval_ctx: Option<rockjumper_syntax::Ctx>,
}

// A record and its `Rc`'s two counts in the allocator's 256-byte class, since every body has one
// and most are stubs or bodies entered a few times.
const _: () = assert!(
    size_of::<Code>() + 2 * size_of::<usize>() <= 256,
    "a Code has outgrown its size class"
);

/// Where a function's body came from, as far as reading its text again goes ([`Code::origin`]).
#[derive(Debug)]
pub(crate) enum Origin {
    /// Compiled with the code around it.
    Read(rockjumper_syntax::Again),
    /// Compiled at its first call, or a stub flushed from such a body.
    Deferred(Relazy),
}

/// What turning a body back into its stub needs, and what the stub keeps (`crate::flush`).
#[derive(Debug)]
pub(crate) struct Relazy {
    /// What the body was compiled from, its stub's [`Code::lazy`].
    pub(crate) from: std::rc::Rc<crate::compile::Lazy>,
    /// The flags its stub had, which a stub made from it again has.
    pub(crate) stub_flags: CodeFlags,
    /// On a flushed stub, the functions its body made, kept and handed back on recompile.
    ///
    /// So anything filed under a function's id is still the same function's.
    pub(crate) children: Box<[crate::function::CodeId]>,
    /// On a flushed stub, what its body was (`crate::flush::fingerprint`).
    pub(crate) flushed_as: Option<Box<[u64; 8]>>,
    /// Whether the body was compiled while a debugger was attached.
    ///
    /// A recompile the other way lays scopes out differently, so its old functions are not handed
    /// on.
    pub(crate) debugging: bool,
}

/// Where a `switch` of numbers goes without comparing against every `case`.
///
/// `-0` and `+0` are one case, `NaN` none, and a non-number matches nothing, as the chain does.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
#[non_exhaustive]
pub struct SwitchTable {
    /// Where a discriminant no case matches goes.
    pub default: Pc,
    /// The value `dense[0]` answers for.
    pub base: i32,
    /// One entry per integer from `base`, holes the default, empty where too sparse.
    pub dense: Box<[Pc]>,
    /// What the dense form cannot hold, an open-addressed table at most half full.
    ///
    /// Not a `HashMap`, whose lookup is a call, which would give the handler a frame.
    pub sparse: Box<[(u64, Pc)]>,
    /// The cases of a `switch` over a script's `const`s, looked up once known.
    ///
    /// `Engine::h_switch_bindings` and [`ConstSwitch`]. The second tier runs the chain.
    pub bindings: Box<[CaseBinding]>,
}

/// A `case` reading a script's top-level `const`, and the clause it starts.
#[derive(Clone, Copy, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
#[non_exhaustive]
pub struct CaseBinding {
    /// How many scopes out from the one the `switch` runs in, as `Instr::GetVarChecked` says.
    pub depth: u16,
    /// The binding's slot in that scope.
    pub index: u16,
    /// The clause the `case` starts.
    pub target: Pc,
}

/// A `switch` over a script's `const`s, looked up ([`SwitchTable::bindings`]).
///
/// The scope the bindings were read from, kept alive by the realm, and the clause per value.
#[derive(Debug)]
pub(crate) struct ConstSwitch {
    pub(crate) scope: crate::heap::scope::ScopeId,
    pub(crate) clauses: Option<Box<[(u64, Pc)]>>,
}

impl SwitchTable {
    /// Where a discriminant sends control. Call-free, so that the dispatch chain can ask it.
    #[inline]
    #[must_use]
    pub fn target(&self, value: crate::value::Value) -> Pc {
        if let Some(target) = self.dense_target(value) {
            return target;
        }
        if !value.is_number() {
            return self.default;
        }
        self.sparse_target(switch_key(value.as_number()))
            .unwrap_or(self.default)
    }

    /// The clause a key takes in the open-addressed table.
    #[inline]
    #[must_use]
    pub(super) fn sparse_target(&self, key: u64) -> Option<Pc> {
        Self::probe(&self.sparse, key)
    }

    /// The table for a set of cases, at most half full.
    #[must_use]
    pub fn spread(cases: &[(u64, Pc)]) -> Box<[(u64, Pc)]> {
        if cases.is_empty() {
            return Box::new([]);
        }
        let room = (cases.len() * 2).next_power_of_two();
        let mut table = vec![(0u64, Pc::MAX); room];
        let mask = room - 1;
        for &(key, target) in cases {
            let mut at = ((key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize) & mask;
            while table[at].1 != Pc::MAX {
                if table[at].0 == key {
                    break;
                }
                at = (at + 1) & mask;
            }
            table[at] = (key, target);
        }
        table.into()
    }

    /// The clauses the table holds, skipping its empty slots.
    pub fn cases(&self) -> impl Iterator<Item = Pc> + '_ {
        self.sparse
            .iter()
            .map(|&(_, target)| target)
            .filter(|&target| target != Pc::MAX)
            .chain(self.bindings.iter().map(|case| case.target))
    }

    /// The same, to be rewritten when the fusing pass moves instructions.
    pub(crate) fn cases_mut(&mut self) -> impl Iterator<Item = &mut Pc> {
        self.sparse
            .iter_mut()
            .map(|(_, target)| target)
            .filter(|target| **target != Pc::MAX)
            .chain(self.bindings.iter_mut().map(|case| &mut case.target))
    }

    /// The clause `key` takes in a laid-out table, call-free.
    #[inline]
    #[must_use]
    pub(crate) fn probe(table: &[(u64, Pc)], key: u64) -> Option<Pc> {
        let mask = table.len().checked_sub(1)?;
        let mut at = ((key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize) & mask;
        // Terminates, the table always has an empty slot, and the probe walks every one of them.
        for _ in 0..=mask {
            let &(held, target) = table.get(at)?;
            if target == Pc::MAX {
                return None;
            }
            if held == key {
                return Some(target);
            }
            at = (at + 1) & mask;
        }
        None
    }

    /// The clause a value takes, for a table with a dense run.
    ///
    /// `None` for a map, whose lookup would be a call.
    #[inline]
    #[must_use]
    pub(crate) fn dense_target(&self, value: crate::value::Value) -> Option<Pc> {
        if self.dense.is_empty() {
            return None;
        }
        if !value.is_number() {
            return Some(self.default);
        }
        let number = value.as_number();
        // Only an exact integer can be one of the cases. `3.0` is `3` and takes its clause, and
        // `3.5` is neither.
        let whole = number as i64;
        if whole as f64 == number
            && let Some(offset) = whole.checked_sub(i64::from(self.base))
            && let Ok(index) = usize::try_from(offset)
            && let Some(&target) = self.dense.get(index)
        {
            return Some(target);
        }
        Some(self.default)
    }

    /// How many bytes the table occupies.
    #[must_use]
    pub fn memory(&self) -> usize {
        size_of::<Self>()
            + self.dense.len() * size_of::<Pc>()
            + self.sparse.len() * size_of::<(u64, Pc)>()
            + self.bindings.len() * size_of::<CaseBinding>()
    }
}

/// The key a number is looked up by, its bits, the two zeroes one.
#[must_use]
pub(crate) fn switch_key(number: f64) -> u64 {
    if number == 0.0 {
        0f64.to_bits()
    } else {
        number.to_bits()
    }
}

/// What one `PushScope` opens, the names a direct `eval` may look up.
///
/// Shared by every scope the instruction opens.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub(crate) struct ScopeShape {
    /// What the slots are called and which of them refuse to be written.
    pub info: std::rc::Rc<crate::heap::scope::ScopeInfo>,
    /// Whether this is a function's or a script's own scope, where an eval's `var` belongs.
    pub(crate) variable_environment: bool,
}

impl Instr {
    /// The bit of [`Instr::DirectEval`]'s operand marking strict code in sloppy code.
    pub(crate) const EVAL_STRICT: u32 = 1 << 31;

    /// The variant's discriminant, what a dispatch table is indexed by.
    #[inline]
    #[must_use]
    pub(crate) const fn tag(self) -> u16 {
        // SAFETY: `Instr` is `#[repr(u16)]`. The reference guarantees that such an enum is laid
        // out with its discriminant first, as a `u16`, so reading the first two bytes of the value
        // reads the discriminant and nothing else. `self` is a value on this frame, so the
        // pointer is to a live, aligned, initialized `Instr`.
        unsafe { std::ptr::read(std::ptr::from_ref(&self).cast::<u16>()) }
    }
}

impl Code {
    /// Whether the instruction at `pc` is strict code ([`Code::strict_sites`]).
    ///
    /// [`Code::strict_sites`]: BodyTables::strict_sites
    #[inline]
    #[must_use]
    pub(crate) fn strict_at(&self, pc: usize) -> bool {
        self.flags.contains(CodeFlags::STRICT)
            || self
                .strict_sites
                .iter()
                .any(|&(from, to)| (from as usize..to as usize).contains(&pc))
    }

    /// The address of the instruction at a position.
    ///
    /// The dispatch chain carries its position as an address, so the next fetch is one load.
    #[inline]
    #[must_use]
    pub(crate) fn at_target(&self, target: u32) -> *const Instr {
        // SAFETY: `Code::seal` checks that the entry and every branch target is inside the stream,
        // `verify` does, of a body the compiler did not just make, and the position one past the
        // last is a valid address to form.
        unsafe { self.instrs.as_ptr().add(target as usize) }
    }

    /// Which instruction an address is.
    #[inline]
    #[must_use]
    pub(crate) fn position(&self, ip: *const Instr) -> usize {
        // SAFETY: every address the chain holds came from `at_target` or from stepping one on,
        // so both are inside one allocation and the difference is a count of instructions.
        unsafe { ip.offset_from(self.instrs.as_ptr()) as usize }
    }

    /// Whether an address is one of this body's instructions. For the assertions.
    #[inline]
    #[must_use]
    pub(crate) fn holds(&self, ip: *const Instr) -> bool {
        let first = self.instrs.as_ptr() as usize;
        (ip as usize) >= first && (ip as usize) < first + self.instrs.len() * size_of::<Instr>()
    }

    /// Closes the body so that the dispatch loop may fetch without a bounds check.
    ///
    /// Appends a terminating `ReturnUndefined`, points stray [`Pc::MAX`] targets at it, and asserts
    /// every branch, handler and switch arm lies inside. A cached body is checked by `verify`.
    ///
    /// # Panics
    /// If the compiler produced a position outside the body it emitted.
    ///
    /// [`Code::instrs`]: BodyTables::instrs
    pub(crate) fn seal(&mut self) {
        let spans = self.spans.building();
        let span = spans.last().copied().unwrap_or(0);
        self.instrs.push(Instr::ReturnUndefined);
        self.spans.building().push(span);
        let len = self.instrs.len() as Pc;
        assert!(
            self.entry < len,
            "the entry is at {} of {len} instructions",
            self.entry
        );
        assert!(
            self.hoist_end < len,
            "the hoisting boundary is at {} of {len}",
            self.hoist_end
        );
        let nowhere = len - 1;
        let (mut loops, mut instance_of) = (false, false);
        for (at, instr) in self.instrs.iter_mut().enumerate() {
            instance_of |= matches!(instr, Instr::InstanceOf);
            if matches!(instr, Instr::ResumeCheck(Pc::MAX)) {
                continue;
            }
            if let Some(target) = crate::compile::fuse::target_mut(instr) {
                if *target == Pc::MAX {
                    *target = nowhere;
                } else {
                    assert!(
                        *target < len,
                        "a branch target is at {target} of {len} instructions"
                    );
                    loops |= *target as usize <= at;
                }
            }
        }
        if loops {
            self.flags.insert(CodeFlags::LOOPS);
        }
        if instance_of {
            self.flags.insert(CodeFlags::INSTANCEOF);
        }
        for table in &self.switches {
            assert!(
                table.default < len,
                "a switch default is at {} of {len}",
                table.default
            );
            for target in table.dense.iter().copied().chain(table.cases()) {
                assert!(target < len, "a switch arm is at {target} of {len}");
            }
        }
        for handler in &self.handlers {
            assert!(
                handler.catch == Pc::MAX || handler.catch < len,
                "a handler is out of range"
            );
        }
        self.spans.narrow();
        // No `shrink_to_fit`, since shrinking every body's vectors fragments more than it saves.
    }

    /// Where the instruction owning a cache line is, by the instructions' printed forms.
    #[must_use]
    pub(crate) fn pc_using_cache(&self, index: u32) -> Option<Pc> {
        let shapes = [
            format!("({index})"),
            format!("({index},"),
            format!("cache: {index},"),
            format!("cache: {index} "),
            format!("index: {index},"),
            format!("index: {index} "),
        ];
        self.instrs
            .iter()
            .position(|instr| {
                let text = format!("{instr:?}");
                shapes.iter().any(|shape| text.contains(shape.as_str()))
            })
            .map(|pc| pc as Pc)
    }

    /// The operand stack a generator's run holds, its deepest stop's.
    #[must_use]
    pub(crate) fn stop_stack(&self) -> u32 {
        if self.suspend_stack == u32::MAX {
            self.max_stack
        } else {
            self.suspend_stack
        }
    }

    /// An empty function.
    #[must_use]
    pub fn new(name: StringId, source: StringId) -> Self {
        Self {
            tables: Tables::default(),
            constants: Vec::new(),
            locals: 0,
            max_stack: 0,
            suspend_stack: u32::MAX,
            arity: 0,
            param_count: 0,
            params_end: 0,
            hoist_end: 0,
            entry: 0,
            module: std::cell::Cell::new(u32::MAX),
            name,
            inferred: StringId::NONE,
            flags: CodeFlags::empty(),
            caches: LazyTable::default(),
            profile: std::cell::OnceCell::new(),
            closures: std::cell::Cell::new(0),
            arithmetic: std::cell::OnceCell::new(),
            // Fitted when the body is finished ([`Code::fit_call_sites`]), a stub never calls, and
            // code-load's 650 000 of them held eight entries each.
            calls: LazyTable::default(),
            call_table: 0,
            invoked: std::cell::Cell::new(0),
            #[cfg(feature = "interp-states")]
            state: std::cell::Cell::new(0),
            inlined: std::cell::Cell::new(0),
            caught: std::cell::Cell::new(false),
            tierable: std::cell::Cell::new(false),
            heat: std::cell::Cell::new(crate::jit::Heat::default()),
            expected_properties: 0,
            span: (0, 0),
            scope_names: Vec::new(),
            module_scope: u32::MAX,
            eval_ctx: None,
            lazy: None,
            age: std::cell::Cell::new(0),
            origin: None,
            source,
            source_text: std::cell::Cell::new(StringId::NONE),
            shared_state: std::cell::Cell::new(crate::heap::object::FunctionId::NONE),
        }
    }

    /// This body as another realm's, for the compilation cache (`crate::compilation_cache`).
    ///
    /// What the compiler wrote and the analysis, nothing a run wrote since.
    pub(crate) fn copied(
        &self,
        source: StringId,
        children: &[(u32, crate::function::CodeId)],
        tierable: bool,
    ) -> Self {
        let constants = self
            .constants
            .iter()
            .enumerate()
            .map(|(at, constant)| match constant {
                Constant::Number(number) => Constant::Number(*number),
                Constant::String(id) => Constant::String(*id),
                Constant::Symbol(which) => Constant::Symbol(*which),
                Constant::BigInt(id) => Constant::BigInt(*id),
                Constant::Array(array) => Constant::Array(Box::new(ArrayConstant::new(
                    array.values.clone(),
                    array.capacity,
                    array.kind,
                ))),
                Constant::Object { keys } => Constant::Object { keys: keys.clone() },
                // Found again in the engine's literals by its two strings at its first evaluation.
                Constant::RegExp { pattern, flags, .. } => Constant::regexp(*pattern, *flags),
                Constant::Function(own) => {
                    let at = at as u32;
                    let copy = children
                        .iter()
                        .find(|&&(index, _)| index == at)
                        .map_or(*own, |&(_, id)| id);
                    Constant::Function(copy)
                }
                Constant::TemplateStrings(parts) => {
                    Constant::TemplateStrings(Box::new(TemplateConstant {
                        cooked: parts.cooked.clone(),
                        raw: parts.raw.clone(),
                    }))
                }
            })
            .collect();
        // A stub keeps where its text is. A body compiled at its first call is given its record by
        // the call that installs it, as one compiled from the text is.
        let origin = match self.origin.as_deref() {
            Some(Origin::Read(again)) => Some(Box::new(Origin::Read(*again))),
            Some(Origin::Deferred(_)) | None => None,
        };
        Self {
            tables: self.tables.clone(),
            constants,
            locals: self.locals,
            max_stack: self.max_stack,
            suspend_stack: self.suspend_stack,
            arity: self.arity,
            param_count: self.param_count,
            params_end: self.params_end,
            hoist_end: self.hoist_end,
            entry: self.entry,
            module: std::cell::Cell::new(u32::MAX),
            name: self.name,
            inferred: self.inferred,
            flags: self.flags,
            // Nothing they learned, made, with the names the sites read, once the copy runs.
            caches: LazyTable::default(),
            profile: std::cell::OnceCell::new(),
            closures: std::cell::Cell::new(0),
            arithmetic: std::cell::OnceCell::new(),
            calls: LazyTable::default(),
            call_table: self.call_table,
            invoked: std::cell::Cell::new(0),
            #[cfg(feature = "interp-states")]
            state: std::cell::Cell::new(0),
            inlined: std::cell::Cell::new(0),
            caught: std::cell::Cell::new(false),
            tierable: std::cell::Cell::new(tierable),
            heat: std::cell::Cell::new(crate::jit::Heat::default()),
            expected_properties: self.expected_properties,
            span: self.span,
            scope_names: self.scope_names.clone(),
            module_scope: self.module_scope,
            eval_ctx: self.eval_ctx,
            lazy: self.lazy.clone(),
            age: std::cell::Cell::new(0),
            origin,
            source,
            source_text: std::cell::Cell::new(StringId::NONE),
            shared_state: std::cell::Cell::new(crate::heap::object::FunctionId::NONE),
        }
    }

    /// The same total by part, in the order the report prints them.
    #[must_use]
    pub(crate) fn memory_parts(&self) -> [usize; 8] {
        let tables = self.tables.0.memory_parts();
        [
            size_of::<Self>() + 2 * size_of::<usize>(),
            tables[1],
            tables[2],
            self.constants.capacity() * size_of::<Constant>()
                + self
                    .constants
                    .iter()
                    .map(|constant| match constant {
                        Constant::Array(array) => {
                            size_of::<ArrayConstant>()
                                + array.values.len() * size_of::<crate::value::Value>()
                        }
                        Constant::Object { keys } => keys.len() * size_of::<StringId>(),
                        Constant::TemplateStrings(parts) => {
                            size_of::<TemplateConstant>()
                                + (parts.cooked.len() + parts.raw.len()) * size_of::<StringId>()
                        }
                        _ => 0,
                    })
                    .sum::<usize>(),
            self.caches.len() * size_of::<std::cell::Cell<Cache>>(),
            self.calls.len() * size_of::<std::cell::Cell<CallSite>>(),
            self.scope_names.capacity() * size_of::<ScopeShape>()
                + self
                    .scope_names
                    .iter()
                    .map(|shape| {
                        shape.info.names.len() * size_of::<StringId>()
                            + shape.info.name_index_memory()
                    })
                    .sum::<usize>(),
            // Read only where nothing holds the profile's cells mutably.
            self.profile().map_or(0, Profile::memory)
                + self.arithmetic.get().map_or(0, |seen| seen.len() * 2)
                + tables[7],
        ]
    }

    /// What it holds, for the host's budget, its shared tables split by count.
    #[must_use]
    pub(crate) fn budget_bytes(&self) -> usize {
        let tables: usize = self.tables.0.memory_parts().iter().sum();
        self.memory_parts().iter().sum::<usize>() - tables
            + tables / std::rc::Rc::strong_count(&self.tables.0)
    }

    /// Where this function's text lies and how to read it again ([`Code::origin`]).
    pub(crate) fn again(&self) -> Option<rockjumper_syntax::Again> {
        match self.origin.as_deref()? {
            Origin::Read(again) => Some(*again),
            Origin::Deferred(relazy) => Some(relazy.from.again),
        }
    }

    /// What turning this body back into its stub needs (`crate::flush`).
    pub(crate) fn relazy(&self) -> Option<&Relazy> {
        match self.origin.as_deref()? {
            Origin::Deferred(relazy) => Some(relazy),
            Origin::Read(_) => None,
        }
    }

    /// Its instructions' bytes and their places', the bulk of a body, read without a walk.
    #[must_use]
    pub(crate) fn body_bytes(&self) -> usize {
        let tables = &self.tables.0;
        tables.instrs.capacity() * size_of::<Instr>() + tables.spans.bytes()
    }

    /// A standalone capacity estimate, also a source-cache admission charge.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.memory_parts().iter().sum()
    }
}

/// What kind of code a [`Code`] holds.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct CodeFlags(pub(super) u32);

impl CodeFlags {
    /// The body runs in strict mode.
    pub(crate) const STRICT: Self = Self(1 << 0);
    /// A generator.
    pub const GENERATOR: Self = Self(1 << 1);
    /// An async function.
    pub const ASYNC: Self = Self(1 << 2);
    /// An arrow function, no `this`, no `arguments`, no `new.target` of its own.
    pub(crate) const ARROW: Self = Self(1 << 3);
    /// A method, which has a home object for `super`.
    pub const METHOD: Self = Self(1 << 4);
    /// A class constructor, which may not be called without `new`.
    pub const CONSTRUCTOR: Self = Self(1 << 5);
    /// The constructor of a class with an `extends` clause, which must call `super()`.
    pub(crate) const DERIVED: Self = Self(1 << 6);
    /// The body mentions `arguments`, so the object has to be built.
    pub(crate) const USES_ARGUMENTS: Self = Self(1 << 7);
    /// The body contains a direct `eval`, which turns off every static resolution.
    pub(crate) const USES_DIRECT_EVAL: Self = Self(1 << 8);
    /// Top-level code rather than a function body.
    pub const SCRIPT: Self = Self(1 << 9);
    /// Module code.
    pub(crate) const MODULE: Self = Self(1 << 10);
    /// Every parameter is a plain name, which is what the mapped `arguments` object needs.
    pub(crate) const SIMPLE_PARAMS: Self = Self(1 << 11);
    /// The function needs a scope object because something inside it closes over a local.
    pub(crate) const HAS_SCOPE: Self = Self(1 << 12);
    /// The body of an `eval`, whose global `var`s and functions can be deleted again.
    pub(crate) const EVAL: Self = Self(1 << 13);
    /// A class field initializer or a static block, where `arguments` is a syntax error.
    pub(crate) const CLASS_FIELD: Self = Self(1 << 14);
    /// A function's `this`, `new.target` and `arguments` are to be had here.
    ///
    /// Not in an arrow at a script's top level.
    pub(crate) const IN_FUNCTION: Self = Self(1 << 15);
    /// A stub, compiled on the first call ([`Code::lazy`]).
    pub const LAZY: Self = Self(1 << 16);
    /// Function code independent of the environment its closure was made in.
    pub(crate) const INDEPENDENT_SCOPE: Self = Self(1 << 17);
    /// `super.x` means something here.
    pub const HOME: Self = Self(1 << 18);
    /// An async function with no `await`, which runs to its end when called.
    ///
    /// No generator, saved frame or resume (`EvaluateAsyncFunctionBody`).
    pub(crate) const NEVER_AWAITS: Self = Self(1 << 19);
    /// The engine's own privileged code (`builtins::twins`), compiled on default bets.
    pub(crate) const PRIVILEGED: Self = Self(1 << 20);
    /// `super()` means something here.
    pub(crate) const SUPER_CALL: Self = Self(1 << 21);
    /// A direct `eval`'s body declaring a block function, Annex B.3.2.3, cached nowhere.
    pub(crate) const BLOCK_FUNCTIONS: Self = Self(1 << 22);
    /// A script a console evaluated in REPL mode ([`Instr::InitReplLexical`]).
    pub const REPL: Self = Self(1 << 23);
    /// A loop turns in it ([`Code::seal`]), so it gets its feedback at its first entry.
    pub(crate) const LOOPS: Self = Self(1 << 24);
    /// It asks `instanceof` ([`Code::seal`]), so a request copies the remembered answers.
    pub(crate) const INSTANCEOF: Self = Self(1 << 25);

    /// The empty set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether every flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// The bits, for a code cache to write down.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The flags those bits are.
    ///
    /// Unchecked, as a cache from a newer engine is refused before a flag is read.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Adds flags.
    pub const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// The union of two sets.
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    #[expect(
        clippy::field_reassign_with_default,
        reason = "Code's structural tables are DerefMut builder writes"
    )]
    fn split_handler_priority_is_independent_of_fragment_table_order() {
        assert_eq!(
            size_of::<Handler>(),
            24,
            "logical priority replaces unused finally metadata"
        );
        let outer = Handler {
            start: 0,
            end: 8,
            catch: 30,
            priority: 0,
            stack_depth: 1,
            scope_depth: 0,
        };
        let inner = Handler {
            catch: 40,
            priority: 1,
            stack_depth: 2,
            ..outer
        };
        let fragments = [
            outer,
            inner,
            Handler {
                start: 12,
                end: 24,
                ..outer
            },
            Handler {
                start: 12,
                end: 22,
                ..inner
            },
        ];
        for reverse in [false, true] {
            for offset in 0..fragments.len() {
                let mut code = Code::default();
                code.handlers = fragments.to_vec();
                if reverse {
                    code.handlers.reverse();
                }
                code.handlers.rotate_left(offset);
                assert_eq!(code.handler_at(4).map(|handler| handler.catch), Some(40));
                assert_eq!(code.handler_at(13).map(|handler| handler.catch), Some(40));
                assert_eq!(code.handler_at(23).map(|handler| handler.catch), Some(30));
                assert!(code.handler_at(10).is_none() && code.handler_at(24).is_none());
            }
        }
    }

    #[test]
    #[expect(
        clippy::field_reassign_with_default,
        reason = "these are DerefMut builder writes. Code has no such initializer fields"
    )]
    fn copies_share_structural_tables_and_detach_builder_writes() {
        let mut code = Code::default();
        code.instrs = vec![Instr::PushInt(7), Instr::Return];
        code.spans = Spans::Wide(vec![3, 9]);
        code.mapped_params = vec![0, 2];
        code.handlers = vec![Handler {
            start: 0,
            end: 1,
            catch: 1,
            priority: 0,
            stack_depth: 0,
            scope_depth: 0,
        }];
        code.strict_sites = vec![(0, 1)];
        code.switches = vec![SwitchTable {
            default: 1,
            base: 4,
            dense: vec![0, 1].into_boxed_slice(),
            sparse: Box::new([]),
            bindings: Box::new([]),
        }];
        let mut copy = code.copied(StringId::NONE, &[], true);
        assert!(std::rc::Rc::ptr_eq(&code.tables.0, &copy.tables.0));
        assert_eq!(code.instrs.as_ptr(), copy.instrs.as_ptr());
        assert_eq!(
            code.switches[0].dense.as_ptr(),
            copy.switches[0].dense.as_ptr()
        );
        copy.instrs[0] = Instr::PushInt(11);
        copy.spans.building()[0] = 20;
        copy.mapped_params[0] = 3;
        copy.handlers[0].catch = 0;
        copy.strict_sites[0] = (1, 2);
        copy.switches[0].dense[0] = 1;
        assert!(!std::rc::Rc::ptr_eq(&code.tables.0, &copy.tables.0));
        assert_eq!(code.instrs[0], Instr::PushInt(7));
        assert_eq!(code.spans.get(0), Some(3));
        assert_eq!(code.mapped_params[0], 0);
        assert_eq!(code.handlers[0].catch, 1);
        assert_eq!(code.strict_sites[0], (0, 1));
        assert_eq!(code.switches[0].dense[0], 0);
    }

    #[test]
    fn spans_narrow_within_64_kb_and_keep_rethrows() {
        let rethrow = crate::host::report::RETHROW;
        let mut near = Spans::Wide(vec![70_000, rethrow, 70_010, 135_534]);
        near.narrow();
        assert!(matches!(near, Spans::Narrow { base: 70_000, .. }));
        assert_eq!(
            near.iter().collect::<Vec<_>>(),
            [70_000, rethrow, 70_010, 135_534]
        );
        let mut far = Spans::Wide(vec![0, 65_535]);
        far.narrow();
        assert!(
            matches!(far, Spans::Wide(_)),
            "a distance of 65 535 is the rethrow's"
        );
        near.building().push(3);
        assert_eq!(near.get(4), Some(3), "widened again to be written");
    }

    #[test]
    fn sharing_keeps_child_ids_module_and_feedback_instance_local() {
        let mut code = Code::default();
        let first = crate::function::CodeId::from_raw(3);
        let second = crate::function::CodeId::from_raw(19);
        code.constants = vec![Constant::Function(first)];
        code.instrs = vec![Instr::PushConst(0), Instr::Return];
        code.module.set(12);
        code.invoked.set(4);
        code.caches
            .make(|| Box::new([std::cell::Cell::new(Cache::EMPTY)]));
        let copy = code.copied(StringId::NONE, &[(0, second)], true);
        assert!(std::rc::Rc::ptr_eq(&code.tables.0, &copy.tables.0));
        assert!(matches!(code.constants[0], Constant::Function(id) if id == first));
        assert!(matches!(copy.constants[0], Constant::Function(id) if id == second));
        assert_eq!(copy.module.get(), u32::MAX);
        assert_eq!(copy.invoked.get(), 0);
        copy.module.set(7);
        copy.invoked.set(20);
        copy.feed(&crate::heap::string::Strings::default(), true);
        copy.caches.set(0, Cache::EMPTY.with_literal_mask(0, 17));
        assert_eq!(code.module.get(), 12);
        assert_eq!(code.invoked.get(), 4);
        assert_eq!(code.caches.line(0).literal_mask(0), 0);
        assert_eq!(copy.caches.line(0).literal_mask(0), 17);
    }

    #[test]
    #[expect(
        clippy::field_reassign_with_default,
        reason = "these are DerefMut builder writes. Code has no such initializer fields"
    )]
    fn storage_ledger_counts_allocations_instead_of_references() {
        let mut code = Code::default();
        code.instrs = vec![Instr::Nop; 1024];
        code.strict_sites = vec![(0, 4); 8];
        let copy = code.copied(StringId::NONE, &[], true);
        let tables = code.tables.0.memory_parts().iter().sum::<usize>();
        let mut ledger = MemoryLedger::default();
        ledger.include(&code, false);
        ledger.include(&code, true);
        ledger.include(&copy, true);
        assert_eq!(ledger.storage.records, 2);
        assert_eq!(ledger.storage.cache_only_records, 1);
        assert_eq!(ledger.storage.tables, 1);
        assert_eq!(ledger.storage.logical_tables, 2 * tables);
        assert_eq!(ledger.storage.unique_tables, tables);
        assert_eq!(ledger.total(), code.memory() + copy.memory() - tables);
        let empty = Code::default();
        let mut builder = Code::default();
        assert!(std::rc::Rc::ptr_eq(&empty.tables.0, &builder.tables.0));
        builder.instrs.push(Instr::ReturnUndefined);
        assert!(
            empty.instrs.is_empty(),
            "the copy starts with no instructions"
        );
        assert!(!std::rc::Rc::ptr_eq(&empty.tables.0, &builder.tables.0));
    }

    #[test]
    fn an_instruction_is_eight_bytes() {
        // Two per cache line, and the operand is a field read rather than a decode. If this grows,
        // every program in the engine gets bigger and the dispatch loop gets slower.
        assert_eq!(size_of::<Instr>(), 8);
    }

    #[test]
    fn a_class_mask_takes_what_the_field_holds() {
        use crate::heap::shape::{Fit, Rep};
        use crate::value::Value;
        let values = [
            Value::int(3),
            Value::double(1.5),
            Value::NAN,
            Value::UNDEFINED,
            Value::NULL,
            Value::TRUE,
            Value::object(7),
            Value::string(9),
            Value::symbol(2),
            Value::bigint(4),
        ];
        for rep in [
            Rep::None,
            Rep::Smi,
            Rep::Number,
            Rep::Nullish,
            Rep::Object,
            Rep::ObjectOrNullish,
            Rep::Tagged,
        ] {
            let fit = Fit {
                rep,
                field_type: ShapeId::NONE,
            };
            for value in values {
                assert_eq!(
                    crate::heap::shape::fit_admits(fit.classes(), value),
                    rep.fits(value),
                    "{rep:?} {value:?}"
                );
            }
            // A typed field's objects are asked for their layout. Nothing else changes.
            if matches!(rep, Rep::Object | Rep::ObjectOrNullish) {
                let typed = Fit {
                    rep,
                    field_type: ShapeId::from_raw(5),
                };
                for value in values {
                    assert_eq!(
                        crate::heap::shape::fit_admits(typed.classes(), value),
                        rep.fits(value) && !value.is_object(),
                        "{rep:?} {value:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_store_line_asks_an_object_its_layout_only_where_the_field_names_one() {
        use crate::heap::shape::{Fit, Rep};
        use crate::value::Value;
        let typed = Fit {
            rep: Rep::ObjectOrNullish,
            field_type: ShapeId::from_raw(5),
        };
        let line = Cache::EMPTY.storing(true, typed);
        assert!(line.writable());
        assert_eq!(line.store_type(), ShapeId::from_raw(5));
        assert!(line.stores(Value::NULL, |_| unreachable!(
            "`null` is not asked its layout"
        )));
        assert!(line.stores(Value::object(1), |_| ShapeId::from_raw(5)));
        assert!(!line.stores(Value::object(1), |_| ShapeId::from_raw(6)));
        assert!(!line.stores(Value::int(1), |_| unreachable!(
            "a number is not asked its layout"
        )));
        let untyped = Cache::EMPTY.storing(
            true,
            Fit {
                rep: Rep::Object,
                field_type: ShapeId::NONE,
            },
        );
        assert_eq!(untyped.store_type(), ShapeId::NONE);
        assert!(untyped.stores(Value::object(1), |_| unreachable!(
            "an untyped field asks no layout"
        )));
        // Not writable, or nothing held yet, no write goes straight in.
        assert!(!Cache::EMPTY.storing(false, typed).writable());
        assert!(!Cache::EMPTY.storing(true, Fit::NONE).writable());
    }

    #[test]
    fn a_literal_line_keeps_a_byte_a_field() {
        let mut line = Cache::EMPTY;
        let mask = |slot: u32| u8::try_from(slot * 17 + 1).expect("small");
        for slot in 0..Cache::LITERAL_FIELDS {
            line = line.with_literal_mask(slot, mask(slot));
        }
        for slot in 0..Cache::LITERAL_FIELDS {
            assert_eq!(line.literal_mask(slot), mask(slot));
        }
        let line = line.with_literal_mask(3, 0);
        assert_eq!(line.literal_mask(3), 0);
        assert_eq!(line.literal_mask(2), mask(2));
        assert_eq!(line.literal_mask(4), mask(4));
        assert_eq!(
            Cache::EMPTY.literal_mask(0),
            0,
            "an unlearned line takes nothing"
        );
    }

    #[test]
    fn the_flags_are_a_set() {
        let flags = CodeFlags::STRICT.union(CodeFlags::ASYNC);
        assert!(flags.contains(CodeFlags::STRICT));
        assert!(flags.contains(CodeFlags::ASYNC));
        assert!(!flags.contains(CodeFlags::GENERATOR));
        assert!(flags.intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC)));
    }
}

#[cfg(test)]
pub(super) mod size {
    #[test]
    fn the_tables_are_the_size_they_are_meant_to_be() {
        assert_eq!(size_of::<super::Instr>(), 8);
        assert_eq!(size_of::<super::Cache>(), 32);
    }
}

/// A vacated code slot holds one shared empty body, releasing the real one at once.
///
/// Made once per thread, so vacating allocates nothing.
impl crate::heap::arena::Vacant for std::rc::Rc<Code> {
    fn vacate(&mut self) {
        thread_local! {
            static EMPTY: std::rc::Rc<Code> = std::rc::Rc::new(Code::default());
        }
        *self = EMPTY.with(std::rc::Rc::clone);
    }
}

/// The minor collections a callee noted now may die in ([`Code::forget_young_callees`]).
pub(super) const CALLEES_FRESH: u8 = 1;
