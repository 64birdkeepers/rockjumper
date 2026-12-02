// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Number`, `Boolean`, and their prototypes.

use std::fmt::Write as _;

use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::message::Message;
use crate::value::Value;
use crate::{JsResult, numeric};

pub(super) fn install(engine: &mut Engine) {
    let object_prototype = engine.realm.object_prototype;

    // Number
    let prototype = engine.new_object(object_prototype);
    *engine.objects.get_mut(prototype).data_mut() = ObjectData::Primitive(Value::int(0));
    engine.realm.number_prototype = prototype;

    engine.realm.number_to_string =
        engine.free_method(prototype, "toString", 1, |engine, this, args| {
            let value = this_number(engine, this, "Number.prototype.toString")?;
            number_to_string(engine, value, Engine::arg(args, 0))
        });
    engine.free_method(prototype, "toLocaleString", 0, |engine, this, args| {
        // `Number.prototype.toLocaleString` is `Intl.NumberFormat` built and used once, so the two
        // always agree.
        let value = this_number(engine, this, "Number.prototype.toLocaleString")?;
        let text = crate::builtins::intl::number::to_locale_string(
            engine,
            Value::number(value),
            Engine::arg(args, 0),
            Engine::arg(args, 1),
        )?;
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "valueOf", 0, |engine, this, _| {
        Ok(Value::number(this_number(
            engine,
            this,
            "Number.prototype.valueOf",
        )?))
    });
    engine.free_method(prototype, "toFixed", 1, |engine, this, args| {
        let value = this_number(engine, this, "Number.prototype.toFixed")?;
        let digits = engine.to_integer_or_infinity(Engine::arg(args, 0))?;
        if !(0.0..=100.0).contains(&digits) {
            return engine.throw_range_error(Message::NumberFormatRange, &["toFixed() digits"]);
        }
        if !value.is_finite() || value.abs() >= 1e21 {
            return Ok(engine.string_value(numeric::DecimalBuffer::new().format(value)));
        }
        let text = fixed(value, digits as usize);
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "toExponential", 1, |engine, this, args| {
        let value = this_number(engine, this, "Number.prototype.toExponential")?;
        let given = Engine::arg(args, 0);
        let digits = engine.to_integer_or_infinity(given)?;
        // The number is checked *after* the argument is coerced, because the coercion can throw
        // and a program can see which error it gets.
        if !value.is_finite() {
            return Ok(engine.string_value(numeric::DecimalBuffer::new().format(value)));
        }
        if !(0.0..=100.0).contains(&digits) {
            return engine.throw_range_error(Message::NumberFormatRange, &["toExponential()"]);
        }
        // `-0` is not below zero, so it gets no sign, `(-0).toExponential()` is "0e+0".
        let value = if value == 0.0 { 0.0 } else { value };
        // No argument means the shortest run of digits that still names this number exactly. Where
        // two runs are as short and as close, `ToString` takes the even one, and so does this.
        let text = if given.is_undefined() {
            shortest_exponential(value)
        } else {
            exponential(value, digits as usize)
        };
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "toPrecision", 1, |engine, this, args| {
        let value = this_number(engine, this, "Number.prototype.toPrecision")?;
        let given = Engine::arg(args, 0);
        if given.is_undefined() {
            return Ok(engine.string_value(numeric::DecimalBuffer::new().format(value)));
        }
        let precision = engine.to_integer_or_infinity(given)?;
        if !value.is_finite() {
            return Ok(engine.string_value(numeric::DecimalBuffer::new().format(value)));
        }
        if !(1.0..=100.0).contains(&precision) {
            return engine.throw_range_error(Message::ToPrecisionFormatRange, &[]);
        }
        let precision = precision as usize;
        // The notation follows where the decimal point falls after rounding to `precision` digits,
        // so the exponent is read off the rounded form.
        let (digits, exponent) = significant(value.abs(), precision);
        let mut text = String::with_capacity(precision + 10);
        if value < 0.0 {
            text.push('-');
        }
        if exponent < -6 || exponent >= precision as i32 {
            write_exponential(&mut text, &digits, exponent);
        } else {
            place(&mut text, &digits, exponent);
        }
        Ok(engine.string_value(&text))
    });

    let constructor = engine.make_constructor("Number", 1, prototype, |engine, _, args| {
        if args.is_empty() {
            return Ok(Value::int(0));
        }
        numeric_value(engine, args[0])
    });
    engine.set_arithmetic(
        constructor,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::NUMBER,
            unary: None,
        },
    );
    engine.set_construct(constructor, |engine, this, args| {
        let number = if args.is_empty() {
            Value::int(0)
        } else {
            numeric_value(engine, args[0])?
        };
        let object = engine.this_object(this, "Number")?;
        *engine.objects.get_mut(object).data_mut() = ObjectData::Primitive(number);
        Ok(Value::object(object.raw()))
    });
    engine.constant_property(
        constructor,
        "MAX_SAFE_INTEGER",
        Value::double(9_007_199_254_740_991.0),
    );
    engine.constant_property(
        constructor,
        "MIN_SAFE_INTEGER",
        Value::double(-9_007_199_254_740_991.0),
    );
    engine.constant_property(constructor, "MAX_VALUE", Value::double(f64::MAX));
    engine.constant_property(constructor, "MIN_VALUE", Value::double(5e-324));
    engine.constant_property(
        constructor,
        "POSITIVE_INFINITY",
        Value::double(f64::INFINITY),
    );
    engine.constant_property(
        constructor,
        "NEGATIVE_INFINITY",
        Value::double(f64::NEG_INFINITY),
    );
    engine.constant_property(constructor, "NaN", Value::NAN);
    engine.constant_property(constructor, "EPSILON", Value::double(f64::EPSILON));
    let is_integer = engine.leaf_method(constructor, "isInteger", 1, |_, _, args| {
        let value = Engine::arg(args, 0);
        Ok(Value::bool(
            value.is_number() && value.as_number().fract() == 0.0 && value.as_number().is_finite(),
        ))
    });
    // Compiled code answers it from the argument's bits (`Op::IsInteger`).
    engine.set_arithmetic(
        is_integer,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::IS_INTEGER,
            unary: None,
        },
    );
    engine.leaf_method(constructor, "isSafeInteger", 1, |_, _, args| {
        let value = Engine::arg(args, 0);
        let safe = value.is_number()
            && value.as_number().is_finite()
            && value.as_number().fract() == 0.0
            && value.as_number().abs() <= 9_007_199_254_740_991.0;
        Ok(Value::bool(safe))
    });
    let is_finite = engine.leaf_method(constructor, "isFinite", 1, |_, _, args| {
        let value = Engine::arg(args, 0);
        Ok(Value::bool(
            value.is_number() && value.as_number().is_finite(),
        ))
    });
    engine.set_arithmetic(
        is_finite,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::NUMBER_IS_FINITE,
            unary: None,
        },
    );
    let is_nan = engine.leaf_method(constructor, "isNaN", 1, |_, _, args| {
        let value = Engine::arg(args, 0);
        Ok(Value::bool(value.is_number() && value.as_number().is_nan()))
    });
    engine.set_arithmetic(
        is_nan,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::NUMBER_IS_NAN,
            unary: None,
        },
    );

    engine.realm.number_constructor = constructor;

    // Boolean
    let boolean_prototype = engine.new_object(object_prototype);
    *engine.objects.get_mut(boolean_prototype).data_mut() = ObjectData::Primitive(Value::FALSE);
    engine.realm.boolean_prototype = boolean_prototype;
    engine.free_method(boolean_prototype, "toString", 0, |engine, this, _| {
        let value = this_boolean(engine, this, "Boolean.prototype.toString")?;
        Ok(engine.string_value(if value { "true" } else { "false" }))
    });
    engine.free_method(boolean_prototype, "valueOf", 0, |engine, this, _| {
        Ok(Value::bool(this_boolean(
            engine,
            this,
            "Boolean.prototype.valueOf",
        )?))
    });
    let boolean_constructor =
        engine.make_constructor("Boolean", 1, boolean_prototype, |engine, _, args| {
            Ok(Value::bool(engine.to_boolean(Engine::arg(args, 0))))
        });
    engine.set_construct(boolean_constructor, |engine, this, args| {
        let value = Value::bool(engine.to_boolean(Engine::arg(args, 0)));
        let object = engine.this_object(this, "Boolean")?;
        *engine.objects.get_mut(object).data_mut() = ObjectData::Primitive(value);
        Ok(Value::object(object.raw()))
    });
    engine.realm.boolean_constructor = boolean_constructor;

    // The two global functions, which `Number.parseInt` and `Number.parseFloat` are the same
    // objects as.
    let parse_int_fn = engine.make_native("parseInt", 2, |engine, _, args| parse_int(engine, args));
    engine.set_arithmetic(
        parse_int_fn,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::PARSE_INT,
            unary: None,
        },
    );
    engine.global_property("parseInt", Value::object(parse_int_fn.raw()));
    let key = engine.key("parseInt");
    engine.define_builtin(constructor, key, Value::object(parse_int_fn.raw()));
    let parse_float_fn =
        engine.make_native("parseFloat", 1, |engine, _, args| parse_float(engine, args));
    engine.global_property("parseFloat", Value::object(parse_float_fn.raw()));
    let key = engine.key("parseFloat");
    engine.define_builtin(constructor, key, Value::object(parse_float_fn.raw()));
}

/// The number a `Number.prototype` method works on.
///
/// Anything else is refused as not generic, naming the method.
fn this_number(engine: &mut Engine, this: Value, method: &str) -> JsResult<f64> {
    if this.is_number() {
        return Ok(this.as_number());
    }
    if this.is_object()
        && let ObjectData::Primitive(value) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && value.is_number()
    {
        return Ok(value.as_number());
    }
    engine.throw_type_error(Message::NotGeneric, &[method, "Number"])
}

/// The boolean a `Boolean.prototype` method is operating on, refused as [`this_number`] refuses.
fn this_boolean(engine: &mut Engine, this: Value, method: &str) -> JsResult<bool> {
    if this.is_bool() {
        return Ok(this.as_bool());
    }
    if this.is_object()
        && let ObjectData::Primitive(value) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && value.is_bool()
    {
        return Ok(value.as_bool());
    }
    engine.throw_type_error(Message::NotGeneric, &[method, "Boolean"])
}

/// The units of a narrow string, flattened where a rope, as `parseInt` and `parseFloat` read.
///
/// `None` for a wide string.
fn narrow_units(engine: &mut Engine, input: Value) -> Option<&[u8]> {
    let id = crate::heap::string::StringId::from_raw(input.as_handle());
    engine.strings.flatten(id);
    match engine.strings.flat_of(id)? {
        rockjumper_syntax::TextRef::Latin1(bytes) => Some(bytes),
        rockjumper_syntax::TextRef::Utf16(_) => None,
    }
}

/// `parseInt` of the narrow string `input` in base `radix`, reading as far as it can.
///
/// `None` for no radix, which is ten unless the text says `0x`.
fn short_integer(engine: &mut Engine, input: Value, radix: Option<u32>) -> Option<Value> {
    let bytes = narrow_units(engine, input)?;
    let (negative, digits) = match bytes.first()? {
        b'-' => (true, &bytes[1..]),
        b'+' => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    if matches!(radix, None | Some(16))
        && digits.first() == Some(&b'0')
        && matches!(digits.get(1), Some(b'x' | b'X'))
    {
        return None;
    }
    let base = radix.unwrap_or(10);
    let (mut value, mut count) = (0i64, 0);
    for digit in digits
        .iter()
        .map_while(|&byte| char::from(byte).to_digit(base))
    {
        value = value * i64::from(base) + i64::from(digit);
        if value > i64::from(i32::MAX) {
            // Past an int, the whole run of digits read where it lies and rounded once, as the
            // long way rounds the same run after copying it twice.
            let run = if base == 10 {
                digits
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count()
            } else {
                digits
                    .iter()
                    .take_while(|&&byte| char::from(byte).is_digit(base))
                    .count()
            };
            let text = std::str::from_utf8(&digits[..run]).ok()?;
            // A run a `u128` holds in one pass as ever, a longer one without its digits checked
            // again.
            let number = if run * (base - 1).bit_width() as usize <= 127 {
                numeric::radix_digits(text, base)
            } else {
                numeric::long_digits(text, base)
            };
            return Some(Value::number(if negative { -number } else { number }));
        }
        count += 1;
    }
    if count == 0 {
        return (!is_trimmable_char(char::from(bytes[0]))).then_some(Value::NAN);
    }
    if negative && value == 0 {
        return None;
    }
    i32::try_from(if negative { -value } else { value })
        .ok()
        .map(Value::int)
}

/// `parseInt(input, radix)`, for the global and compiled code (`jit::runtime::parse_int`).
pub(crate) fn parse_int(engine: &mut Engine, args: &[Value]) -> JsResult {
    let input = Engine::arg(args, 0);
    let radix_value = Engine::arg(args, 1);
    // A number in the 32-bit range in base ten is its own truncation, as old code cuts numbers with
    // `parseInt(x)`.
    if radix_value.is_undefined()
        || radix_value
            .as_int()
            .is_some_and(|radix| radix == 10 || radix == 0)
    {
        if input.is_int() {
            return Ok(input);
        }
        if input.is_double() {
            let value = input.as_number();
            let magnitude = value.abs();
            if (1.0..2_147_483_648.0).contains(&magnitude) {
                // `as` truncates toward zero, which is what the digits say.
                return Ok(Value::int(value as i32));
            }
        }
    }
    // A short run of digits, maybe signed, read in place, as a tokenizer's `parseInt(token, 10)`
    // asks.
    let radix = match radix_value.as_int() {
        _ if radix_value.is_undefined() => Some(None),
        Some(0) => Some(None),
        Some(radix @ 2..=36) => Some(Some(radix as u32)),
        _ => None,
    };
    if input.is_string()
        && let Some(radix) = radix
        && let Some(value) = short_integer(engine, input, radix)
    {
        return Ok(value);
    }
    let text = engine.to_rust_string(input)?;
    let mut radix = if radix_value.is_undefined() {
        0
    } else {
        engine.to_int32(radix_value)?
    };
    let trimmed = text.trim_start_matches(is_trimmable_char);
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let mut rest = rest;
    if radix == 0 || radix == 16 {
        if let Some(after) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            rest = after;
            radix = 16;
        } else if radix == 0 {
            radix = 10;
        }
    }
    if !(2..=36).contains(&radix) {
        return Ok(Value::NAN);
    }
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_digit(radix as u32))
        .collect();
    if digits.is_empty() {
        return Ok(Value::NAN);
    }
    // Exactly, and rounded once at the end. Rounding at every digit compounds past the fifty-third
    // bit, see [`crate::numeric::radix_digits`].
    let value = numeric::radix_digits(&digits, radix as u32);
    Ok(Value::number(if negative { -value } else { value }))
}

/// How long the `StrDecimalLiteral` at the start of `text` is.
///
/// A sign, digits, a point, more digits and an exponent where a digit follows its `e`. Zero for
/// none.
fn decimal_prefix(text: &[u8]) -> usize {
    let digits = |from: usize| {
        text.get(from..).map_or(0, |rest| {
            rest.iter().take_while(|byte| byte.is_ascii_digit()).count()
        })
    };
    let mut at = usize::from(matches!(text.first(), Some(b'+' | b'-')));
    let whole = digits(at);
    at += whole;
    let mut fraction = 0;
    if text.get(at) == Some(&b'.') {
        fraction = digits(at + 1);
        at += 1 + fraction;
    }
    if whole + fraction == 0 {
        return 0;
    }
    if matches!(text.get(at), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(text.get(at + 1), Some(b'+' | b'-')));
        let exponent = digits(at + 1 + sign);
        if exponent > 0 {
            at += 1 + sign + exponent;
        }
    }
    at
}

/// `parseFloat` of a narrow string, read in place in one pass.
///
/// Its white space skipped, the longest `StrDecimalLiteral` parsed, `NaN` where none begins. `None`
/// for a wide string and for `Infinity`.
fn short_float(engine: &mut Engine, input: Value) -> Option<Value> {
    let bytes = narrow_units(engine, input)?;
    let start = bytes
        .iter()
        .position(|&byte| !is_trimmable_char(char::from(byte)))
        .unwrap_or(bytes.len());
    let text = &bytes[start..];
    let len = decimal_prefix(text);
    if len == 0 {
        let unsigned = text
            .strip_prefix(b"+")
            .or_else(|| text.strip_prefix(b"-"))
            .unwrap_or(text);
        return (!unsigned.starts_with(b"Infinity")).then_some(Value::NAN);
    }
    let literal = std::str::from_utf8(&text[..len]).ok()?;
    literal.parse::<f64>().ok().map(Value::number)
}

/// `parseFloat`, which likewise stops at the first character it cannot use.
fn parse_float(engine: &mut Engine, args: &[Value]) -> JsResult {
    // A number token's every `parseFloat` made a Rust string of it, and then tried each of its
    // prefixes from the longest down.
    let input = Engine::arg(args, 0);
    if input.is_string()
        && let Some(value) = short_float(engine, input)
    {
        return Ok(value);
    }
    let text = engine.to_rust_string(input)?;
    let trimmed = text.trim_start_matches(is_trimmable_char);
    if trimmed.starts_with("Infinity") || trimmed.starts_with("+Infinity") {
        return Ok(Value::double(f64::INFINITY));
    }
    if trimmed.starts_with("-Infinity") {
        return Ok(Value::double(f64::NEG_INFINITY));
    }
    // The longest prefix that parses is what `parseFloat` returns, so the candidates are tried
    // from the longest down.
    let bytes = trimmed.as_bytes();
    let mut end = trimmed.len();
    while end > 0 {
        // Rust's parser knows `inf`, `nan` and `0x…`, so a candidate holding a non-exponent letter
        // is not tried.
        if trimmed.is_char_boundary(end)
            && !bytes[..end]
                .iter()
                .any(|&b| b.is_ascii_alphabetic() && b != b'e' && b != b'E')
            && let Ok(value) = trimmed[..end].parse::<f64>()
        {
            return Ok(Value::number(value));
        }
        end -= 1;
    }
    Ok(Value::NAN)
}

/// `StrWhiteSpaceChar`, what `Number` and `BigInt` trim, without U+0085, which is no space here.
pub(crate) fn is_trimmable_char(c: char) -> bool {
    matches!(
        c as u32,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// What `Number(x)` is.
///
/// `ToNumeric` then the mathematical value, not `ToNumber`, so `Number(1n)` is `1`.
pub(crate) fn numeric_value(engine: &mut Engine, value: Value) -> JsResult {
    if let Some(number) = engine.primitive_number(value) {
        return Ok(number);
    }
    let numeric = engine.to_numeric(value)?;
    Ok(engine
        .primitive_number(numeric)
        .expect("ToNumeric returns a number or bigint"))
}

impl Engine {
    /// The effect-free part of `Number(value)`, bigints and flat strings included.
    ///
    /// Ropes, symbols and objects keep the general path.
    pub(crate) fn primitive_number(&self, value: Value) -> Option<Value> {
        if value.is_number() {
            Some(value)
        } else if value.is_bigint() {
            let id = crate::heap::bigint::BigIntId::from_raw(value.as_handle());
            Some(Value::number(self.bigints.get(id).to_f64()))
        } else if value.is_undefined() {
            Some(Value::NAN)
        } else if value.is_null() || value.is_bool() {
            Some(Value::int(i32::from(value == Value::TRUE)))
        } else if value.is_string() {
            let id = crate::heap::string::StringId::from_raw(value.as_handle());
            self.strings
                .flat_of(id)
                .map(|text| Value::number(numeric::from_text(text)))
        } else {
            None
        }
    }
}

/// The first `count` significant digits of a positive number, and the first's exponent.
///
/// Rounded half up, as the specification asks and the platform's formatting does not. Enough exact
/// digits are asked for that the digit after the cut decides alone.
fn significant(value: f64, count: usize) -> (Vec<u8>, i32) {
    if value == 0.0 {
        return (vec![b'0'; count.max(1)], 0);
    }
    if let Some((n, exponent)) = significant_short(value, count) {
        let mut digits = vec![b'0'; count];
        // Up to nineteen digits by 64-bit division, which compiles to a multiply.
        if let Ok(mut n) = u64::try_from(n) {
            for digit in digits.iter_mut().rev() {
                *digit = b'0' + (n % 10) as u8;
                n /= 10;
            }
        } else {
            let mut n = n;
            for digit in digits.iter_mut().rev() {
                *digit = b'0' + (n % 10) as u8;
                n /= 10;
            }
        }
        return (digits, exponent);
    }
    let text = format!("{value:.*e}", count + 24);
    let (mantissa, tail) = text.split_once('e').unwrap_or((text.as_str(), "0"));
    let mut exponent: i32 = tail.parse().unwrap_or(0);
    let mut digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    if digits.len() > count {
        let up = digits[count] >= b'5';
        digits.truncate(count);
        if up {
            carry(&mut digits, &mut exponent);
        }
    }
    digits.resize(count.max(1), b'0');
    (digits, exponent)
}

/// [`significant`] as one integer of `count` digits, where it and the power of ten that scales the
/// number fit 128 bits, as they do for counts up to 38 and magnitudes from about `1e-19` to `1e38`.
fn significant_short(value: f64, count: usize) -> Option<(u128, i32)> {
    let (low, high) = (*TEN_TO.get(count.checked_sub(1)?)?, *TEN_TO.get(count)?);
    let bits = value.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, biased - 1075)
    };
    // The binary exponent times `log10 2` from below, the decimal one or one short of it.
    let binary = exponent + 63 - mantissa.leading_zeros() as i32;
    let mut decimal = (binary * 78_913) >> 18;
    // A guess one short gives too many digits, rounding up to a new place one too many, and each
    // is a single step to the answer.
    for _ in 0..3 {
        let n = scaled(mantissa, exponent, count as i32 - 1 - decimal)?;
        if n >= high {
            decimal += 1;
        } else if n < low {
            decimal -= 1;
        } else {
            return Some((n, decimal));
        }
    }
    None
}

/// `mantissa × 2^exponent × 10^places` to the nearest integer, the larger on a tie, where every
/// part fits 128 bits.
fn scaled(mantissa: u64, exponent: i32, places: i32) -> Option<u128> {
    let ten = *TEN_TO.get(places.unsigned_abs() as usize)?;
    let shift = exponent.unsigned_abs();
    if places >= 0 {
        let numerator = u128::from(mantissa).checked_mul(ten)?;
        if exponent >= 0 {
            return (numerator.leading_zeros() > shift).then(|| numerator << shift);
        }
        // A power of two below, the cut a shift and the rest a mask.
        if shift >= 128 {
            return None;
        }
        let whole = numerator >> shift;
        let rest = numerator & ((1 << shift) - 1);
        return Some(if rest >= 1 << (shift - 1) {
            whole + 1
        } else {
            whole
        });
    }
    let (mut numerator, mut denominator) = (u128::from(mantissa), ten);
    if exponent >= 0 {
        if numerator.leading_zeros() <= shift {
            return None;
        }
        numerator <<= shift;
    } else {
        if denominator.leading_zeros() <= shift {
            return None;
        }
        denominator <<= shift;
    }
    let (whole, rest) = (numerator / denominator, numerator % denominator);
    Some(if rest >= denominator - rest {
        whole + 1
    } else {
        whole
    })
}

/// Adds one to the last digit, taking the carry as far as it goes.
fn carry(digits: &mut Vec<u8>, exponent: &mut i32) {
    for at in (0..digits.len()).rev() {
        if digits[at] == b'9' {
            digits[at] = b'0';
        } else {
            digits[at] += 1;
            return;
        }
    }
    // Every digit was a nine, the number gained a place.
    digits.insert(0, b'1');
    digits.pop();
    *exponent += 1;
}

/// Writes ASCII digits with the point `exponent` places in from the left.
fn place(text: &mut String, digits: &[u8], exponent: i32) {
    let digits = std::str::from_utf8(digits).expect("ASCII digits");
    if exponent < 0 {
        text.push_str("0.");
        text.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        text.push_str(digits);
        return;
    }
    let point = exponent as usize + 1;
    if point >= digits.len() {
        text.push_str(digits);
        text.extend(std::iter::repeat_n('0', point - digits.len()));
        return;
    }
    text.push_str(&digits[..point]);
    text.push('.');
    text.push_str(&digits[point..]);
}

/// Writes ASCII digits as one before the point and the rest after, then the exponent.
fn write_exponential(text: &mut String, digits: &[u8], exponent: i32) {
    let digits = std::str::from_utf8(digits).expect("ASCII digits");
    text.push_str(&digits[..1]);
    if digits.len() > 1 {
        text.push('.');
        text.push_str(&digits[1..]);
    }
    let mark = if exponent < 0 { '-' } else { '+' };
    write!(text, "e{mark}{}", exponent.unsigned_abs()).expect("writing to a string");
}

/// `Number.prototype.toExponential`, with the specification's rounding.
fn exponential(value: f64, digits: usize) -> String {
    let (found, exponent) = significant(value.abs(), digits + 1);
    // A zero has no exponent of its own, the specification fixes it at zero.
    let exponent = if value == 0.0 { 0 } else { exponent };
    let mut text = String::with_capacity(digits + 8);
    if value < 0.0 {
        text.push('-');
    }
    write_exponential(&mut text, &found, exponent);
    text
}

/// `Number.prototype.toString` of `value` in `radix` (`undefined` for ten).
///
/// The method's body, which a bound WebAssembly import calls directly (`crate::wasm::known`).
pub(crate) fn number_to_string(engine: &mut Engine, value: f64, radix: Value) -> JsResult {
    let radix = if radix.is_undefined() {
        10.0
    } else {
        engine.to_integer_or_infinity(radix)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return engine.throw_range_error(Message::ToRadixFormatRange, &[]);
    }
    let radix = radix as u32;
    // `ToString`'s own way, an integer's digits without the shortest-digits search, and the
    // number's string kept by its bits, what compiled `int.toString` imports come in by.
    if radix == 10 {
        return engine.to_js_string(Value::number(value));
    }
    engine.note_allocation();
    let id = numeric::with_radix_digits(value, radix, |digits| engine.strings.from_ascii(digits));
    Ok(Value::string(id.raw()))
}

/// The powers of ten that fit 128 bits, a double's mantissa times one up to `10^22`.
const TEN_TO: [u128; 39] = {
    let mut powers = [1u128; 39];
    let mut at = 1;
    while at < 39 {
        powers[at] = powers[at - 1] * 10;
        at += 1;
    }
    powers
};

/// `Number.prototype.toFixed`, the value to `digits` places, the larger on a tie.
///
/// A double is `m × 2^e`, so up to 22 digits it is one 128-bit multiply and shift.
fn fixed(value: f64, digits: usize) -> String {
    if digits > 22 {
        return fixed_exact(value, digits);
    }
    let bits = value.abs().to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (mantissa, exponent) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, biased - 1075)
    };
    let mut text = String::with_capacity(32);
    if value < 0.0 {
        text.push('-');
    }
    if exponent >= 0 {
        // At most 2^53 × 2^17 for what the caller lets through (below 10^21), an integer.
        let whole = u128::from(mantissa) << exponent;
        text.push_str(&whole.to_string());
        if digits > 0 {
            text.push('.');
            text.extend(std::iter::repeat_n('0', digits));
        }
        return text;
    }
    let shift = (-exponent) as u32;
    let product = u128::from(mantissa) * TEN_TO[digits];
    // At 128 places or more the value is below a half of the last place that is kept.
    let n = if shift >= 128 {
        0
    } else {
        (product + (1u128 << (shift - 1))) >> shift
    };
    let number = n.to_string();
    if digits == 0 {
        text.push_str(&number);
    } else if number.len() > digits {
        let (whole, fraction) = number.split_at(number.len() - digits);
        text.push_str(whole);
        text.push('.');
        text.push_str(fraction);
    } else {
        text.push_str("0.");
        text.extend(std::iter::repeat_n('0', digits - number.len()));
        text.push_str(&number);
    }
    text
}

/// [`fixed`] by the whole decimal expansion, exact for any number of places.
///
/// With an allocation and a long division at every one of them.
fn fixed_exact(value: f64, digits: usize) -> String {
    let sign = if value < 0.0 { "-" } else { "" };
    let text = format!("{:.*}", digits + 24, value.abs());
    let (whole, fraction) = text.split_once('.').unwrap_or((text.as_str(), ""));
    let keep = whole.len() + digits;
    let mut found: Vec<u8> = whole.bytes().chain(fraction.bytes()).collect();
    if found.len() > keep {
        let up = found[keep] >= b'5';
        found.truncate(keep);
        if up {
            let mut ignored = 0;
            let before = found.len();
            carry(&mut found, &mut ignored);
            // The carry ran off the front, so the whole part gained a digit and the last one is a
            // zero, as `99.5` is `100`.
            if found.len() == before && ignored == 1 {
                found.push(b'0');
            }
        }
    }
    let point = found.len() - digits;
    let body = String::from_utf8_lossy(&found).into_owned();
    if digits == 0 {
        return format!("{sign}{body}");
    }
    format!("{sign}{}.{}", &body[..point], &body[point..])
}

/// `Number.prototype.toExponential` with no digits asked for, the digits `ToString` writes.
fn shortest_exponential(value: f64) -> String {
    let mut buffer = numeric::DecimalBuffer::new();
    let written = buffer.format(value.abs());
    let (mantissa, power) = written.split_once('e').unwrap_or((written, "0"));
    let power: i32 = power.parse().expect("an exponent ToString wrote");
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i32;
    let digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    let leading = digits.iter().take_while(|&&digit| digit == b'0').count();
    let trailing = digits[leading..]
        .iter()
        .rev()
        .take_while(|&&digit| digit == b'0')
        .count();
    let mut text = String::with_capacity(digits.len() + 8);
    if value < 0.0 {
        text.push('-');
    }
    if leading == digits.len() {
        text.push_str("0e+0");
        return text;
    }
    let exponent = point - 1 - leading as i32 + power;
    write_exponential(
        &mut text,
        &digits[leading..digits.len() - trailing],
        exponent,
    );
    text
}

#[cfg(test)]
mod tests {
    use crate::{Engine, Value};
    use rockjumper_syntax::Text;

    #[test]
    fn fixed_carries_into_a_new_place() {
        for (value, digits, expected) in [
            (9.7182, 0, "10"),
            (9.5, 0, "10"),
            (99.5, 0, "100"),
            (9.99, 1, "10.0"),
            (0.96, 1, "1.0"),
            (99.99, 1, "100.0"),
            (999.999, 2, "1000.00"),
            (9.9999, 3, "10.000"),
            (0.9999, 2, "1.00"),
            (-9.7, 0, "-10"),
            (19.5, 0, "20"),
            (9.96, 1, "10.0"),
        ] {
            assert_eq!(super::fixed(value, digits), expected);
            assert_eq!(super::fixed_exact(value, digits), expected);
        }
        assert_eq!(
            super::fixed_exact(9.5, 30),
            format!("9.5{}", "0".repeat(29))
        );
        assert_eq!(
            super::fixed_exact(9.999_999_999_999_999_999_999_999_999_999, 25),
            format!("10.{}", "0".repeat(25))
        );
    }

    #[test]
    fn fixed_agrees_with_the_whole_expansion() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut checked = 0u32;
        let mut check = |value: f64, digits: usize| {
            if value.is_finite() && value.abs() < 1e21 {
                assert_eq!(
                    super::fixed(value, digits),
                    super::fixed_exact(value, digits),
                    "{value:e} to {digits}"
                );
                checked += 1;
            }
        };
        for value in [
            0.0,
            -0.0,
            0.5,
            1.5,
            2.5,
            -2.5,
            0.05,
            0.005,
            1.005,
            8.345,
            10.235,
            1e-7,
            5e-324,
            1e21 - 1.0,
            999_999_999_999_999_900_000.0,
            123_456_789_012_345_680_000.0,
            f64::MAX,
            f64::MIN_POSITIVE,
        ] {
            for digits in 0..=24 {
                check(value, digits);
            }
        }
        for _ in 0..40_000 {
            let bits = next();
            let digits = (next() % 25) as usize;
            // Any pattern at all, one of a size a page uses, one that is a decimal with few places,
            // one that is an exact half of the last place kept, and an integer.
            check(f64::from_bits(bits), digits);
            check(
                f64::from_bits(
                    bits & !(0x7ff << 52) | (u64::from(1000 + (bits as u32 % 60)) << 52),
                ),
                digits,
            );
            let scale = 10f64.powi(((next() % 8) as i32) + 1);
            check((next() % 1_000_000) as f64 / scale, digits);
            check(
                ((next() % 2_000_001) as f64 - 1_000_000.0) / 2f64.powi((next() % 12) as i32 + 1),
                digits,
            );
            check((next() % 1_000_000_000_000) as f64, digits);
        }
        assert!(checked > 100_000);
    }

    #[test]
    fn primitive_number_borrows_flat_strings_and_leaves_ropes_untouched() {
        let mut engine = Engine::new();
        for (text, expected) in [
            ("", 0.0),
            (" -0 ", -0.0),
            ("17.5", 17.5),
            ("\u{00a0}0xff\u{00a0}", 255.0),
            ("\u{feff}-0\u{2029}", -0.0),
            ("0b101", 5.0),
            ("0o71", 57.0),
            ("Infinity", f64::INFINITY),
            ("1_000", f64::NAN),
            ("\u{180e}17", f64::NAN),
        ] {
            let narrow = engine.strings.from_str(text);
            let wide = engine
                .strings
                .from_text(Text::Utf16(text.encode_utf16().collect()));
            for id in [narrow, wide] {
                let value = Value::string(id.raw());
                engine.root(value);
                let memory = engine.strings.memory();
                let actual = engine
                    .primitive_number(value)
                    .expect("flat primitive string")
                    .as_number();
                if expected.is_nan() {
                    assert!(actual.is_nan(), "{text:?}");
                } else {
                    assert_eq!(actual.to_bits(), expected.to_bits(), "{text:?}");
                }
                assert_eq!(
                    engine.strings.memory(),
                    memory,
                    "borrowing cannot flatten or retain text"
                );
            }
        }
        let left = engine.strings.from_str(&" ".repeat(256));
        let right = engine.strings.from_str("17");
        let rope = engine.strings.concat(left, right).unwrap();
        let value = Value::string(rope.raw());
        engine.root(value);
        assert!(engine.strings.flat_of(rope).is_none());
        let memory = engine.strings.memory();
        assert!(engine.primitive_number(value).is_none());
        assert_eq!(engine.strings.memory(), memory);
        assert!(engine.strings.flat_of(rope).is_none());
        engine.collect();
        assert_eq!(engine.to_number(value).unwrap(), 17.0);
        assert_eq!(engine.primitive_number(value).unwrap().as_number(), 17.0);
    }

    #[test]
    fn flat_number_calls_preserve_callees_effects_and_construction() {
        let source = r"
            const original = Number;
            function read(value) { return original(value); }
            for (let i = 0; i < 256; i++) {
                if (read('17') !== 17 || !Object.is(read('-0'), -0)) throw new Error('flat input');
            }
            let seen = '';
            const ignored = { valueOf() { throw new Error('extra argument coerced'); } };
            if (original('17', (seen += 'E', ignored)) !== 17 || seen !== 'E')
                throw new Error('extra argument evaluation');
            const object = { [Symbol.toPrimitive](hint) {
                if (hint !== 'number') throw new Error('wrong hint');
                seen += 'O'; return '19';
            } };
            if (read(object) !== 19 || seen !== 'EO') throw new Error('object conversion');
            const proxy = new Proxy(original, { apply(target, receiver, args) {
                seen += 'P'; return Reflect.apply(target, receiver, args);
            } });
            if (proxy('23') !== 23 || seen !== 'EOP') throw new Error('proxy call');
            if (original.bind(null)('29') !== 29) throw new Error('bound call');
            Number = value => { seen += 'R'; return value; };
            if (Number('31') !== '31' || read('31') !== 31 || seen !== 'EOPR')
                throw new Error('callee identity');
            const boxed = new original('-0');
            if (!(boxed instanceof original) || !Object.is(boxed.valueOf(), -0))
                throw new Error('construction');
            let symbolThrew = false;
            try { read(Symbol('x')); }
            catch (error) { if (!(error instanceof TypeError)) throw error; symbolThrew = true; }
            if (!symbolThrew) throw new Error('symbol conversion');
            try { read({ valueOf() { throw 41; } }); throw new Error('missing conversion throw'); }
            catch (error) { if (error !== 41) throw error; }
            if (read(new String('37')) !== 37) throw new Error('string wrapper');
            'ok';
        ";
        for interpreted in [true, false] {
            for stress in [0, 1] {
                let mut engine = Engine::new();
                engine.set_compiling(!interpreted);
                engine.stress_jit(1);
                engine.stress_gc(stress);
                assert_eq!(engine.eval_to_string(source).unwrap(), "'ok'");
            }
        }
    }
}
