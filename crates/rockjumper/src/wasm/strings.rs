// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The JS string builtins (`wasm:js-string`), JavaScript strings used from wasm without a call.
//!
//! A module compiled with `builtins: ["js-string"]` gets these instead of its imports, so string
//! operations on `externref`s need no JavaScript call. They work on wasm's own values and fail with
//! a trap, which a `catch_all` does not catch.

use std::rc::Rc;

use crate::engine::Engine;
use crate::heap::string::StringId;
use crate::value::Value;

use super::runtime::Trap;
use super::types::{
    CompositeType, FieldType, FuncType, HeapType, RecGroup, RefType, StorageType, SubType, ValType,
};

/// The set's name in `builtins`, and the module name its imports are written with.
pub(crate) const SET: &str = "js-string";
pub(crate) const MODULE: &str = "wasm:js-string";

/// The thirteen builtins, in the order their numbers are.
const NAMES: [&str; 13] = [
    "cast",
    "test",
    "fromCharCodeArray",
    "intoCharCodeArray",
    "fromCharCode",
    "fromCodePoint",
    "charCodeAt",
    "codePointAt",
    "length",
    "concat",
    "substring",
    "equals",
    "compare",
];

/// A builtin's name, by its number.
#[must_use]
pub(crate) fn name(which: u8) -> &'static str {
    NAMES.get(usize::from(which)).copied().unwrap_or("?")
}

/// Which builtin an import names, if it names one.
#[must_use]
pub(crate) fn named(name: &str) -> Option<u8> {
    NAMES
        .iter()
        .position(|&candidate| candidate == name)
        .map(|at| at as u8)
}

/// Whether an import is answered by a builtin or a string constant.
///
/// Not by the imports object, so `WebAssembly.Module.imports` leaves it out.
#[must_use]
pub(crate) fn answered(options: &CompileOptions, module: &str, name: &str) -> bool {
    options.imported_strings.as_deref() == Some(module)
        || (options.js_string && module == MODULE && named(name).is_some())
}

/// A builtin's signature with its array type resolved.
///
/// `(array (mut i16))` in a group of its own is `array`.
fn signature(which: u8, array: u32) -> FuncType {
    let externref = ValType::Ref(RefType::EXTERNREF);
    let extern_ = ValType::Ref(RefType {
        nullable: false,
        heap: HeapType::Extern,
    });
    let chars = ValType::Ref(RefType {
        nullable: true,
        heap: HeapType::Concrete(array),
    });
    let i32 = ValType::I32;
    let (params, results) = match which {
        0 => (vec![externref], vec![extern_]),
        1 => (vec![externref], vec![i32]),
        2 => (vec![chars, i32, i32], vec![extern_]),
        3 => (vec![externref, chars, i32], vec![i32]),
        // The specification's text gives `fromCodePoint` an `externref` result. Its tests a
        // `(ref extern)`, which is what a module imports it as.
        4 | 5 => (vec![i32], vec![extern_]),
        6 | 7 => (vec![externref, i32], vec![i32]),
        8 => (vec![externref], vec![i32]),
        9 => (vec![externref, externref], vec![extern_]),
        10 => (vec![externref, i32, i32], vec![extern_]),
        _ => (vec![externref, externref], vec![i32]),
    };
    FuncType::new(params, results)
}

/// A builtin's type and signature in the store's numbers, interned as a module's would be.
///
/// So an import declared with that very type is the same type.
pub(crate) fn canonical_type(engine: &mut Engine, which: u8) -> (u32, FuncType) {
    let store = engine.wasm_mut();
    let array = SubType {
        is_final: true,
        supers: Box::new([]),
        composite: CompositeType::Array(FieldType {
            storage: StorageType::I16,
            mutable: true,
        }),
    };
    let array = store.intern_group(
        &RecGroup {
            first: 0,
            types: Box::new([array]),
        },
        &[],
    );
    // As a module would write it, the array is type 0 and the function type 1, each in a group of
    // its own.
    let declared = signature(which, 0);
    let function = SubType {
        is_final: true,
        supers: Box::new([]),
        composite: CompositeType::Func(declared),
    };
    let canonical = store.intern_group(
        &RecGroup {
            first: 1,
            types: Box::new([function]),
        },
        &[array],
    );
    (canonical, signature(which, array))
}

/// Which of each builtin's parameters are references, in order, for [`call`].
///
/// So a call from compiled code need not clone the signature.
const PARAMS: [&[bool]; 13] = [
    &[true],
    &[true],
    &[true, false, false],
    &[true, true, false],
    &[false],
    &[false],
    &[true, false],
    &[true, false],
    &[true],
    &[true, true],
    &[true, false, false],
    &[true, true],
    &[true, true],
];

/// Builtin `which`'s parameters, a reference `true`, [`PARAMS`].
#[must_use]
pub(crate) fn params(which: u8) -> &'static [bool] {
    PARAMS.get(usize::from(which)).copied().unwrap_or(&[])
}

/// Whether builtin `which` answers a reference rather than an `i32`.
#[must_use]
pub(crate) const fn answers_ref(which: u8) -> bool {
    matches!(which, 0 | 2 | 4 | 5 | 9 | 10)
}

/// What a string builtin was handed, off the stacks it lives on.
enum Arg {
    Num(u32),
    Ref(Value),
}

/// Runs builtin `which` on the arguments atop the two stacks, in their place.
///
/// # Errors
/// A trap, a non-string reference where a string is wanted, a null array, an index past the end.
pub(crate) fn call(engine: &mut Engine, which: u8, nums: &mut Vec<u64>) -> Result<(), Trap> {
    let mut args: smallvec::SmallVec<[Arg; 3]> = smallvec::SmallVec::new();
    for &is_ref in params(which).iter().rev() {
        args.push(if is_ref {
            Arg::Ref(engine.wasm_mut().refs.pop().unwrap_or(Value::NULL))
        } else {
            Arg::Num(nums.pop().unwrap_or(0) as u32)
        });
    }
    args.reverse();
    let number = |at: usize| match args.get(at) {
        Some(Arg::Num(value)) => *value,
        _ => 0,
    };
    let reference = |at: usize| match args.get(at) {
        Some(Arg::Ref(value)) => *value,
        _ => Value::NULL,
    };
    let answer = match which {
        // cast
        0 => Answer::Ref(Value::string(string(reference(0))?.raw())),
        TEST => Answer::Num(u32::from(reference(0).is_string())),
        // fromCharCodeArray, a range of the array, which is an array's bounds to break
        // (`WasmStringNewWtf16Array`).
        2 => {
            let (array, start, end) = (reference(0), number(1), number(2));
            let length = super::gc::length(engine, array)?;
            if start > end || end > length {
                return Err(Trap::ArrayOutOfBounds);
            }
            // An array may hold a few more units than a string may, refused as `concat` refuses.
            if end - start > crate::heap::string::MAX_LENGTH {
                return Err(Trap::OutOfMemory);
            }
            let mut units = Vec::with_capacity((end - start) as usize);
            for at in start..end {
                units.push(super::gc::element_bits(engine, array, at)? as u16);
            }
            Answer::Ref(Value::string(engine.strings.from_units(&units).raw()))
        }
        // intoCharCodeArray, the string first, then the array, whose bounds the copy must stay in
        // (`WebAssemblyStringToWtf16Array`, `WasmStringEncodeWtf16Array`).
        3 => {
            let (array, start) = (reference(1), number(2));
            let text = string(reference(0))?;
            let length = super::gc::length(engine, array)?;
            let units = engine.strings.to_units(text);
            if u64::from(start) + units.len() as u64 > u64::from(length) {
                return Err(Trap::ArrayOutOfBounds);
            }
            for (at, &unit) in units.iter().enumerate() {
                super::gc::set_element_bits(engine, array, start + at as u32, u64::from(unit))?;
            }
            Answer::Num(units.len() as u32)
        }
        // fromCharCode
        4 => Answer::Ref(Value::string(
            engine.strings.from_unit(number(0) as u16).raw(),
        )),
        // fromCodePoint
        5 => {
            let point = number(0);
            if point > 0x10_ffff {
                return Err(Trap::InvalidCodePoint(point));
            }
            Answer::Ref(Value::string(engine.strings.from_code_point(point).raw()))
        }
        CHAR_CODE_AT => Answer::Num(char_code_at(engine, reference(0), number(1))?),
        // codePointAt
        7 => {
            let (text, at) = (reference(0), number(1));
            let unit = char_code_at(engine, text, at)? as u16;
            Answer::Num(code_point_at(engine, string(text)?, at, unit))
        }
        LENGTH => Answer::Num(length(engine, reference(0))?),
        CONCAT => Answer::Ref(concat(engine, reference(0), reference(1))?),
        // substring
        10 => {
            let (text, start, end) = (string(reference(0))?, number(1), number(2));
            let length = engine.strings.len_of(text);
            if start > end || start > length {
                Answer::Ref(Value::string(engine.strings.from_units(&[]).raw()))
            } else {
                Answer::Ref(Value::string(
                    engine.strings.substring(text, start, end.min(length)).raw(),
                ))
            }
        }
        EQUALS => Answer::Num(equals(engine, reference(0), reference(1))?),
        // compare
        _ => {
            let (first, second) = (string(reference(0))?, string(reference(1))?);
            Answer::Num(match engine.compare_strings(first, second) {
                std::cmp::Ordering::Less => u32::MAX,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            })
        }
    };
    match answer {
        Answer::Num(value) => nums.push(u64::from(value)),
        Answer::Ref(value) => engine.wasm_mut().refs.push(value),
    }
    Ok(())
}

/// What a builtin answers.
enum Answer {
    Num(u32),
    Ref(Value),
}

/// `UnwrapString`, a string, or a trap. The number of `test` among the builtins ([`NAMES`]).
pub(crate) const TEST: u8 = 1;
/// `charCodeAt`'s.
pub(crate) const CHAR_CODE_AT: u8 = 6;
/// `length`'s.
pub(crate) const LENGTH: u8 = 8;
/// `concat`'s.
pub(crate) const CONCAT: u8 = 9;
/// `equals`'.
pub(crate) const EQUALS: u8 = 11;

/// `length`, of a string, which nothing else is.
///
/// # Errors
/// The cast's trap, for anything but a string.
pub(crate) fn length(engine: &Engine, text: Value) -> Result<u32, Trap> {
    Ok(engine.strings.len_of(string(text)?))
}

/// `charCodeAt`, the unit at an index inside the string.
///
/// # Errors
/// The cast's trap, for anything but a string. The string's bounds.
pub(crate) fn char_code_at(engine: &mut Engine, text: Value, at: u32) -> Result<u32, Trap> {
    engine
        .strings
        .unit_at(string(text)?, at)
        .map(u32::from)
        .ok_or(Trap::StringOutOfBounds)
}

/// `concat` of two strings.
///
/// # Errors
/// The cast's trap, for anything but two strings. Out of memory.
pub(crate) fn concat(engine: &mut Engine, first: Value, second: Value) -> Result<Value, Trap> {
    let joined = engine
        .strings
        .concat(string(first)?, string(second)?)
        .ok_or(Trap::OutOfMemory)?;
    Ok(Value::string(joined.raw()))
}

/// `equals`, null is allowed, and equal to null.
///
/// # Errors
/// The cast's trap, for anything but a string or null.
pub(crate) fn equals(engine: &mut Engine, first: Value, second: Value) -> Result<u32, Trap> {
    for value in [first, second] {
        if value != Value::NULL && !value.is_string() {
            return Err(Trap::CastFailure);
        }
    }
    let equal = match (first.is_string(), second.is_string()) {
        (true, true) => engine.strings.equals(
            StringId::from_raw(first.as_handle()),
            StringId::from_raw(second.as_handle()),
        ),
        (false, false) => true,
        _ => false,
    };
    Ok(u32::from(equal))
}

fn string(value: Value) -> Result<StringId, Trap> {
    if value.is_string() {
        Ok(StringId::from_raw(value.as_handle()))
    } else {
        Err(Trap::CastFailure)
    }
}

/// `String.prototype.codePointAt`, at an index known to be in the string.
fn code_point_at(engine: &mut Engine, text: StringId, at: u32, unit: u16) -> u32 {
    if (0xd800..0xdc00).contains(&unit)
        && let Some(next) = engine.strings.unit_at(text, at + 1)
        && (0xdc00..0xe000).contains(&next)
    {
        return 0x10000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(next) - 0xdc00);
    }
    u32::from(unit)
}

/// The options a module was compiled with that change what it imports.
#[derive(Clone, Debug, Default)]
pub(crate) struct CompileOptions {
    /// Whether `builtins` named `js-string`.
    pub(crate) js_string: bool,
    /// `importedStringConstants`, the module name whose imports are string constants.
    pub(crate) imported_strings: Option<Rc<str>>,
}
