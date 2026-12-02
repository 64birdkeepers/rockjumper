// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a function object holds beyond its properties.
//!
//! A JavaScript function is compiled code and its scope, an arena slot and two handles, since
//! making one is the commonest allocation. A native is a Rust function pointer, and a bound
//! function a target, a `this` and arguments. The state lives in its own arena, so other objects do
//! not pay for the widest variant.

use crate::heap::arena::Id;
use crate::heap::object::ObjectId;
use crate::heap::string::StringId;
use crate::value::Value;

/// A built-in numeric operation that can be performed without its native call boundary.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Arithmetic {
    /// Which operation, one of the kinds below, saying whether the machine has an instruction.
    pub kind: u32,
    /// The one-argument numeric operation, C-callable for compiled bodies without an instruction.
    pub unary: Option<rockjumper_jit::jit_fn!(fn(f64) -> f64)>,
}

impl Arithmetic {
    /// `Math.sqrt(x)`.
    pub(crate) const SQRT: u32 = 0;
    /// `Math.floor(x)`.
    pub(crate) const FLOOR: u32 = 1;
    /// `Math.ceil(x)`.
    pub(crate) const CEIL: u32 = 2;
    /// `Math.trunc(x)`.
    pub(crate) const TRUNC: u32 = 3;
    /// `Math.abs(x)`.
    pub(crate) const ABS: u32 = 4;
    /// `Math.max(x, y)` of two numbers.
    pub const MAX: u32 = 5;
    /// `Math.min(x, y)` of two numbers.
    pub const MIN: u32 = 6;
    /// `Math.pow(x, y)` of two numbers.
    pub(crate) const POW: u32 = 7;
    /// Any other `Math` function of one number, `sin`, `log`, by calling [`Arithmetic::unary`].
    pub const UNARY: u32 = 8;
    /// `Number(...)` without construction, only the first argument is converted.
    pub const NUMBER: u32 = 9;
    /// `Math.imul(x, y)`, truncate two numbers to thirty-two bits and multiply with wrapping.
    pub(crate) const IMUL: u32 = 10;
    /// `parseInt(x)` with a number in hand and no radix.
    pub(crate) const PARSE_INT: u32 = 11;
    /// `Array.isArray(x)`, the object's own kind tag, but a proxy answering for its target.
    pub(crate) const IS_ARRAY: u32 = 12;
    /// `Number.isInteger(x)`, asked of the argument's bits, which run nothing.
    pub(crate) const IS_INTEGER: u32 = 13;
    /// `isNaN(x)` and `isFinite(x)` of `ToNumber(x)`, inlined where the site met only numbers.
    pub(crate) const IS_NAN: u32 = 14;
    pub(crate) const IS_FINITE: u32 = 15;
    /// `Number.isNaN(x)` and `Number.isFinite(x)`, converting nothing.
    pub(crate) const NUMBER_IS_NAN: u32 = 16;
    pub(crate) const NUMBER_IS_FINITE: u32 = 17;
    /// `Object.is(x, y)`, `SameValue`, written out as one comparison.
    pub(crate) const OBJECT_IS: u32 = 18;
    /// `Math.random()`, the engine's generator drawn by compiled code with no native call.
    pub(crate) const RANDOM: u32 = 19;
    /// `Math.hypot(x, y)` of two numbers, by a C-callable function with no native frame.
    pub(crate) const HYPOT: u32 = 20;
    /// One of node's `util.types` checks, its number in the low byte ([`crate::host::TypeTest`]).
    pub(crate) const TYPE_TEST: u32 = 1 << 8;
    /// The kinds below answer from their arguments alone.
    ///
    /// The interpreter's own call path leaves a call of one to the general path.
    pub(crate) const FROM_ARGUMENTS: u32 = Self::PARSE_INT;
}

/// A handle to a compiled function body.
pub type CodeId = Id<std::rc::Rc<crate::bytecode::Code>>;

/// What a native function is, it takes the engine, a `this`, and the arguments.
///
/// The `Result` is the completion, `Err` carrying the thrown value, so `?` propagates an
/// exception as the specification's `?` does.
pub type NativeFn = fn(&mut crate::Engine, Value, &[Value]) -> Result<Value, Value>;

/// What a native may change, for side-effect-free evaluation.
///
/// See [`Engine::eval_without_side_effects`]. `Any` unless installed as another, so an
/// unconsidered built-in is refused.
///
/// [`Engine::eval_without_side_effects`]: crate::Engine::eval_without_side_effects
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum Effects {
    /// It may change anything, a watched evaluation that calls it is refused.
    #[default]
    Any,
    /// It changes nothing that was there before, only reading or making something new.
    None,
    /// It changes only its receiver, let through where the evaluation made the receiver.
    Receiver,
}

/// How a function runs.
#[derive(Debug)]
#[repr(u32)]
#[non_exhaustive]
pub enum FunctionKind {
    /// Compiled JavaScript.
    Js {
        /// The body.
        code: CodeId,
        /// The object `super` looks at, the defining class's or literal's prototype.
        home: ObjectId,
    },
    /// A Rust function.
    Native {
        /// What it may change ([`Effects`]), first, in the bytes before the first pointer.
        effects: Effects,
        /// What `f(…)` does.
        call: NativeFn,
        /// What `new f(…)` does, or `None` if the function is not a constructor.
        construct: Option<NativeFn>,
        /// The host closure a host function runs, its slot in the engine's table.
        ///
        /// See [`host::native`]. Given back when the state dies, `None` for the engine's
        /// own.
        ///
        /// [`host::native`]: crate::host::native
        host: Option<u32>,
    },
    /// `f.bind(x, 1)`.
    Bound {
        /// What is called in the end.
        target: ObjectId,
        /// The `this` it is called with.
        this: Value,
        /// The arguments put in front of the caller's.
        args: Box<[Value]>,
    },
}

// What the compiled way into a bound function reads of its state (`rockjumper_jit::layout`).
const _: () = {
    use rockjumper_jit::layout as contract;
    assert!(
        core::mem::offset_of!(FunctionKind, Bound.target) == contract::FUNCTION_BOUND_TARGET,
        "compiled code finds `FunctionKind::Bound.target` at byte contract::FUNCTION_BOUND_TARGET"
    );
    assert!(
        core::mem::offset_of!(FunctionKind, Bound.this) == contract::FUNCTION_BOUND_THIS,
        "compiled code finds `FunctionKind::Bound.this` at byte contract::FUNCTION_BOUND_THIS"
    );
    assert!(
        core::mem::offset_of!(FunctionKind, Bound.args) == contract::FUNCTION_BOUND_VALUES,
        "compiled code finds `FunctionKind::Bound.args` at byte contract::FUNCTION_BOUND_VALUES"
    );
    assert!(
        core::mem::offset_of!(FunctionKind, Bound.args) + 8 == contract::FUNCTION_BOUND_ARGS,
        "compiled code relies on the contract's `FUNCTION_BOUND_ARGS`"
    );
    assert!(
        core::mem::offset_of!(FunctionKind, Native.call) == contract::FUNCTION_NATIVE_CALL,
        "compiled code finds `FunctionKind::Native.call` at byte contract::FUNCTION_NATIVE_CALL"
    );
};

/// A function's state.
///
/// `repr(C)` at the offsets `rockjumper_jit::layout` names, so compiled code finds code and scope
/// directly.
#[derive(Debug)]
#[repr(C)]
#[non_exhaustive]
pub struct FunctionState {
    /// How it runs.
    pub kind: FunctionKind,
    /// The numeric operation this function implements, including `Math` and `Number`.
    ///
    /// So a numeric call is one instruction, not a full native call. It belongs to the function
    /// object, so replacing `Math.sqrt` replaces it too.
    pub arithmetic: Option<Arithmetic>,
    /// Which realm made it, for its errors, its `new` and its sloppy `this`.
    pub realm: u32,
    /// For a class constructor, its instances' members other than fields, and computed field keys.
    ///
    /// On the state rather than [`FunctionKind::Js`], since a constructor-less derived class gets a
    /// native one.
    pub fields: ObjectId,
    /// For a class with instance fields, the function defining them all on an instance.
    ///
    /// Called first by a base constructor, or as `super()` returns for a derived one.
    pub initializer: ObjectId,
    /// What `this` means inside it.
    pub this_mode: ThisMode,
    /// Whether `new` may be used on it.
    pub constructor: ConstructorKind,
    /// Whether `fields` holds any private method or accessor, which only the engine installs.
    pub(crate) private_methods: bool,
    /// Whether calling this native needs none of the usual call boundary.
    ///
    /// A leaf allocates nothing, calls no JavaScript, enters no realm and pushes no root, set only
    /// from `mark_leaf`'s list.
    pub leaf: bool,
    /// A native's name as it was made, `[[InitialName]]`, which its source text names whatever its
    /// `name` property became, none for a function of JavaScript or a bound one.
    ///
    /// Written only as the state is made, with the string its `name` property is given then, so the
    /// string is never younger than the state.
    pub(crate) initial_name: StringId,
}

impl FunctionState {
    /// What the state holds outside its arena slot, a bound function's arguments.
    #[must_use]
    pub(crate) fn memory_outside(&self) -> usize {
        match &self.kind {
            FunctionKind::Bound { args, .. } => args.len() * size_of::<Value>(),
            _ => 0,
        }
    }

    /// A copy of a bytecode function's state, for a closure that gets its own.
    ///
    /// See [`Engine::own_state`].
    ///
    /// [`Engine::own_state`]: crate::engine::Engine::own_state
    #[must_use]
    pub(crate) fn copy_of_js(&self) -> Self {
        let kind = match self.kind {
            FunctionKind::Js { code, home } => FunctionKind::Js { code, home },
            _ => FunctionKind::Js {
                code: CodeId::NONE,
                home: ObjectId::NONE,
            },
        };
        Self {
            kind,
            arithmetic: self.arithmetic,
            realm: self.realm,
            fields: self.fields,
            initializer: self.initializer,
            this_mode: self.this_mode,
            constructor: self.constructor,
            private_methods: self.private_methods,
            leaf: self.leaf,
            initial_name: StringId::NONE,
        }
    }
}

/// The heap contract, proved for function records (`rockjumper_jit::layout`).
///
/// Generated code's, so a target of another pointer width (`wasm32`) generates none.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use rockjumper_jit::layout as contract;
    use std::mem::offset_of;
    assert!(
        size_of::<FunctionState>() == contract::FUNCTION_SIZE,
        "compiled code lays `FunctionState` out in contract::FUNCTION_SIZE bytes"
    );
    assert!(
        offset_of!(FunctionState, kind) == contract::FUNCTION_KIND,
        "compiled code finds `FunctionState::kind` at byte contract::FUNCTION_KIND"
    );
    assert!(
        offset_of!(FunctionState, kind) + offset_of!(FunctionKind, Js.code)
            == contract::FUNCTION_CODE,
        "compiled code relies on the contract's `FUNCTION_CODE`"
    );
    assert!(
        offset_of!(FunctionState, realm) == contract::FUNCTION_REALM,
        "compiled code finds `FunctionState::realm` at byte contract::FUNCTION_REALM"
    );
    assert!(
        offset_of!(FunctionState, initializer) == contract::FUNCTION_INITIALIZER,
        "compiled code finds `FunctionState::initializer` at byte contract::FUNCTION_INITIALIZER"
    );
    assert!(
        offset_of!(FunctionState, constructor) == contract::FUNCTION_CONSTRUCTOR,
        "compiled code finds `FunctionState::constructor` at byte contract::FUNCTION_CONSTRUCTOR"
    );
    assert!(
        offset_of!(FunctionState, private_methods) == contract::FUNCTION_PRIVATE_METHODS,
        "compiled code finds `FunctionState::private_methods` at byte contract::FUNCTION_PRIVATE_METHODS"
    );
    assert!(
        ConstructorKind::Base as u8 == contract::CONSTRUCTOR_BASE,
        "compiled code relies on the contract's `CONSTRUCTOR_BASE`"
    );
    assert!(
        ConstructorKind::ClassBase as u8 == contract::CONSTRUCTOR_CLASS_BASE,
        "compiled code relies on the contract's `CONSTRUCTOR_CLASS_BASE`"
    );
    assert!(
        ConstructorKind::Derived as u8 == contract::CONSTRUCTOR_DERIVED,
        "compiled code relies on the contract's `CONSTRUCTOR_DERIVED`"
    );
};

/// What `this` is inside a function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ThisMode {
    /// Whatever the caller passed, coerced to an object and defaulting to the global.
    Global,
    /// Whatever the caller passed, untouched, including `undefined`.
    Strict,
    /// No `this` of its own, an arrow reading the enclosing function's as a captured binding.
    Lexical,
}

/// Whether and how a function may be constructed.
///
/// A byte compiled code reads (`layout::FUNCTION_CONSTRUCTOR`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum ConstructorKind {
    /// `new f()` throws, an arrow, a method, a getter, a generator.
    None,
    /// An ordinary function, `this` is made before the body runs.
    Base,
    /// A base class, refusing to be called without `new`.
    ClassBase,
    /// A native building its own instance, so nothing is made before it runs.
    ///
    /// As `new Promise(1)` throws before reading `new.target.prototype`. It gets `undefined` as
    /// `this`.
    SelfBuilding,
    /// A derived class constructor, `this` does not exist until `super()` returns.
    Derived,
    /// The one a derived class gets when it writes none, `constructor(...args) { super(...args) }`.
    ///
    /// Its own kind rather than a compiled body, as there is no source text to compile.
    DefaultDerived,
}

impl ConstructorKind {
    /// Whether `new` is the only way to run it, as for a class constructor.
    #[inline]
    #[must_use]
    pub(crate) const fn is_class(self) -> bool {
        matches!(self, Self::ClassBase | Self::Derived | Self::DefaultDerived)
    }
}

/// A handle to one.
pub(crate) type FunctionId = Id<FunctionState>;

/// A vacated function state, a body-less function owning nothing.
///
/// So `Vacant::INERT` lets `crate::heap::arena::Arena::alloc_reused` reuse a slot without a call.
impl crate::heap::arena::Vacant for FunctionState {
    fn vacate(&mut self) {
        self.kind = FunctionKind::Js {
            code: CodeId::NONE,
            home: ObjectId::NONE,
        };
        self.fields = ObjectId::NONE;
        self.initializer = ObjectId::NONE;
        self.private_methods = false;
        self.arithmetic = None;
    }
    const INERT: bool = true;
}

#[cfg(test)]
mod tests {
    use rockjumper_jit::layout as contract;

    use super::*;

    /// The `N` bytes `at` bytes into a state, where the layout constants put a field.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn bytes<const N: usize>(kind: &FunctionKind, at: usize) -> [u8; N] {
        let mut held = [0u8; N];
        // SAFETY: `at..at + N` is inside `kind`, and every caller names a field there.
        unsafe {
            std::ptr::copy_nonoverlapping(
                std::ptr::from_ref(kind).cast::<u8>().add(at),
                held.as_mut_ptr(),
                N,
            );
        };
        held
    }

    #[test]
    fn a_bound_function_is_what_compiled_code_reads() {
        for count in [0usize, 1, 3, 9] {
            let kind = FunctionKind::Bound {
                target: ObjectId::from_raw(77),
                this: Value::int(5),
                args: vec![Value::UNDEFINED; count].into(),
            };
            assert_eq!(
                u32::from_ne_bytes(bytes(&kind, 0)),
                contract::FUNCTION_BOUND
            );
            assert_eq!(
                u32::from_ne_bytes(bytes(&kind, contract::FUNCTION_BOUND_TARGET)),
                77
            );
            assert_eq!(
                u64::from_ne_bytes(bytes(&kind, contract::FUNCTION_BOUND_THIS)),
                Value::int(5).bits()
            );
            assert_eq!(
                usize::from_ne_bytes(bytes(&kind, contract::FUNCTION_BOUND_ARGS)),
                count
            );
            // Where the arguments are, which the thunk copies from, a boxed slice's first word.
            let FunctionKind::Bound { args, .. } = &kind else {
                unreachable!("made a bound function")
            };
            assert_eq!(
                usize::from_ne_bytes(bytes(&kind, contract::FUNCTION_BOUND_VALUES)),
                args.as_ptr() as usize
            );
        }
        let js = FunctionKind::Js {
            code: CodeId::from_raw(3),
            home: ObjectId::NONE,
        };
        assert_eq!(u32::from_ne_bytes(bytes(&js, 0)), contract::FUNCTION_JS);
        let call: NativeFn = crate::builtins::function::function_prototype_call;
        let native = FunctionKind::Native {
            effects: Effects::None,
            call,
            construct: None,
            host: None,
        };
        assert_eq!(
            u32::from_ne_bytes(bytes(&native, 0)),
            contract::FUNCTION_NATIVE
        );
        assert_eq!(
            usize::from_ne_bytes(bytes(&native, contract::FUNCTION_NATIVE_CALL)),
            call as *const () as usize
        );
    }
}
