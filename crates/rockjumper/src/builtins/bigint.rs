// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `BigInt` and its prototype.
//!
//! A `BigInt` is a primitive, so `new BigInt(1)` is a `TypeError`, as for `Symbol`.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::bigint::BigInt;
use crate::heap::object::{ObjectData, ObjectId};
use crate::message::Message;
use crate::value::Value;

/// Builds `BigInt` and its prototype.
pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.bigint_prototype = prototype;

    let constructor = engine.make_constructor("BigInt", 1, prototype, |engine, _, args| {
        // The primitive comes first, so a `valueOf` answering `Infinity` is a `RangeError` about
        // the number, not a `TypeError` about the object.
        let value = engine.to_primitive(Engine::arg(args, 0), crate::ops::Hint::Number)?;
        // A number converts only if it is a whole one, `BigInt(1.5)` is a `RangeError`, because
        // there is no whole number it means and rounding would be a guess.
        if value.is_number() {
            let number = value.as_number();
            if !number.is_finite() || number.trunc() != number {
                let shown = crate::numeric::to_string(number);
                return engine.throw_range_error(Message::BigIntFromNumber, &[&shown]);
            }
            let made = BigInt::from_f64(number);
            return Ok(engine.new_bigint(&made));
        }
        let made = engine.to_bigint(value)?;
        Ok(engine.new_bigint(&made))
    });
    engine.set_construct(constructor, |engine, _, _| {
        engine.throw_type_error(Message::NotConstructor, &["BigInt"])
    });
    engine.realm.bigint_constructor = constructor;
    engine.to_string_tag(prototype, "BigInt");

    engine.free_method(constructor, "asIntN", 2, |engine, _, args| {
        let bits = engine.to_index(Engine::arg(args, 0), Message::InvalidIndex)?;
        let value = engine.to_bigint(Engine::arg(args, 1))?;
        wrap_to_width(engine, &value, bits, true)
    });
    engine.free_method(constructor, "asUintN", 2, |engine, _, args| {
        let bits = engine.to_index(Engine::arg(args, 0), Message::InvalidIndex)?;
        let value = engine.to_bigint(Engine::arg(args, 1))?;
        wrap_to_width(engine, &value, bits, false)
    });

    engine.free_method(prototype, "toString", 0, |engine, this, args| {
        // The number read in place once the radix is known, which may run the program's code, its
        // digits are made from the cell, not from a copy of it.
        let value = this_bigint_value(engine, this, "toString")?;
        let radix = if Engine::arg(args, 0).is_undefined() {
            10
        } else {
            let asked = engine.to_integer_or_infinity(args[0])?;
            if !(2.0..=36.0).contains(&asked) {
                return engine.throw_range_error(Message::ToRadixFormatRange, &[]);
            }
            asked as u32
        };
        // At least `bits / ceil(log2(radix))` digits, refused before they are worked out where
        // that passes the longest string.
        let bits = engine.bigint_of(value).bit_length();
        engine.string_fits(bits / (radix - 1).bit_width() as usize)?;
        let number = engine.bigint_of(value);
        let digits = if number.has_long_digits(radix) {
            engine.bigint_digits(value, radix)?
        } else {
            number.to_radix_digits(radix)
        };
        engine.string_fits(digits.len())?;
        engine.note_allocation();
        Ok(Value::string(
            engine.strings.from_latin1_buffer(digits).raw(),
        ))
    });
    engine.free_method(prototype, "toLocaleString", 0, |engine, this, args| {
        // The same as `Number.prototype.toLocaleString`, and for the same reason, except that the
        // value keeps every digit it has, which is the whole point of a `BigInt`.
        let value = this_bigint(engine, this, "toLocaleString")?;
        let held = engine.new_bigint(&value);
        let text = crate::builtins::intl::number::to_locale_string(
            engine,
            held,
            Engine::arg(args, 0),
            Engine::arg(args, 1),
        )?;
        engine.string_value_within(&text)
    });
    engine.free_method(prototype, "valueOf", 0, |engine, this, _| {
        let value = this_bigint(engine, this, "valueOf")?;
        Ok(engine.new_bigint(&value))
    });
}

/// The `BigInt` primitive `this` is or wraps (`ThisBigIntValue`).
///
/// For a `BigInt.prototype` method, wrapper or not.
fn this_bigint_value(engine: &mut Engine, this: Value, what: &str) -> JsResult {
    if this.is_bigint() {
        return Ok(this);
    }
    if this.is_object()
        && let ObjectData::Primitive(held) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && held.is_bigint()
    {
        return Ok(held);
    }
    engine.throw_type_error(
        Message::NotGeneric,
        &[&format!("BigInt.prototype.{what}"), "BigInt"],
    )
}

fn this_bigint(engine: &mut Engine, this: Value, what: &str) -> JsResult<BigInt> {
    if this.is_bigint() {
        return Ok(engine.bigint_of(this).to_owned());
    }
    if this.is_object()
        && let ObjectData::Primitive(held) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && held.is_bigint()
    {
        return Ok(engine.bigint_of(held).to_owned());
    }
    engine.throw_type_error(
        Message::NotGeneric,
        &[&format!("BigInt.prototype.{what}"), "BigInt"],
    )
}

/// `BigInt.asIntN` and `asUintN`, the value modulo two to the width, read as signed or not.
fn wrap_to_width(engine: &mut Engine, value: &BigInt, bits: u64, signed: bool) -> JsResult {
    if bits == 0 {
        return Ok(engine.new_bigint(&BigInt::zero()));
    }
    // A value inside the range is its own answer at any width, signed fitting below the sign bit,
    // unsigned when not negative.
    let length = value.bit_length() as u64;
    let inside = if signed {
        length < bits
    } else {
        !value.negative && length <= bits
    };
    if inside {
        return Ok(engine.new_bigint(value));
    }
    // What is left needs the modulus, and an unsigned answer for a negative value has as many bits
    // as the width, past the limit, that is a `RangeError`, as it is for any BigInt.
    let one = BigInt::from_i64(1);
    let Some(modulus) = one.shift(&BigInt::from_u64(bits)) else {
        return engine.throw_range_error(Message::BigIntTooBig, &[]);
    };
    // `x mod 2^bits` is `x & (2^bits - 1)`, and the bitwise operators already speak two's
    // complement, which is exactly the representation this question is about.
    let mask = modulus.sub(&one);
    let low = value.bitwise(&mask, |a, b| a & b);
    if !signed {
        return Ok(engine.new_bigint(&low));
    }
    // Signed, anything at or above half the range is that much below zero.
    let Some(half) = one.shift(&BigInt::from_u64(bits - 1)) else {
        return engine.throw_range_error(Message::BigIntTooBig, &[]);
    };
    let answer = if low.compare(&half) == std::cmp::Ordering::Less {
        low
    } else {
        low.sub(&modulus)
    };
    Ok(engine.new_bigint(&answer))
}
