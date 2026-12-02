// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The decimal arithmetic and the rounding `Intl.NumberFormat` writes numbers with.

/// A number the formatter can hold exactly, its digits and where the point is.
///
/// `digits` has no leading or trailing zeros, so a value has one spelling, and the empty vector is
/// zero. Else `value = Σ digits[i] × 10^(exponent - i)`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) struct Decimal {
    pub(super) digits: Vec<u8>,
    pub(super) exponent: i32,
}

impl Decimal {
    pub(crate) fn zero() -> Self {
        Self::default()
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    /// The power of ten of the leading digit, which is `floor(log10(self))`.
    ///
    /// Meaningless for zero, and every caller checks first.
    pub(crate) fn magnitude(&self) -> i32 {
        self.exponent
    }

    /// This value times a small whole number.
    ///
    /// Only what reading a hexadecimal literal needs, which is why the factor is a `u32` and there
    /// is no general multiplication.
    pub(crate) fn times(&self, factor: u32) -> Self {
        if self.is_zero() || factor == 0 {
            return Self::zero();
        }
        let digits = multiply(&self.digits, factor);
        Self::from_digits(
            digits.clone(),
            self.exponent + digits.len() as i32 - self.digits.len() as i32,
        )
    }

    /// This value plus a single digit, which is the other half of reading one.
    pub(crate) fn plus(&self, addend: u32) -> Self {
        if addend == 0 {
            return self.clone();
        }
        let low = self.lowest().min(0);
        let mut digits = self.window(self.exponent.max(0), low);
        let mut carry = u64::from(addend);
        for digit in digits.iter_mut().rev() {
            if carry == 0 {
                break;
            }
            let total = u64::from(*digit) + carry;
            *digit = (total % 10) as u8;
            carry = total / 10;
        }
        let mut top = self.exponent.max(0);
        while carry > 0 {
            digits.insert(0, (carry % 10) as u8);
            carry /= 10;
            top += 1;
        }
        Self::from_digits(digits, top)
    }

    /// A double's exact value, which for a large one differs from its print.
    ///
    /// A duration's fields are mathematical values, not the shortest round-tripping decimal. Only
    /// for a value with nothing after the point.
    pub(crate) fn from_integral_f64(value: f64) -> Self {
        let value = value.abs();
        if !value.is_finite() {
            return Self::zero();
        }
        if value < 9_007_199_254_740_992.0 {
            // Below 2^53 every integer is exactly a double and prints as itself.
            return Self::parse(&crate::numeric::to_string(value))
                .map_or_else(Self::zero, |(_, d)| d);
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32 - 1075;
        let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
        let mut out = Self::parse(&mantissa.to_string()).map_or_else(Self::zero, |(_, d)| d);
        for _ in 0..exponent.max(0) {
            out = out.times(2);
        }
        out
    }

    /// The sum of two non-negative values, exactly.
    ///
    /// A duration folds sub-second units into its seconds, past what a double holds, so the digits
    /// are added.
    pub(crate) fn plus_decimal(&self, other: &Self) -> Self {
        if self.is_zero() {
            return other.clone();
        }
        if other.is_zero() {
            return self.clone();
        }
        let top = self.exponent.max(other.exponent) + 1;
        let low = self.lowest().min(other.lowest());
        let mut digits = Vec::with_capacity((top - low + 1) as usize);
        let mut carry = 0u8;
        for power in low..=top {
            let total = self.digit_at(power) + other.digit_at(power) + carry;
            digits.push(total % 10);
            carry = total / 10;
        }
        debug_assert_eq!(carry, 0, "one extra place is always enough for a carry");
        digits.reverse();
        Self::from_digits(digits, top)
    }

    /// Whether there is nothing after the point.
    pub(crate) fn is_integer(&self) -> bool {
        self.is_zero() || self.lowest() >= 0
    }

    /// The value scaled by a power of ten, one field's change.
    pub(crate) fn scaled(&self, power: i32) -> Self {
        if self.is_zero() {
            return Self::zero();
        }
        Self {
            digits: self.digits.clone(),
            exponent: self.exponent + power,
        }
    }

    /// Builds one from a decimal string already known to be well-formed.
    ///
    /// `StringNumericLiteral`'s decimal half. [`None`] for anything else, which the caller makes
    /// `not-a-number`.
    pub(crate) fn parse(text: &str) -> Option<(bool, Self)> {
        let mut rest = text;
        let mut negative = false;
        if let Some(after) = rest.strip_prefix('-') {
            negative = true;
            rest = after;
        } else if let Some(after) = rest.strip_prefix('+') {
            rest = after;
        }
        let (mantissa, exponent) = match rest.find(['e', 'E']) {
            Some(at) => {
                let power: i32 = rest[at + 1..].parse().ok()?;
                (&rest[..at], power)
            }
            None => (rest, 0),
        };
        let (whole, fraction) = match mantissa.find('.') {
            Some(at) => (&mantissa[..at], &mantissa[at + 1..]),
            None => (mantissa, ""),
        };
        if whole.is_empty() && fraction.is_empty() {
            return None;
        }
        if !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        // The leading digit's power of ten before leading zeros drop, `10^(whole.len() - 1)`, a
        // value without a whole part starting one below the point.
        let mut digits: Vec<u8> = whole
            .bytes()
            .chain(fraction.bytes())
            .map(|byte| byte - b'0')
            .collect();
        let leading = digits.iter().position(|digit| *digit != 0);
        let Some(leading) = leading else {
            return Some((negative, Self::zero()));
        };
        let power = whole.len() as i32 - 1 - leading as i32 + exponent;
        digits.drain(..leading);
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Some((
            negative,
            Self {
                digits,
                exponent: power,
            },
        ))
    }

    /// The digits between two powers of ten, zeros where the value has none.
    ///
    /// Both bounds inclusive, `from` above `to`, so `window(2, 0)` of `45.6` is `[0, 4, 5]`.
    pub(super) fn window(&self, from: i32, to: i32) -> Vec<u8> {
        (to..=from)
            .rev()
            .map(|power| self.digit_at(power))
            .collect()
    }

    /// The digit standing for one power of ten, or zero.
    pub(super) fn digit_at(&self, power: i32) -> u8 {
        if self.is_zero() || power > self.exponent {
            return 0;
        }
        let index = (self.exponent - power) as usize;
        self.digits.get(index).copied().unwrap_or(0)
    }

    /// The lowest power of ten the value has a non-zero digit at.
    pub(super) fn lowest(&self) -> i32 {
        if self.is_zero() {
            return 0;
        }
        self.exponent - self.digits.len() as i32 + 1
    }

    /// Builds a value from digits standing for powers `from` down to `from - digits.len() + 1`.
    pub(super) fn from_digits(mut digits: Vec<u8>, from: i32) -> Self {
        let leading = digits.iter().position(|digit| *digit != 0);
        let Some(leading) = leading else {
            return Self::zero();
        };
        let exponent = from - leading as i32;
        digits.drain(..leading);
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Self { digits, exponent }
    }

    /// The value as a plain decimal string, with no sign and no exponent.
    ///
    /// `fraction` says how many places after the point to write, padding with zeros. `integer` says
    /// the least number of places before it.
    pub(crate) fn render(&self, integer: usize, fraction: usize) -> String {
        let high = i32::max(self.exponent.max(0), integer as i32 - 1);
        let low = -(fraction as i32);
        let mut out = String::with_capacity((high - low + 2) as usize);
        for power in (low..=high).rev() {
            if power == -1 {
                out.push('.');
            }
            out.push((b'0' + self.digit_at(power)) as char);
        }
        out
    }
}

/// The rounding modes once the sign is folded in, as `GetUnsignedRoundingMode` makes them.
///
/// Away from zero, toward zero, and the three ways of breaking a tie.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Unsigned {
    /// Always down, toward zero.
    Zero,
    /// Always up, away from zero.
    Infinity,
    /// Nearest, ties toward zero.
    HalfZero,
    /// Nearest, ties away from zero.
    HalfInfinity,
    /// Nearest, ties to the even neighbor.
    HalfEven,
}

/// `GetUnsignedRoundingMode`, a mode and a sign, folded into one of the five.
pub(crate) fn unsigned_rounding_mode(mode: &str, negative: bool) -> Unsigned {
    match (mode, negative) {
        ("ceil", false) | ("floor", true) | ("expand", _) => Unsigned::Infinity,
        ("ceil", true) | ("floor", false) | ("trunc", _) => Unsigned::Zero,
        ("halfCeil", false) | ("halfFloor", true) | ("halfExpand", _) => Unsigned::HalfInfinity,
        ("halfCeil", true) | ("halfFloor", false) | ("halfTrunc", _) => Unsigned::HalfZero,
        _ => Unsigned::HalfEven,
    }
}

/// What a rounding produced.
#[derive(Clone, Debug)]
pub(crate) struct Rounded {
    /// The digits, with a point if there is a fraction. No sign.
    pub(crate) formatted: String,
    /// The rounded value, unsigned.
    pub(crate) value: Decimal,
    /// How many digits are before the point, which is what `minimumIntegerDigits` pads out to.
    pub(crate) integer_digits: usize,
    /// The power of ten this was rounded to, comparing two roundings' precision.
    ///
    /// The smaller magnitude kept more of the number.
    pub(crate) magnitude: i32,
}

/// `ApplyUnsignedRoundingMode`, by what the digits say.
///
/// `keep` is the truncated value, `step` one grid step and `remainder` the cut digits, compared
/// with half a step as digit strings. Answers whether to round up to `keep + step`.
pub(super) fn rounds_up(
    remainder: &[u8],
    half_of_step: &[u8],
    keep_is_even: bool,
    mode: Unsigned,
) -> bool {
    if remainder.iter().all(|digit| *digit == 0) {
        return false;
    }
    match mode {
        Unsigned::Zero => false,
        Unsigned::Infinity => true,
        _ => match remainder.cmp(half_of_step) {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Equal => match mode {
                Unsigned::HalfZero => false,
                Unsigned::HalfInfinity => true,
                _ => !keep_is_even,
            },
        },
    }
}

/// `ToRawFixed`, rounding to places after the point and to a multiple of an increment.
pub(crate) fn to_raw_fixed(
    value: &Decimal,
    minimum: usize,
    maximum: usize,
    increment: u32,
    mode: Unsigned,
) -> Rounded {
    let places = maximum as i32;
    // `n` is the value in units of the last place kept, the digits from the leading one down to
    // `10^-maximum`, as an integer.
    let high = value.exponent.max(0);
    let mut kept = value.window(high, -places);
    let remainder: Vec<u8> = if value.lowest() < -places {
        value.window(-places - 1, value.lowest())
    } else {
        Vec::new()
    };

    if increment == 1 {
        let last_is_even = kept.last().copied().unwrap_or(0) % 2 == 0;
        if rounds_up(&remainder, &[5], last_is_even, mode) {
            add_one(&mut kept);
        }
    } else {
        // The grid is a multiple of `increment` last-place units, so the remainder compared is what
        // dividing by it leaves.
        let step = increment
            .to_string()
            .into_bytes()
            .iter()
            .map(|byte| byte - b'0')
            .collect::<Vec<u8>>();
        let (quotient, modulus) = divide(&kept, increment);
        let mut left: Vec<u8> = modulus
            .to_string()
            .into_bytes()
            .iter()
            .map(|byte| byte - b'0')
            .collect();
        // Aligned against the step, so that seven left over out of fifty compares against
        // twenty-five and not against two.
        while left.len() < step.len() {
            left.insert(0, 0);
        }
        left.extend_from_slice(&remainder);
        let mut half = halve(&step);
        let width = left.len().max(half.len());
        left.resize(width, 0);
        half.resize(width, 0);
        let even = quotient.last().copied().unwrap_or(0) % 2 == 0;
        let scaled = if rounds_up(&left, &half, even, mode) {
            let mut next = quotient;
            add_one(&mut next);
            multiply(&next, increment)
        } else {
            multiply(&quotient, increment)
        };
        kept = scaled;
    }

    // The digits now stand for powers from `high` down to `-maximum`, unless carrying added one.
    let top = high + (kept.len() as i32 - (high + places + 1));
    let rounded = Decimal::from_digits(kept, top);
    let cut = maximum - minimum;
    let formatted = trimmed(&rounded, 1, maximum, cut);
    let integer_digits = integer_digits(&rounded);
    Rounded {
        formatted,
        value: rounded,
        integer_digits,
        magnitude: -places,
    }
}

/// `ToRawPrecision`, round to a number of significant digits.
pub(crate) fn to_raw_precision(
    value: &Decimal,
    minimum: usize,
    maximum: usize,
    mode: Unsigned,
) -> Rounded {
    if value.is_zero() {
        let formatted = if minimum > 1 {
            format!("0.{}", "0".repeat(minimum - 1))
        } else {
            "0".to_string()
        };
        return Rounded {
            formatted,
            value: Decimal::zero(),
            integer_digits: 1,
            magnitude: 1 - maximum as i32,
        };
    }
    let top = value.exponent;
    let last = top - maximum as i32 + 1;
    let mut kept = value.window(top, last);
    let remainder: Vec<u8> = if value.lowest() < last {
        value.window(last - 1, value.lowest())
    } else {
        Vec::new()
    };
    let even = kept.last().copied().unwrap_or(0) % 2 == 0;
    if rounds_up(&remainder, &[5], even, mode) {
        add_one(&mut kept);
    }
    // Carrying can make `999` into `1000`, which is one digit further up.
    let carried = kept.len() as i32 - maximum as i32;
    let rounded = Decimal::from_digits(kept, top + carried);
    let magnitude = last + carried;
    let integer = (rounded.exponent + 1).max(1) as usize;
    let fraction = (-magnitude).max(0) as usize;
    let cut = maximum - minimum;
    let formatted = trimmed(&rounded, integer, fraction, cut);
    Rounded {
        formatted,
        value: rounded,
        integer_digits: integer,
        magnitude,
    }
}

/// How many digits a value has before the point, which is at least one.
pub(super) fn integer_digits(value: &Decimal) -> usize {
    if value.is_zero() {
        1
    } else {
        (value.exponent + 1).max(1) as usize
    }
}

/// Renders a rounded value without up to `cut` trailing zeros, and then the point.
pub(super) fn trimmed(value: &Decimal, integer: usize, fraction: usize, cut: usize) -> String {
    let mut out = value.render(integer, fraction);
    if !out.contains('.') {
        return out;
    }
    let mut cut = cut;
    while cut > 0 && out.ends_with('0') {
        out.pop();
        cut -= 1;
    }
    if out.ends_with('.') {
        out.pop();
    }
    out
}

/// Adds one to a digit string, growing it by a place where it carries through.
pub(super) fn add_one(digits: &mut Vec<u8>) {
    for digit in digits.iter_mut().rev() {
        if *digit < 9 {
            *digit += 1;
            return;
        }
        *digit = 0;
    }
    digits.insert(0, 1);
}

/// Long division by a small number, the quotient's digits, and the remainder.
pub(super) fn divide(digits: &[u8], divisor: u32) -> (Vec<u8>, u32) {
    let mut quotient = Vec::with_capacity(digits.len());
    let mut carry: u64 = 0;
    for &digit in digits {
        carry = carry * 10 + u64::from(digit);
        quotient.push((carry / u64::from(divisor)) as u8);
        carry %= u64::from(divisor);
    }
    (quotient, carry as u32)
}

/// Long multiplication by a small number, keeping the digit string's alignment.
pub(super) fn multiply(digits: &[u8], factor: u32) -> Vec<u8> {
    let mut out = vec![0u8; digits.len()];
    let mut carry: u64 = 0;
    for (index, &digit) in digits.iter().enumerate().rev() {
        let total = u64::from(digit) * u64::from(factor) + carry;
        out[index] = (total % 10) as u8;
        carry = total / 10;
    }
    while carry > 0 {
        out.insert(0, (carry % 10) as u8);
        carry /= 10;
    }
    out
}

/// Half of a digit string, to one extra place, what a tie is compared against.
pub(super) fn halve(digits: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(digits.len() + 1);
    let mut carry = 0u8;
    for &digit in digits {
        let value = carry * 10 + digit;
        out.push(value / 2);
        carry = value % 2;
    }
    out.push(carry * 5);
    out
}
