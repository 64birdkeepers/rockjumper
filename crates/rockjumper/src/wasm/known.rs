// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Imports known by what they are, well-known imports.
//!
//! An import such as `Function.prototype.call.bind(Number.prototype.toString)` or a `Math` function
//! is answered without a call. It is decided once at instantiation by the function's identity and
//! signature, so a program that replaced the method first gets its own.

use crate::engine::Engine;
use crate::function::{Arithmetic, FunctionKind};
use crate::heap::object::ObjectData;
use crate::value::Value;

use super::runtime::{FuncKind, Trap};
use super::types::{FuncType, HeapType, RefType, ValType};

/// The first number of a known import's [`FuncEntry::builtin`].
///
/// Past the js-string builtins' (`builtin - 1` names one of those).
///
/// [`FuncEntry::builtin`]: super::runtime::FuncEntry::builtin
pub(crate) const FIRST: u8 = 0x40;
/// `Function.prototype.call.bind(Number.prototype.toString)` of an `i32` or `f64`.
///
/// With an `i32` radix where given.
const NUMBER_TO_STRING: u8 = FIRST;
/// A `Math` function of one `f64` ([`Arithmetic::unary`]).
const MATH_UNARY: u8 = FIRST + 1;
/// `Math.pow` of two `f64`s.
const MATH_POW: u8 = FIRST + 2;

/// What import `callable` of type `signature` is known as, or zero.
pub(crate) fn recognize(engine: &Engine, callable: Value, signature: &FuncType) -> u8 {
    if !callable.is_object() {
        return 0;
    }
    let ObjectData::Function { state, .. } = *engine
        .objects
        .get(crate::heap::object::ObjectId::from_raw(
            callable.as_handle(),
        ))
        .data()
    else {
        return 0;
    };
    let held = engine.functions.get(state);
    let doubles = |count: usize| {
        signature.params.len() == count
            && signature.params.iter().all(|&kind| kind == ValType::F64)
            && signature.results[..] == [ValType::F64]
    };
    if let Some(arithmetic) = held.arithmetic {
        return if arithmetic.unary.is_some() && doubles(1) {
            MATH_UNARY
        } else if arithmetic.kind == Arithmetic::POW && doubles(2) {
            MATH_POW
        } else {
            0
        };
    }
    let FunctionKind::Bound {
        target,
        this,
        ref args,
    } = held.kind
    else {
        return 0;
    };
    let bound = target == engine.realm.function_call
        && this == Value::object(engine.realm.number_to_string.raw())
        && args.is_empty();
    let numbers = matches!(
        signature.params[..],
        [ValType::I32 | ValType::F64] | [ValType::I32 | ValType::F64, ValType::I32]
    );
    let string = matches!(
        signature.results[..],
        [ValType::Ref(RefType {
            heap: HeapType::Extern,
            ..
        })]
    );
    if bound && numbers && string {
        NUMBER_TO_STRING
    } else {
        0
    }
}

/// What known import `func`, `which`, answers for the words `args`.
///
/// Its one result's word, an `f64`'s bits or a string's value.
///
/// # Errors
/// The `RangeError` of a radix outside 2 to 36, as the call would throw.
pub(crate) fn answer(
    engine: &mut Engine,
    func: u32,
    which: u8,
    args: [u64; 2],
) -> Result<u64, Trap> {
    let entry = &engine.wasm().funcs[func as usize];
    match which {
        NUMBER_TO_STRING => {
            let value = if entry.signature.params[0] == ValType::I32 {
                f64::from(args[0] as u32 as i32)
            } else {
                f64::from_bits(args[0])
            };
            let radix = if entry.signature.params.len() == 2 {
                Value::int(args[1] as u32 as i32)
            } else {
                Value::UNDEFINED
            };
            crate::builtins::number::number_to_string(engine, value, radix)
                .map(Value::bits)
                .map_err(Trap::Host)
        }
        MATH_POW => {
            Ok(crate::vm::js_pow(f64::from_bits(args[0]), f64::from_bits(args[1])).to_bits())
        }
        _ => {
            let FuncKind::Host { callable } = entry.kind else {
                return Err(Trap::Unreachable);
            };
            let ObjectData::Function { state, .. } = *engine
                .objects
                .get(crate::heap::object::ObjectId::from_raw(
                    callable.as_handle(),
                ))
                .data()
            else {
                return Err(Trap::Unreachable);
            };
            let unary = engine
                .functions
                .get(state)
                .arithmetic
                .and_then(|arithmetic| arithmetic.unary)
                .ok_or(Trap::Unreachable)?;
            Ok(unary(f64::from_bits(args[0])).to_bits())
        }
    }
}

/// Whether known import `which` answers a reference, the string, rather than a number.
pub(crate) const fn answers_ref(which: u8) -> bool {
    which == NUMBER_TO_STRING
}

/// A known import's name, for `ROCKJUMPER_WASM_COUNT_CALLS`.
pub(crate) const fn name(which: u8) -> &'static str {
    match which {
        NUMBER_TO_STRING => "Number.prototype.toString",
        MATH_POW => "Math.pow",
        _ => "Math, of one number",
    }
}
