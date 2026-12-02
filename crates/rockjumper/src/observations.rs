// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Operand observations shared by interpreter and compiled runtime paths.
//!
//! Classification reads tags only, it neither coerces values nor calls JavaScript, including when
//! an operation throws.
use crate::Value;
use crate::bytecode::Code;

#[inline(always)]
pub(crate) fn operands(left: Value, right: Value) -> u8 {
    let kind = |value: Value| {
        if value.is_int() {
            0
        } else if value.is_number() {
            Code::SAW_DOUBLE
        } else if value.is_nullish() || value.is_bool() {
            Code::SAW_ODDBALL
        } else if value.is_string() {
            Code::SAW_OTHER
        } else if value.is_bigint() {
            Code::SAW_OTHER | Code::SAW_NON_STRING
        } else {
            Code::SAW_OTHER | Code::SAW_NON_STRING | Code::SAW_NOT_BIGINT
        }
    };
    kind(left)
        | kind(right)
        | if left.is_string() {
            Code::SAW_TEXT_LEFT
        } else {
            0
        }
        | if right.is_string() {
            Code::SAW_TEXT_RIGHT
        } else {
            0
        }
}

#[inline(always)]
pub(crate) fn addition(left: Value, right: Value) -> u8 {
    if left.is_number() && right.is_number() {
        return if left.is_int() && right.is_int() {
            0
        } else {
            Code::SAW_DOUBLE
        };
    }
    let numeric = |value: Value| value.is_number() || value.is_nullish() || value.is_bool();
    Code::SAW_OTHER
        | match (left.is_string(), right.is_string()) {
            (true, true) => Code::SAW_JOIN,
            (true, false) if right.is_number() => Code::SAW_STRING_LEFT,
            (false, true) if left.is_number() => Code::SAW_STRING_RIGHT,
            _ if left.is_bigint() && right.is_bigint() => Code::SAW_MIXED | Code::SAW_MIXED_VALUE,
            _ if numeric(left) && numeric(right) => Code::SAW_MIXED | Code::SAW_NOT_BIGINT,
            _ => Code::SAW_MIXED | Code::SAW_NOT_BIGINT | Code::SAW_MIXED_VALUE,
        }
}

#[inline(always)]
pub(crate) fn strict(left: Value, right: Value, strings: &crate::heap::string::Strings) -> u8 {
    let content = |value: Value| value.is_number() || value.is_string() || value.is_bigint();
    let loose = |value: Value| {
        content(value)
            && !(value.is_string()
                && strings.is_canonical(crate::heap::string::StringId::from_raw(value.as_handle())))
    };
    (if content(left) {
        Code::SAW_LEFT_VALUE
    } else {
        0
    }) | (if content(right) {
        Code::SAW_RIGHT_VALUE
    } else {
        0
    }) | (if loose(left) { Code::SAW_LEFT_LOOSE } else { 0 })
        | (if loose(right) {
            Code::SAW_RIGHT_LOOSE
        } else {
            0
        })
        | if !(left.is_number() && right.is_number()) {
            Code::SAW_OTHER
        } else if !(left.is_int() && right.is_int()) {
            Code::SAW_DOUBLE
        } else {
            0
        }
}

/// What [`strict`] answers for two integers compared loosely, no double among them.
///
/// For a handler that just saw two integers to note without classifying them again.
pub(crate) const STRICT_INTEGERS: u8 =
    Code::SAW_LEFT_VALUE | Code::SAW_RIGHT_VALUE | Code::SAW_LEFT_LOOSE | Code::SAW_RIGHT_LOOSE;

#[inline(always)]
pub(crate) fn loose(left: Value, right: Value) -> u8 {
    let reference = |value: Value| value.is_object() || value.is_nullish();
    if left.is_number() && right.is_number() {
        if left.is_int() && right.is_int() {
            0
        } else {
            Code::SAW_DOUBLE
        }
    } else if reference(left) && reference(right) {
        Code::SAW_REFERENCE
    } else if left.is_symbol() && right.is_symbol() {
        Code::SAW_SYMBOLS
    } else if left.is_string() && right.is_string() {
        Code::SAW_OTHER
    } else if left.is_string() && right.is_nullish() || left.is_nullish() && right.is_string() {
        Code::SAW_OTHER | Code::SAW_NOT_TEXT
    } else {
        Code::SAW_OTHER | Code::SAW_NOT_TEXT | Code::SAW_COERCED
    }
}

#[inline(always)]
pub(crate) fn numeric(value: Value) -> u8 {
    if value.is_int() {
        0
    } else if value.is_number() {
        Code::SAW_DOUBLE
    } else {
        Code::SAW_OTHER
    }
}

#[cfg(test)]
mod tests {
    use super::{STRICT_INTEGERS, strict};
    use crate::{Engine, Value};

    #[test]
    fn two_integers_are_classified_as_the_constant_says() {
        let engine = Engine::new();
        for (left, right) in [(0, 0), (3, -4), (i32::MIN, i32::MAX)] {
            assert_eq!(
                strict(Value::int(left), Value::int(right), &engine.strings),
                STRICT_INTEGERS
            );
        }
    }
}
