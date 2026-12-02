// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Numbers to text and back.
//!
//! The specification fixes where numbers switch to exponents, at 21 digits and six leading zeros,
//! unlike Rust's printing. Output uses Ryū's spelling in a stack buffer, and `Number(text)` has its
//! own grammar, written out below.
//!
//! ```js
//! String(1e21)      // "1e+21"
//! String(1e-7)      // "1e-7"
//! Number("0x10")    // 16
//! Number("1_0")     // NaN
//! ```

use rockjumper_syntax::TextRef;

/// Stack storage for ECMAScript decimal output, including non-finite values and negative zero.
///
/// A number with at most three decimals is written from its digits ([`short_decimal`]), the rest
/// by Ryū.
pub(crate) struct DecimalBuffer {
    ryu: ryu_js::Buffer,
    short: [u8; SHORT_DIGITS],
}

/// Room for a sign, twelve whole digits, the point and three decimals.
const SHORT_DIGITS: usize = 24;

impl DecimalBuffer {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            ryu: ryu_js::Buffer::new(),
            short: [0; SHORT_DIGITS],
        }
    }

    /// `Number::toString(value)`.
    #[inline]
    pub(crate) fn format(&mut self, value: f64) -> &str {
        if let Some(at) = short_decimal(value, &mut self.short) {
            return ascii(&self.short[at..]);
        }
        self.ryu.format(value)
    }

    /// `Number::toString` of a finite value as its ASCII bytes, for a writer of bytes.
    #[inline]
    pub(crate) fn format_finite_bytes(&mut self, value: f64) -> &[u8] {
        if let Some(at) = short_decimal(value, &mut self.short) {
            return &self.short[at..];
        }
        self.ryu.format_finite(value).as_bytes()
    }
}

/// Digits written by [`short_decimal`], which are ASCII.
fn ascii(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or_default()
}

/// A number below a trillion with one to three decimals, written into the end of `buffer`.
///
/// The fewest decimals `k` for which the nearest integer `n` to `value` times `10^k` divides back
/// to `value` exactly. That division and reading the text back both round `n / 10^k` to the
/// nearest double, so the text reads back as `value`, and no fewer decimals do. Below a trillion
/// a double's spacing is under a thousandth, so `n` is the one such integer and the text is
/// `Number::toString`'s. `None` for any other value, and for a whole one.
fn short_decimal(value: f64, buffer: &mut [u8; SHORT_DIGITS]) -> Option<usize> {
    const SCALES: [f64; 3] = [10.0, 100.0, 1000.0];
    let magnitude = value.abs();
    if !(0.001..1e12).contains(&magnitude) || value.fract() == 0.0 {
        return None;
    }
    for (decimals, scale) in SCALES.into_iter().enumerate() {
        let scaled = (magnitude * scale).round();
        if scaled / scale != magnitude {
            continue;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a whole number below a quadrillion, which a u64 holds exactly"
        )]
        let mut digits = scaled as u64;
        let mut at = buffer.len();
        for _ in 0..=decimals {
            at -= 1;
            buffer[at] = b'0' + (digits % 10) as u8;
            digits /= 10;
        }
        at -= 1;
        buffer[at] = b'.';
        loop {
            at -= 1;
            buffer[at] = b'0' + (digits % 10) as u8;
            digits /= 10;
            if digits == 0 {
                break;
            }
        }
        if value < 0.0 {
            at -= 1;
            buffer[at] = b'-';
        }
        return Some(at);
    }
    None
}

/// A stack buffer for [`write_integer`], a sign and every digit a safe integer has.
pub(crate) const INTEGER_DIGITS: usize = 20;

/// The decimal digits of an integer, written into the end of `buffer`, answering their start.
///
/// ASCII, so a caller building a string need not validate them as a `&str`.
pub(crate) fn write_integer(value: i64, buffer: &mut [u8; INTEGER_DIGITS]) -> usize {
    /// Every pair of digits, `00` to `99`, two digits a division, as `itoa` writes them.
    const PAIRS: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";
    let mut at = buffer.len();
    // From the unsigned magnitude, `-i64::MIN` overflows.
    let mut magnitude = value.unsigned_abs();
    while magnitude >= 100 {
        let pair = (magnitude % 100) as usize * 2;
        magnitude /= 100;
        at -= 2;
        buffer[at..at + 2].copy_from_slice(&PAIRS[pair..pair + 2]);
    }
    if magnitude >= 10 {
        let pair = magnitude as usize * 2;
        at -= 2;
        buffer[at..at + 2].copy_from_slice(&PAIRS[pair..pair + 2]);
    } else {
        at -= 1;
        buffer[at] = b'0' + magnitude as u8;
    }
    if value < 0 {
        at -= 1;
        buffer[at] = b'-';
    }
    at
}

/// A number `Number::toString` writes as a plain integer, a whole number below `2^53`.
///
/// Each digit its own, negative zero written `0`.
#[must_use]
pub(crate) fn as_safe_integer(value: f64) -> Option<i64> {
    const SAFE: f64 = 9_007_199_254_740_992.0;
    (value.fract() == 0.0 && value.abs() < SAFE).then_some(value as i64)
}

/// `2^exponent` exactly, which `powi` does not promise.
///
/// Infinity past the largest double, and zero below the least subnormal.
pub(crate) const fn pow2(exponent: i32) -> f64 {
    if exponent > 1023 {
        f64::INFINITY
    } else if exponent >= -1022 {
        f64::from_bits(((exponent + 1023) as u64) << 52)
    } else if exponent >= -1074 {
        f64::from_bits(1 << (exponent + 1074))
    } else {
        0.0
    }
}

/// `Number::toString(value, 10)` for callers that need owned text.
#[must_use]
pub(crate) fn to_string(value: f64) -> String {
    DecimalBuffer::new().format(value).to_owned()
}

/// `Number::toString(value, radix)` for a radix other than ten, its ASCII digits handed to `done`.
///
/// The fraction's digits stop where they distinguish the value from its neighbors. Above `2^53`
/// the integer part's low digits are written as zeros. The digits are written on the stack, a
/// whole number below `2^53` in room for its digits alone.
pub(crate) fn with_radix_digits<R>(value: f64, radix: u32, done: impl FnOnce(&[u8]) -> R) -> R {
    debug_assert!(
        (2..=36).contains(&radix) && radix != 10,
        "a radix other than ten, which is written by the shortest decimal"
    );
    if value.is_nan() {
        return done(b"NaN");
    }
    if value == 0.0 {
        return done(b"0");
    }
    if value.is_infinite() {
        return done(if value < 0.0 {
            b"-Infinity"
        } else {
            b"Infinity"
        });
    }
    let magnitude = value.abs();
    if is_small_integer(magnitude) {
        // A sign and the 53 digits of the largest such number in binary.
        let mut digits = [0u8; 54];
        let start = integer_digits(&mut digits, 54, magnitude as u64, radix);
        return done(signed(&mut digits, start, 54, value < 0.0));
    }
    let mut buffer = [0u8; RADIX_ROOM];
    let (start, end) = fraction_and_integer(&mut buffer, magnitude, radix);
    done(signed(&mut buffer, start, end, value < 0.0))
}

/// Room for any double in a radix other than ten, the integer part written down from the middle
/// and the fraction up from it. The integer part of the largest double in binary is 1024 digits,
/// and a fraction's digits in binary stop by 1075, where its neighbors' distance has grown to one.
const RADIX_ROOM: usize = 2200;
/// Where the point goes in [`RADIX_ROOM`], the integer part before it and the fraction after it.
const RADIX_POINT: usize = RADIX_ROOM / 2;

/// The digits from `start` to `end`, a minus sign in front for a negative number.
fn signed(bytes: &mut [u8], start: usize, end: usize, negative: bool) -> &[u8] {
    let start = if negative {
        bytes[start - 1] = b'-';
        start - 1
    } else {
        start
    };
    &bytes[start..end]
}

/// Whether `magnitude` is a whole number from one to below `2^53`, which [`integer_digits`] writes
/// from its integer.
fn is_small_integer(magnitude: f64) -> bool {
    (1.0..9_007_199_254_740_992.0).contains(&magnitude) && magnitude.fract() == 0.0
}

/// `number`'s digits written down to `end`, one exact integer division or shift each, as `0x`
/// colors and `toString(2)` of flag words need. Where its digits start, a zero being one digit.
fn integer_digits(bytes: &mut [u8], end: usize, mut number: u64, radix: u32) -> usize {
    let mut at = end;
    if radix.is_power_of_two() {
        let (shift, mask) = (radix.trailing_zeros(), u64::from(radix) - 1);
        loop {
            at -= 1;
            bytes[at] = digit_char((number & mask) as u32);
            number >>= shift;
            if number == 0 {
                return at;
            }
        }
    }
    let base = u64::from(radix);
    loop {
        at -= 1;
        bytes[at] = digit_char((number % base) as u32);
        number /= base;
        if number == 0 {
            return at;
        }
    }
}

/// A whole double's digits written down to `end` by a floating remainder, where it may be past
/// `2^53` and its last places are zeros. Where its digits start.
fn float_integer_digits(bytes: &mut [u8], end: usize, mut integer: f64, radix: u32) -> usize {
    let base = f64::from(radix);
    let mut at = end;
    // A double above `2^53` cannot answer for its own last places, so they are zeros.
    while integer / base >= 9_007_199_254_740_992.0 {
        integer /= base;
        at -= 1;
        bytes[at] = b'0';
    }
    loop {
        let remainder = integer % base;
        at -= 1;
        bytes[at] = digit_char(remainder as u32);
        integer = (integer - remainder) / base;
        if integer <= 0.0 {
            return at;
        }
    }
}

/// Any positive finite double in [`RADIX_ROOM`], the fraction by the shortest rule. Where its
/// digits start and end.
fn fraction_and_integer(bytes: &mut [u8; RADIX_ROOM], value: f64, radix: u32) -> (usize, usize) {
    let base = f64::from(radix);
    let mut integer = value.trunc();
    let mut fraction = value - integer;
    // The smallest positive double, for a value whose neighbors are that close.
    let mut delta = (0.5 * (value.next_up() - value)).max(f64::from_bits(1));

    let first_place = RADIX_POINT + 1;
    let mut end = first_place;
    if fraction >= delta {
        loop {
            fraction *= base;
            delta *= base;
            let digit = fraction as u32;
            bytes[end] = digit_char(digit);
            end += 1;
            fraction -= f64::from(digit);
            // Round to even, and only where the digit after would have carried anyway.
            if (fraction > 0.5 || (fraction == 0.5 && digit % 2 == 1)) && fraction + delta > 1.0 {
                // Carry back through what is already written, which may reach the point.
                loop {
                    if end == first_place {
                        integer += 1.0;
                        break;
                    }
                    end -= 1;
                    let last = bytes[end];
                    let written = u32::from(if last > b'9' {
                        last - b'a' + 10
                    } else {
                        last - b'0'
                    });
                    if written + 1 < radix {
                        bytes[end] = digit_char(written + 1);
                        end += 1;
                        break;
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }

    // Below `2^53` the integer part is exact as an integer, divided without a floating remainder.
    let start = if integer < 9_007_199_254_740_992.0 {
        integer_digits(bytes, RADIX_POINT, integer as u64, radix)
    } else {
        float_integer_digits(bytes, RADIX_POINT, integer, radix)
    };
    if end == first_place {
        (start, RADIX_POINT)
    } else {
        bytes[RADIX_POINT] = b'.';
        (start, end)
    }
}

const fn digit_char(digit: u32) -> u8 {
    if digit < 10 {
        b'0' + digit as u8
    } else {
        b'a' + (digit - 10) as u8
    }
}

/// `ToNumber` applied to a string, by its own grammar.
///
/// Whitespace and a sign allowed, the empty string zero, `Infinity` spelled out, and no numeric
/// separators.
#[must_use]
pub(crate) fn from_text(text: TextRef<'_>) -> f64 {
    // Digits alone, at most fifteen, are summed where they lie, every such integer being exact in a
    // double.
    if let TextRef::Latin1(units) = text
        && (1..=15).contains(&units.len())
        && units.iter().all(u8::is_ascii_digit)
    {
        return units
            .iter()
            .fold(0u64, |sum, &digit| sum * 10 + u64::from(digit - b'0')) as f64;
    }
    let mut start = 0;
    let mut end = text.len();
    // Trimming the original code units preserves ECMAScript whitespace in either
    // encoding without first copying the entire string into a UTF-16 vector.
    while start < end && is_string_whitespace(text.unit_at(start)) {
        start += 1;
    }
    while end > start && is_string_whitespace(text.unit_at(end - 1)) {
        end -= 1;
    }
    let body = text.slice(start, end);
    if body.is_empty() {
        return 0.0;
    }
    // No number begins with anything but a digit, a sign, a point or `Infinity`'s `I`, so most
    // names are refused at their first unit.
    if !matches!(body.unit_at(0), 0x30..=0x39 | 0x2b | 0x2d | 0x2e | 0x49) {
        return f64::NAN;
    }
    if let Some(ascii) = body.as_ascii_str() {
        return number_from_ascii(ascii);
    }
    // A narrow non-ASCII body cannot match the grammar, and a wide ASCII body needs a byte copy for
    // Rust's parser.
    let TextRef::Utf16(units) = body else {
        return f64::NAN;
    };
    let mut ascii = String::with_capacity(units.len());
    for &unit in units {
        if unit >= 0x80 {
            return f64::NAN;
        }
        ascii.push(unit as u8 as char);
    }
    number_from_ascii(&ascii)
}

/// An already trimmed ASCII body, with the same grammar for every string encoding.
fn number_from_ascii(ascii: &str) -> f64 {
    if let Some(rest) = ascii
        .strip_prefix("0x")
        .or_else(|| ascii.strip_prefix("0X"))
    {
        return radix_digits(rest, 16);
    }
    if let Some(rest) = ascii
        .strip_prefix("0o")
        .or_else(|| ascii.strip_prefix("0O"))
    {
        return radix_digits(rest, 8);
    }
    if let Some(rest) = ascii
        .strip_prefix("0b")
        .or_else(|| ascii.strip_prefix("0B"))
    {
        return radix_digits(rest, 2);
    }

    let (sign, digits) = match ascii.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, ascii.strip_prefix('+').unwrap_or(ascii)),
    };
    if digits == "Infinity" {
        return sign * f64::INFINITY;
    }
    if digits.is_empty() || !is_decimal_literal(digits) {
        return f64::NAN;
    }
    sign * digits.parse::<f64>().unwrap_or(f64::NAN)
}

/// The `StrDecimalLiteral` grammar, which is narrower than Rust's float parser.
///
/// Rust accepts `inf`, `nan`, `1e`, `.` and a leading `+`. None of those is a JavaScript number.
fn is_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut integer_digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        integer_digits += 1;
    }
    let mut fraction_digits = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            fraction_digits += 1;
        }
    }
    if integer_digits == 0 && fraction_digits == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] | 0x20) == b'e' {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exponent_digits = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            exponent_digits += 1;
        }
        if exponent_digits == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// A whole number's digits in a radix, or `NaN` if any is wrong.
///
/// Rounded exactly once, at the end, rather than at every digit. For radixes two to thirty-six, as
/// `0x`, `0o`, `0b` literals and `parseInt` with a radix.
pub(crate) fn radix_digits(text: &str, radix: u32) -> f64 {
    if text.is_empty() {
        return f64::NAN;
    }
    // How many bits a digit is worth, rounded up, four for hexadecimal, six for base thirty-four.
    let per_digit = (radix.max(2) - 1).bit_width() as usize;
    // What fits in a `u128` is converted by one correctly rounded cast, which is every string a
    // program is likely to write.
    if text.len() * per_digit <= 127 {
        let mut value: u128 = 0;
        for c in text.chars() {
            let Some(digit) = c.to_digit(radix) else {
                return f64::NAN;
            };
            value = value * u128::from(radix) + u128::from(digit);
        }
        return value as f64;
    }
    if !text.chars().all(|c| c.is_digit(radix)) {
        return f64::NAN;
    }
    long_digits(text, radix)
}

/// [`radix_digits`] of a run already known to be digits of `radix`, past what a `u128` holds.
pub(crate) fn long_digits(text: &str, radix: u32) -> f64 {
    // Decimal digits the standard library reads exactly, in time linear in them.
    if radix == 10 {
        return text.parse::<f64>().unwrap_or(f64::NAN);
    }
    // Leading zeros say nothing, and a number of more digits than a double can hold is infinite,
    // its value past two to the 1024th, so none of it is built.
    let significant = text.trim_start_matches('0');
    if significant.is_empty() {
        return 0.0;
    }
    if (significant.len() - 1) as f64 * f64::from(radix).log2() >= 1025.0 {
        return f64::INFINITY;
    }
    // Otherwise the exact value is built before it is rounded, a limb of digits at a time as a
    // `BigInt` is read.
    crate::heap::bigint::BigInt::parse(significant, radix).map_or(f64::NAN, |value| value.to_f64())
}

/// The whitespace `ToNumber` skips, which is every `WhiteSpace` and every `LineTerminator`.
fn is_string_whitespace(unit: u16) -> bool {
    matches!(
        unit,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// `ToInt32`, the value as a signed 32-bit integer, wrapping the way the bitwise operators do.
#[must_use]
pub(crate) fn to_int32(value: f64) -> i32 {
    to_uint32(value) as i32
}

/// `ToUint32`.
///
/// Not a cast, `2^32` is `0`, `-1` is `4294967295`, and `1e21` is whatever `1e21 mod 2^32` is.
/// Rust's `as` saturates instead, which would make `(1e21 | 0)` wrong.
#[must_use]
pub(crate) fn to_uint32(value: f64) -> u32 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let truncated = value.trunc();
    // An `f64 -> i64 -> u32` cast truncates as the modulo below does, in two instructions, and only
    // a magnitude past `2^53` needs the general form.
    if truncated.abs() < 9_007_199_254_740_992.0 {
        return truncated as i64 as u32;
    }
    let wrapped = truncated.rem_euclid(4_294_967_296.0);
    // `rem_euclid` gives a non-negative result, which is exactly the modulo the specification
    // wants, and it is now small enough for the cast to be exact.
    wrapped as u32
}

/// `ToIntegerOrInfinity`, truncated toward zero, with `NaN` becoming zero.
#[must_use]
pub(crate) fn to_integer_or_infinity(value: f64) -> f64 {
    if value.is_nan() {
        return 0.0;
    }
    if value == 0.0 || value.is_infinite() {
        return value;
    }
    value.trunc()
}

/// `ToLength`, clamped to `0 ..= 2^53 - 1`, which is what every array operation uses.
#[must_use]
pub(crate) fn to_length(value: f64) -> u64 {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let integer = to_integer_or_infinity(value);
    if integer <= 0.0 {
        return 0;
    }
    if integer >= MAX_SAFE {
        MAX_SAFE as u64
    } else {
        integer as u64
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn whole_numbers_are_the_same_in_every_radix_by_either_walk() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut values = vec![
            1.0,
            2.0,
            35.0,
            36.0,
            255.0,
            256.0,
            4_294_967_295.0,
            4_294_967_296.0,
            9_007_199_254_740_991.0,
            9_007_199_254_740_990.0,
            4_503_599_627_370_496.0,
        ];
        for _ in 0..4000 {
            values.push((next() >> (11 + next() % 52)) as f64);
        }
        for value in values {
            if value == 0.0 {
                continue;
            }
            for radix in (2..=36).filter(|&radix| radix != 10) {
                assert!(is_small_integer(value), "{value}");
                let mut exact = [0u8; 64];
                let start = integer_digits(&mut exact, 64, value as u64, radix);
                let mut floating = [0u8; 64];
                let from = float_integer_digits(&mut floating, 64, value, radix);
                assert_eq!(exact[start..], floating[from..], "{value} in base {radix}");
            }
        }
        // What is not whole, not below 2^53 or not a number takes the general walk.
        for value in [
            0.5,
            0.0,
            -0.0,
            9_007_199_254_740_992.0,
            1e21,
            f64::NAN,
            f64::INFINITY,
        ] {
            assert!(!is_small_integer(value.abs()), "{value}");
        }
    }

    use super::*;
    use rockjumper_syntax::Text;

    fn to_string_radix(value: f64, radix: u32) -> String {
        with_radix_digits(value, radix, |digits| {
            String::from_utf8(digits.to_vec()).expect("every digit written is ASCII")
        })
    }

    #[track_caller]
    fn shows(value: f64, expected: &str) {
        assert_eq!(to_string(value), expected, "{value:?}");
    }

    #[test]
    fn the_plain_cases() {
        shows(0.0, "0");
        shows(-0.0, "0");
        shows(1.0, "1");
        shows(-1.0, "-1");
        shows(1.5, "1.5");
        shows(f64::NAN, "NaN");
        shows(f64::INFINITY, "Infinity");
        shows(f64::NEG_INFINITY, "-Infinity");
        shows(123.0, "123");
        shows(0.5, "0.5");
    }

    #[test]
    fn the_cutovers_are_where_the_specification_puts_them() {
        // Twenty-one digits, and then exponential.
        shows(1e20, "100000000000000000000");
        shows(1e21, "1e+21");
        shows(1e-6, "0.000001");
        shows(1e-7, "1e-7");
        shows(1.2e21, "1.2e+21");
        shows(-1e21, "-1e+21");
    }

    #[test]
    fn the_digits_are_the_shortest_that_round_trip() {
        shows(0.1, "0.1");
        shows(0.1 + 0.2, "0.30000000000000004");
        shows(1.0 / 3.0, "0.3333333333333333");
        shows(f64::MAX, "1.7976931348623157e+308");
        shows(5e-324, "5e-324");
        shows(9_007_199_254_740_991.0, "9007199254740991");
        shows(123_456_789_012_345_680_000_000.0, "1.2345678901234569e+23");
    }

    #[test]
    fn adjacent_doubles_keep_ecmascript_decimal_spelling() {
        // Exact binary inputs. A round-trip check alone cannot tell apart different decimal strings
        // that denote the same double near a notation boundary.
        for (bits, expected) in [
            (0x3eb0_c6f7_a0b5_ed8c, "9.999999999999997e-7"),
            (0x3eb0_c6f7_a0b5_ed8d, "0.000001"),
            (0x3eb0_c6f7_a0b5_ed8e, "0.0000010000000000000002"),
            (0x444b_1ae4_d6e2_ef4f, "999999999999999900000"),
            (0x444b_1ae4_d6e2_ef50, "1e+21"),
            (0x444b_1ae4_d6e2_ef51, "1.0000000000000001e+21"),
            (0x43ab_c16d_674e_c801, "1000000000000000100"),
            (0x000f_ffff_ffff_ffff, "2.225073858507201e-308"),
        ] {
            let value = f64::from_bits(bits);
            shows(value, expected);
            assert_eq!(DecimalBuffer::new().format(value), expected);
            shows(-value, &format!("-{expected}"));
        }
    }

    #[test]
    fn a_short_decimal_is_written_as_ryu_writes_it() {
        // Decimals in steps of a thousandth and of awkward fractions, near the bounds and between,
        // each written as Ryū writes it, the short ones by their digits.
        let mut values = Vec::new();
        for step in [0.001, 0.01, 0.1, 0.125, 0.3, 1.0 / 3.0, 0.07, 0.999] {
            for at in 1..4000 {
                values.push(f64::from(at) * step);
            }
        }
        for scale in [1e3, 1e6, 1e9, 1e11, 999_999_999_999.0] {
            for fraction in [0.5, 0.25, 0.125, 0.001, 0.1, 0.3, 0.999, 0.0005] {
                values.push(scale + fraction);
                values.push(scale - fraction);
            }
        }
        values.extend([
            0.001,
            0.0011,
            0.0009,
            1e12 - 0.5,
            1e12 + 0.5,
            0.1 + 0.2,
            4.35,
            1.005,
        ]);
        let mut short = 0;
        for value in values {
            for value in [value, -value] {
                let expected = ryu_js::Buffer::new().format(value).to_owned();
                assert_eq!(DecimalBuffer::new().format(value), expected, "{value:e}");
                let bytes = DecimalBuffer::new().format_finite_bytes(value).to_vec();
                assert_eq!(bytes, expected.as_bytes(), "{value:e}");
                let mut buffer = [0; SHORT_DIGITS];
                short += usize::from(short_decimal(value, &mut buffer).is_some());
            }
        }
        assert!(short > 10_000, "the short path wrote {short}");
    }

    #[test]
    fn halfway_decimals_choose_the_even_last_digit() {
        // Both last digits round-trip, but `Number::toString`'s recommended nearest even rule
        // chooses the even one, which Rust's exponential formatter did not.
        for (bits, expected) in [
            (0x3e60_0000_0000_0000, "2.9802322387695312e-8"),
            (0x4310_0000_0000_0001, "1125899906842624.2"),
            (0x4305_61dd_08e8_7e02, "752322059505600.2"),
            (0x4310_fc54_4fd8_5139, "1195259668599886.2"),
            (0x4309_6fe8_3077_0ad2, "894989681746266.2"),
            (0x4300_5b4e_c556_103a, "575499187962375.2"),
            (0x4311_58a7_e8bc_5805, "1220638197880321.2"),
        ] {
            let value = f64::from_bits(bits);
            shows(value, expected);
            shows(-value, &format!("-{expected}"));
        }
    }

    #[test]
    fn other_radices() {
        assert_eq!(to_string_radix(255.0, 16), "ff");
        assert_eq!(to_string_radix(255.0, 2), "11111111");
        assert_eq!(to_string_radix(-10.0, 8), "-12");
        assert_eq!(to_string_radix(0.5, 2), "0.1");
        assert_eq!(to_string_radix(35.0, 36), "z");
        assert_eq!(to_string_radix(0.0, 16), "0");
        assert_eq!(to_string_radix(f64::NAN, 16), "NaN");
    }

    #[test]
    fn fractions_and_extremes_in_other_radices() {
        for (value, radix, expected) in [
            (
                0.1,
                2,
                "0.0001100110011001100110011001100110011001100110011001101",
            ),
            (0.1, 3, "0.0022002200220022002200220022002201"),
            (-0.1, 36, "-0.3lllllllllm"),
            (1.0 / 3.0, 3, "0.1"),
            (1.0 / 3.0, 36, "0.c"),
            (123.456, 16, "7b.74bc6a7ef9dc"),
            (-123.456, 7, "-234.312256641535441"),
            (563.07, 36, "fn.2ipx4biq"),
            (
                4_503_599_627_370_495.5,
                3,
                "210212120220220211102011121012020.2",
            ),
            (2f64.powi(60), 36, "8rc4kbdvss00"),
            (1e21, 7, "5135235413265003022600000"),
            (
                -1e21,
                2,
                "-1101100011010111001001101011011100010111011110101000000000000000000000",
            ),
            (0.5, 3, "0.1111111111111111111111111111111112"),
            (2.5, 5, "2.2222222222222222222222"),
            (0.75, 7, "0.5151515151515151515"),
            (35.999_999_999_999_99, 36, "z.zzzzzzzzz"),
            (-255.0, 2, "-11111111"),
            (-f64::INFINITY, 2, "-Infinity"),
        ] {
            assert_eq!(
                to_string_radix(value, radix),
                expected,
                "{value} in base {radix}"
            );
        }
        // The longest spellings, a subnormal's fraction and the largest double's integer part.
        for (value, radix, length, start, end) in [
            (5e-324, 36, 210, "0.0000000000", "00000000000003"),
            (f64::MIN_POSITIVE, 16, 258, "0.0000000000", "00000000000004"),
            (f64::MAX, 36, 199, "1a1e4vngaiqo", "00000000000000"),
        ] {
            let text = to_string_radix(value, radix);
            assert_eq!(text.len(), length, "{value} in base {radix}");
            assert!(text.starts_with(start) && text.ends_with(end), "{text}");
        }
    }

    #[track_caller]
    fn reads(text: &str, expected: f64) {
        let value = from_text(Text::from_str(text).as_ref());
        if expected.is_nan() {
            assert!(value.is_nan(), "{text:?} gave {value}");
        } else {
            assert_eq!(value, expected, "{text:?}");
        }
    }

    #[test]
    fn strings_to_numbers() {
        reads("1", 1.0);
        reads("  12  ", 12.0);
        reads("", 0.0);
        reads("   ", 0.0);
        reads("\n\t", 0.0);
        reads("-1.5", -1.5);
        reads("+1.5", 1.5);
        reads("1e3", 1000.0);
        reads("Infinity", f64::INFINITY);
        reads("-Infinity", f64::NEG_INFINITY);
        reads("0x10", 16.0);
        reads("0b101", 5.0);
        reads("0o17", 15.0);
        reads(".5", 0.5);
        reads("5.", 5.0);
    }

    #[test]
    fn strings_that_are_not_numbers() {
        // Every one of these is something Rust's own parser would accept or mishandle.
        reads("inf", f64::NAN);
        reads("nan", f64::NAN);
        reads("NaN", f64::NAN);
        reads("1_0", f64::NAN);
        reads("1e", f64::NAN);
        reads(".", f64::NAN);
        reads("--1", f64::NAN);
        reads("0x", f64::NAN);
        reads("-0x10", f64::NAN);
        reads("1 2", f64::NAN);
        reads("12abc", f64::NAN);
    }

    #[track_caller]
    fn number_text_in_both_encodings(text: &str, expected: f64) {
        let compact = Text::from_str(text);
        let wide: Vec<u16> = text.encode_utf16().collect();
        for body in [compact.as_ref(), TextRef::Utf16(&wide)] {
            let actual = from_text(body);
            if expected.is_nan() {
                assert!(actual.is_nan(), "{text:?}");
            } else {
                assert_eq!(actual.to_bits(), expected.to_bits(), "{text:?}");
            }
        }
    }

    #[test]
    fn borrowed_numeric_text_keeps_grammar_and_exact_rounding() {
        for (text, expected) in [
            ("", 0.0),
            (" \t\r\n", 0.0),
            ("-0", -0.0),
            ("+0", 0.0),
            ("-0.000e+10", -0.0),
            ("+.5", 0.5),
            ("-.5", -0.5),
            (".5e1", 5.0),
            (" Infinity\n", f64::INFINITY),
            ("12.", 12.0),
            ("1e+3", 1000.0),
            ("-1e-9999", -0.0),
            ("1e+9999", f64::INFINITY),
            ("Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("0xff", 255.0),
            ("0B101", 5.0),
            ("0O71", 57.0),
            ("9007199254740993", 9_007_199_254_740_992.0),
            ("9007199254740995", 9_007_199_254_740_996.0),
            ("-9007199254740993", -9_007_199_254_740_992.0),
            ("0x1000000000000081", 1_152_921_504_606_847_232.0),
        ] {
            number_text_in_both_encodings(text, expected);
        }
        for text in [
            "NaN",
            "inf",
            "nan",
            "Infinityx",
            "+",
            "-",
            ".",
            "1e",
            "1e+",
            "1e-",
            "1_000",
            "0xff_ff",
            "0b1_0",
            "0o7_1",
            "+0x1",
            "-0x1",
            "0x",
            "0b2",
            "0o8",
            "1 2",
            "1\u{00a0}2",
            "\u{0085}1",
            "\u{180e}1",
            "\u{200b}1",
            "\u{ff11}",
            "name",
            " title ",
            "I",
            "Infinit",
            "e5",
            "x1",
            "/1",
            ":1",
            ",1",
        ] {
            number_text_in_both_encodings(text, f64::NAN);
        }
        // The long radix path must still round once after parsing its exact integer.
        let exact = f64::from_bits(1183u64 << 52); // 2^160.
        number_text_in_both_encodings(&format!("0x1{}", "0".repeat(40)), exact);
        let tie = format!("0x1{}8{}", "0".repeat(13), "0".repeat(26));
        number_text_in_both_encodings(&tie, exact);
        let above_tie = format!("{}1", &tie[..tie.len() - 1]);
        number_text_in_both_encodings(&above_tie, f64::from_bits((1183u64 << 52) | 1));
        for units in [
            &[0xd800u16][..],
            &[0xdc00u16][..],
            &[u16::from(b'1'), 0xd800][..],
        ] {
            assert!(from_text(TextRef::Utf16(units)).is_nan());
        }
        // Latin-1 bytes that happen to be UTF-8 must not acquire Unicode meanings.
        assert!(from_text(TextRef::Latin1(&[0xc2, 0xa0, b'1'])).is_nan());
    }

    #[test]
    fn borrowed_numeric_text_uses_ecmascript_whitespace_in_both_encodings() {
        for unit in [
            0x0009, 0x000a, 0x000b, 0x000c, 0x000d, 0x0020, 0x00a0, 0x1680, 0x2000, 0x2001, 0x2002,
            0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f,
            0x205f, 0x3000, 0xfeff,
        ] {
            let space = char::from_u32(unit).unwrap();
            number_text_in_both_encodings(&format!("{space}-0{space}"), -0.0);
            number_text_in_both_encodings(&format!("{space}0x11{space}"), 17.0);
            number_text_in_both_encodings(&format!("{space}{space}"), 0.0);
            number_text_in_both_encodings(&format!("1{space}2"), f64::NAN);
        }
    }

    #[test]
    fn negative_zero_reads_back_as_negative_zero() {
        assert!(from_text(Text::from_str("-0").as_ref()).is_sign_negative());
    }

    #[test]
    fn the_integer_conversions_wrap_rather_than_saturate() {
        assert_eq!(to_uint32(0.0), 0);
        assert_eq!(to_uint32(-1.0), u32::MAX);
        assert_eq!(to_uint32(4_294_967_296.0), 0);
        assert_eq!(to_uint32(4_294_967_297.0), 1);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(2_147_483_648.0), i32::MIN);
        assert_eq!(to_int32(f64::NAN), 0);
        assert_eq!(to_int32(f64::INFINITY), 0);
        // The case a plain `as` would get wrong by saturating.
        assert_eq!(to_int32(1e21), to_int32(1e21));
        assert_eq!(
            to_uint32(1e21),
            (1e21f64.rem_euclid(4_294_967_296.0)) as u32
        );
    }

    #[test]
    fn lengths_are_clamped_not_wrapped() {
        assert_eq!(to_length(-1.0), 0);
        assert_eq!(to_length(f64::NAN), 0);
        assert_eq!(to_length(3.7), 3);
        assert_eq!(to_length(f64::INFINITY), 9_007_199_254_740_991);
        assert_eq!(to_length(1e300), 9_007_199_254_740_991);
    }

    #[test]
    fn every_double_round_trips_through_the_text() {
        // The property that matters, whatever `String(x)` produces, `Number` reads back as `x`.
        let values = [
            0.1,
            1.0 / 3.0,
            1e-320,
            f64::MAX,
            f64::MIN_POSITIVE,
            5e-324,
            1e21,
            1e20,
            1.797_693_134_862_315_7e308,
            -0.000_001_5,
            123_456_789.123_456_79,
        ];
        for value in values {
            let text = to_string(value);
            let back = from_text(Text::from_str(&text).as_ref());
            assert_eq!(back.to_bits(), value.to_bits(), "{value} became {text:?}");
        }
    }
}
