// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Arbitrary-precision integers.
//!
//! Normalized little-endian 32-bit limbs, small magnitudes inline in the arena entry and larger
//! ones spilled. Arithmetic is sign and magnitude, as the specification describes, and the bitwise
//! operators convert to two's complement and back where they are written.

use std::ops::Deref;

use smallvec::{SmallVec, smallvec};

use super::cage::{Cage, GRANULE, SweepPlan, Sweeper};
use super::digits;

mod reciprocal;
pub(crate) mod toom;
use reciprocal::Divisor;

/// The divisor's and the quotient's length from which a division is by the divisor's reciprocal.
///
/// Making the reciprocal costs a few products of the divisor's length, which a long division of
/// these lengths costs more than.
const RECIPROCAL_FROM: usize = 200;

/// The power's length from which the digits by halves divide by its reciprocal, made once for the
/// many numbers its level divides.
const POWER_RECIPROCAL_FROM: usize = 64;

// Match SmallVec's pointer/capacity storage so inline limbs do not enlarge the value.
/// One limb of a magnitude, sixty-four bits.
///
/// The schoolbook loops are quadratic in limbs, so a wider limb quarters the multiplies.
pub(crate) type Limb = u64;
/// Two limbs' worth, holding a product of two limbs or a sum with its carry.
type Wide = u128;
/// How wide a limb is, public since two places outside this file walk magnitudes.
pub(crate) const LIMB_BITS: usize = Limb::BITS as usize;

/// The most limbs a number has, a little under 2^30 bits.
///
/// More is a `RangeError` (`Maximum BigInt size exceeded`).
pub(crate) const MAX_LIMBS: usize = ((1 << 30) - 1) / 64;

/// The most bits a number has, [`MAX_LIMBS`] whole limbs.
pub(crate) const MAX_BITS: usize = MAX_LIMBS * 64;
/// How many limbs live in the object rather than on the heap, two pointers' worth.
///
/// Four made every slot, clone and copy larger, which cost more than the spill it saved.
const INLINE_LIMBS: usize = 2 * size_of::<usize>() / size_of::<Limb>();
type Limbs = SmallVec<[Limb; INLINE_LIMBS]>;

/// How many limbs a magnitude has once its leading zeros are gone.
fn significant(limbs: &[Limb]) -> usize {
    limbs
        .iter()
        .rposition(|&limb| limb != 0)
        .map_or(0, |top| top + 1)
}

/// A made number's sign and length, no leading zeros, and no negative zero.
fn sealed(negative: bool, limbs: &[Limb]) -> (bool, usize) {
    let len = significant(limbs);
    (negative && len != 0, len)
}

/// What a long operation asks between its pieces, whether to give up.
///
/// A piece is a few milliseconds' work, so a termination stops a long product, division or
/// conversion soon after. The unfinished answer is not handed out, the termination is thrown.
pub(crate) trait Asks: Copy {
    /// Whether nothing can ask, so the short ways serve as they did.
    const NEVER: bool = false;

    /// Whether to stop now.
    fn asked(self) -> bool;
}

/// Never asked, for the operations of numbers no piece of which is long.
#[derive(Clone, Copy)]
pub(crate) struct Never;

impl Asks for Never {
    const NEVER: bool = true;

    #[inline(always)]
    fn asked(self) -> bool {
        false
    }
}

/// Asked by the engine's termination word.
#[derive(Clone, Copy)]
pub(crate) struct Stop<'a>(pub(crate) &'a std::sync::atomic::AtomicU32);

impl Asks for Stop<'_> {
    #[inline]
    fn asked(self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed) != 0
    }
}

/// An engine with no interrupt handle, which nothing can terminate.
impl Asks for Option<Stop<'_>> {
    #[inline]
    fn asked(self) -> bool {
        self.is_some_and(Asks::asked)
    }
}

thread_local! {
    /// The room a long division works in, kept between divisions.
    static SCRATCH: std::cell::RefCell<Vec<Limb>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A big integer's handle, its cell's place in the cage in granules.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct BigIntId(u32);

impl BigIntId {
    /// The handle a value carries, not public, as `Id::from_raw` is not.
    #[inline]
    #[must_use]
    pub(crate) const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// What a value carries.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// One arbitrary-precision integer, zero being unsigned and empty, so `-0n` is `0n`.
///
/// Owned in a `SmallVec` (`BigInt`, the default) or read where its cell lies (`BigRef`), every
/// operation asked of either.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct BigInt<L = Limbs> {
    /// Whether it is below zero.
    pub negative: bool,
    /// The magnitude, least significant limb first, with no leading zero limbs.
    pub(crate) limbs: L,
}

/// A big integer read where it lies, its sign and a view of its limbs.
pub(crate) type BigRef<'a> = BigInt<&'a [Limb]>;

impl BigInt {
    /// Zero.
    #[must_use]
    pub(crate) const fn zero() -> Self {
        Self {
            negative: false,
            limbs: Limbs::new_const(),
        }
    }

    /// From a sign and the words of a magnitude, least significant first.
    #[must_use]
    pub(crate) fn from_words(negative: bool, words: &[Limb]) -> Self {
        let mut out = Self {
            negative,
            limbs: Limbs::from_slice(words),
        };
        out.trim();
        out
    }

    /// From a signed 64-bit integer.
    #[must_use]
    pub(crate) fn from_i64(value: i64) -> Self {
        let negative = value < 0;
        let magnitude = value.unsigned_abs();
        let mut out = Self {
            negative,
            limbs: smallvec![magnitude],
        };
        out.trim();
        out
    }

    /// From a signed 128-bit integer.
    ///
    /// For Temporal, whose instants count nanoseconds up to 8.64e21 either way, past an `i64`.
    #[must_use]
    pub(crate) fn from_i128(value: i128) -> Self {
        let negative = value < 0;
        let magnitude = value.unsigned_abs();
        let mut out = Self {
            negative,
            limbs: (0..2)
                .map(|n| (magnitude >> (LIMB_BITS * n)) as Limb)
                .collect(),
        };
        out.trim();
        out
    }

    /// From an unsigned 64-bit integer, which does not fit in an `i64`.
    #[must_use]
    pub(crate) fn from_u64(value: u64) -> Self {
        let mut out = Self {
            negative: false,
            limbs: smallvec![value],
        };
        out.trim();
        out
    }

    /// From a double that is already a whole number.
    #[must_use]
    pub(crate) fn from_f64(value: f64) -> Self {
        // Peeling a limb at a time, from the bottom, `%` on a double is exact while the value is a
        // whole number, which it is throughout, and a whole double below 2^64 converts exactly.
        const SCALE: f64 = 18_446_744_073_709_551_616.0;
        if !value.is_finite() || value == 0.0 {
            return Self::zero();
        }
        let negative = value < 0.0;
        let mut magnitude = value.abs().trunc();
        let mut limbs = Limbs::new();
        while magnitude >= 1.0 {
            let low = magnitude % SCALE;
            limbs.push(low as Limb);
            magnitude = (magnitude - low) / SCALE;
        }
        let mut out = Self { negative, limbs };
        out.trim();
        out
    }

    /// Drops leading zero limbs, and makes `-0` into `0`.
    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
        if self.limbs.is_empty() {
            self.negative = false;
        }
        if self.limbs.spilled() && self.limbs.len() <= INLINE_LIMBS {
            self.limbs.shrink_to_fit();
        }
    }

    /// How the magnitudes compare, ignoring sign.
    fn compare_magnitude(a: &[Limb], b: &[Limb]) -> std::cmp::Ordering {
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        for (x, y) in a.iter().rev().zip(b.iter().rev()) {
            if x != y {
                return x.cmp(y);
            }
        }
        std::cmp::Ordering::Equal
    }

    /// An owned number made by an operation writing into given room ([`BigInts::make`]).
    fn made(room: usize, write: impl FnOnce(&mut [Limb]) -> (bool, usize)) -> Self {
        let mut limbs: Limbs = smallvec![0; room];
        let (negative, len) = write(&mut limbs);
        limbs.truncate(len);
        if limbs.spilled() && len <= INLINE_LIMBS {
            limbs.shrink_to_fit();
        }
        Self { negative, limbs }
    }

    /// The reciprocal of a normalized limb, `floor((2^128 - 1) / d) - 2^64`, top bit set.
    ///
    /// Möller and Granlund's method replaces each two-by-one word division, which no machine here
    /// has, with two multiplies and corrections. Computed once per division.
    fn reciprocal(d: Limb) -> Limb {
        debug_assert!(d & (1 << (LIMB_BITS - 1)) != 0, "the divisor is normalized");
        // The last one is kept, since modular arithmetic divides by one modulus over and over.
        thread_local! {
            static LAST: std::cell::Cell<(Limb, Limb)> = const { std::cell::Cell::new((0, 0)) };
        }
        let (held, inverse) = LAST.get();
        if held == d {
            return inverse;
        }
        // The quotient lies in `[2^64, 2^65)` for any `d` with its top bit set, so taking the low
        // word *is* the subtraction of `2^64` the definition asks for.
        let inverse = (Wide::MAX / Wide::from(d)) as Limb;
        LAST.set((d, inverse));
        inverse
    }

    /// `(u1:u0) / d`, and the remainder, for a normalized `d` and a `u1` below it.
    fn div2by1(u1: Limb, u0: Limb, d: Limb, v: Limb) -> (Limb, Limb) {
        debug_assert!(u1 < d, "the quotient fits a limb");
        let wide =
            Wide::from(v) * Wide::from(u1) + ((Wide::from(u1) << LIMB_BITS) | Wide::from(u0));
        let (mut q1, q0) = ((wide >> LIMB_BITS) as Limb, wide as Limb);
        q1 = q1.wrapping_add(1);
        let mut r = u0.wrapping_sub(q1.wrapping_mul(d));
        if r > q0 {
            q1 = q1.wrapping_sub(1);
            r = r.wrapping_add(d);
        }
        if r >= d {
            q1 += 1;
            r -= d;
        }
        (q1, r)
    }

    /// Long division in base 2^64, Knuth's algorithm D, operands normalized and nonzero.
    ///
    /// The quotient's limbs go to `quotient`, the remainder's `divisor.len()` to `remainder`, both
    /// untrimmed, the work done in `scratch` without allocating.
    fn divide_magnitude(
        dividend: &[Limb],
        divisor: &[Limb],
        quotient: Option<&mut [Limb]>,
        remainder: Option<&mut [Limb]>,
        scratch: &mut Vec<Limb>,
    ) {
        Self::divide_magnitude_until(dividend, divisor, quotient, remainder, scratch, Never);
    }

    /// [`BigInt::divide_magnitude`], asking `stop` before each limb of the quotient.
    #[inline(always)]
    fn divide_magnitude_until(
        dividend: &[Limb],
        divisor: &[Limb],
        mut quotient: Option<&mut [Limb]>,
        remainder: Option<&mut [Limb]>,
        scratch: &mut Vec<Limb>,
        stop: impl Asks,
    ) {
        if divisor.len() == 1 {
            // Normalized so that the reciprocal above applies, the dividend is shifted by the same
            // amount as it is walked, and the remainder shifted back at the end.
            let shift = divisor[0].leading_zeros();
            let d = divisor[0] << shift;
            let inverse = Self::reciprocal(d);
            let up = |at: usize| -> Limb {
                let low = dividend.get(at).copied().unwrap_or(0);
                if shift == 0 {
                    return low;
                }
                let below = at
                    .checked_sub(1)
                    .and_then(|at| dividend.get(at).copied())
                    .unwrap_or(0);
                (low << shift) | (below >> (Limb::BITS - shift))
            };
            // What the shift pushed past the top limb is the first remainder, and it is below `d`.
            let mut rest = if shift == 0 {
                0
            } else {
                dividend[dividend.len() - 1] >> (Limb::BITS - shift)
            };
            for i in (0..dividend.len()).rev() {
                let (digit, left) = Self::div2by1(rest, up(i), d, inverse);
                if let Some(quotient) = quotient.as_deref_mut() {
                    quotient[i] = digit;
                }
                rest = left;
            }
            if let Some(remainder) = remainder {
                remainder[0] = rest >> shift;
            }
            return;
        }

        // A set top bit bounds each estimate to two above the digit, the remainder a limb longer
        // for carries.
        let n = divisor.len();
        let shift = divisor[n - 1].leading_zeros();
        scratch.clear();
        scratch.resize(n + dividend.len() + 1, 0);
        let (normalized, rest) = scratch.split_at_mut(n);
        // `digits` shifted up by the normalization into `into`, whose limb past theirs, where it
        // has one, takes what came out of the top.
        let shift_into = |into: &mut [Limb], digits: &[Limb]| {
            let mut carry: Limb = 0;
            for (out, &digit) in into.iter_mut().zip(digits) {
                *out = (digit << shift) | carry;
                carry = if shift == 0 {
                    0
                } else {
                    digit >> (Limb::BITS - shift)
                };
            }
            match into.get_mut(digits.len()) {
                Some(top) => *top = carry,
                None => debug_assert_eq!(carry, 0, "a normalized divisor loses no bit"),
            }
        };
        // A divisor whose top bit is already set needs no normalizing, and is read where it is,
        // every cryptographic modulus on this suite is such a divisor.
        let denominator: &[Limb] = if shift == 0 {
            divisor
        } else {
            shift_into(normalized, divisor);
            normalized
        };
        shift_into(rest, dividend);
        let top = Wide::from(denominator[n - 1]);
        let next = Wide::from(denominator[n - 2]);
        // One past the largest limb, the estimate below is capped at the largest.
        let base: Wide = 1 << LIMB_BITS;
        let inverse = Self::reciprocal(denominator[n - 1]);
        for j in (0..=dividend.len() - n).rev() {
            if stop.asked() {
                return;
            }
            let pair = (Wide::from(rest[j + n]) << LIMB_BITS) | Wide::from(rest[j + n - 1]);
            // The estimate without a wide division, the largest digit where the top limbs agree.
            let (mut digit, mut residual) = if Wide::from(rest[j + n]) >= top {
                (base - 1, pair - (base - 1) * top)
            } else {
                let (q, r) =
                    Self::div2by1(rest[j + n], rest[j + n - 1], denominator[n - 1], inverse);
                (Wide::from(q), Wide::from(r))
            };
            // `digit * next` is up to two limbs wide and so is the comparison, which is why the
            // whole estimate is done a limb wider than the limbs it produces.
            while residual < base
                && digit * next > ((residual << LIMB_BITS) | Wide::from(rest[j + n - 2]))
            {
                digit -= 1;
                residual += top;
            }

            // Subtracts digit times divisor, adding it back once where the estimate was still high.
            let q = digit as Limb;
            let window = &mut rest[j..=j + n];
            let (top_limb, low) = window.split_last_mut().expect("the window is n + 1 limbs");
            let (mut carry, mut borrow): (Limb, bool) = (0, false);
            for (limb, &d) in low.iter_mut().zip(denominator.iter()) {
                let product = Wide::from(q) * Wide::from(d) + Wide::from(carry);
                carry = (product >> LIMB_BITS) as Limb;
                let (value, first) = limb.overflowing_sub(product as Limb);
                let (value, second) = value.overflowing_sub(Limb::from(borrow));
                *limb = value;
                borrow = first || second;
            }
            let (value, first) = top_limb.overflowing_sub(carry);
            let (value, second) = value.overflowing_sub(Limb::from(borrow));
            *top_limb = value;
            let mut q = q;
            if first || second {
                q -= 1;
                let mut carry = false;
                for (limb, &d) in low.iter_mut().zip(denominator.iter()) {
                    let (sum, first) = limb.overflowing_add(d);
                    let (sum, second) = sum.overflowing_add(Limb::from(carry));
                    *limb = sum;
                    carry = first || second;
                }
                *top_limb = top_limb.wrapping_add(Limb::from(carry));
            }
            if let Some(quotient) = quotient.as_deref_mut() {
                quotient[j] = q;
            }
        }
        // The final remainder has n limbs at most, still normalized, shifted back as it is copied
        // out of the scratch.
        if let Some(remainder) = remainder {
            for (i, out) in remainder[..n].iter_mut().enumerate() {
                *out = if shift == 0 {
                    rest[i]
                } else {
                    (rest[i] >> shift) | (rest[i + 1] << (Limb::BITS - shift))
                };
            }
        }
    }

    /// Back the other way, given that the top bit says whether it is negative.
    fn from_twos_complement(mut limbs: Limbs) -> Self {
        let sign_bit: Limb = 1 << (LIMB_BITS - 1);
        let negative = limbs.last().is_some_and(|&top| top & sign_bit != 0);
        if negative {
            let mut carry = true;
            for slot in &mut limbs {
                let (value, over) = (!*slot).overflowing_add(Limb::from(carry));
                *slot = value;
                carry = over;
            }
        }
        let mut out = Self { negative, limbs };
        out.trim();
        out
    }

    /// Reads digits in a radix. `None` for anything that is not exactly a number.
    #[must_use]
    pub(crate) fn parse(text: &str, radix: u32) -> Option<Self> {
        Self::parse_until(text, radix, Never)
    }

    /// [`BigInt::parse`], a long text's joins asking `stop` between them.
    #[inline(always)]
    pub(crate) fn parse_until(text: &str, radix: u32, stop: impl Asks) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return Some(Self::zero());
        }
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text.strip_prefix('+').unwrap_or(text)),
        };
        if digits.is_empty() {
            return None;
        }
        // Digits gathered a limb at a time, a power-of-two radix by bits, any other in limb-sized
        // groups.
        let mut limbs = Limbs::new();
        if radix.is_power_of_two() {
            let bits = radix.trailing_zeros();
            let (mut gathered, mut held): (Wide, u32) = (0, 0);
            for c in digits.chars().rev() {
                gathered |= Wide::from(c.to_digit(radix)?) << held;
                held += bits;
                if held >= Limb::BITS {
                    limbs.push(gathered as Limb);
                    gathered >>= Limb::BITS;
                    held -= Limb::BITS;
                }
            }
            limbs.push(gathered as Limb);
        } else {
            // The most digits whose value fits a limb, whatever they are.
            let group = (1..=Limb::BITS)
                .take_while(|&count| Limb::from(radix).checked_pow(count).is_some())
                .last()
                .unwrap_or(1) as usize;
            // Read off the bytes as they stand, every digit of a radix up to thirty-six is ASCII,
            // and a byte of anything else is no digit, which ends the parse as a wrong one does.
            let digits = digits.as_bytes();
            // The first group takes what the others leave, so that every later one is whole.
            let first = match digits.len() % group {
                0 => group,
                rest => rest,
            };
            if digits.len() >= HALVED_FROM * group {
                // Made by sums and products, so already without leading zeros.
                let mut out = parse_by_halves(digits, radix, group, first, stop)?;
                out.negative = negative && !out.is_zero();
                return Some(out);
            }
            let mut start = 0;
            let mut end = first;
            while start < digits.len() {
                let value = digits[start..end]
                    .iter()
                    .try_fold(0, |value: Limb, &byte| {
                        Some(
                            value * Limb::from(radix)
                                + Limb::from(char::from(byte).to_digit(radix)?),
                        )
                    })?;
                let scale = Limb::from(radix).pow((end - start) as u32);
                let mut carry = Wide::from(value);
                for limb in &mut limbs {
                    let total = Wide::from(*limb) * Wide::from(scale) + carry;
                    *limb = total as Limb;
                    carry = total >> LIMB_BITS;
                }
                if carry != 0 {
                    limbs.push(carry as Limb);
                }
                (start, end) = (end, end + group);
            }
        }
        let mut out = Self { negative, limbs };
        out.trim();
        Some(out)
    }

    /// How much memory it occupies.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        size_of::<Self>()
            + if self.limbs.spilled() {
                self.limbs.capacity() * size_of::<Limb>()
            } else {
                0
            }
    }
}

impl<L: Deref<Target = [Limb]>> BigInt<L> {
    /// Whether it is zero.
    #[must_use]
    pub(crate) fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// As an `i128`, if it fits.
    #[must_use]
    pub(crate) fn to_i128(&self) -> Option<i128> {
        if self.limbs.len() > 2 {
            return None;
        }
        let mut magnitude = 0u128;
        for (n, &limb) in self.limbs.iter().enumerate() {
            magnitude |= u128::from(limb) << (LIMB_BITS * n);
        }
        if self.negative {
            if magnitude > 1 << 127 {
                return None;
            }
            return Some((magnitude as i128).wrapping_neg());
        }
        i128::try_from(magnitude).ok()
    }

    /// The low sixty-four bits in two's complement, wrapping as `ToBigInt64` does.
    #[must_use]
    pub(crate) fn low_u64(&self) -> u64 {
        let magnitude = self.limbs.first().copied().unwrap_or(0);
        if self.negative {
            magnitude.wrapping_neg()
        } else {
            magnitude
        }
    }

    /// Against a double, exactly, `None` for `NaN`.
    ///
    /// The double is split into its whole part and remainder, the whole compared as a `BigInt`,
    /// since `9007199254740993n` and `9007199254740992` are one `f64`.
    #[must_use]
    pub(crate) fn compare_f64(&self, value: f64) -> Option<std::cmp::Ordering> {
        use std::cmp::Ordering;
        if value.is_nan() {
            return None;
        }
        if value == f64::INFINITY {
            return Some(Ordering::Less);
        }
        if value == f64::NEG_INFINITY {
            return Some(Ordering::Greater);
        }
        // `floor`, not `trunc`, -1.5 sits between -2 and -1, and it is -2 that a whole number
        // comparison has to start from.
        let floor = value.floor();
        let ordering = self.compare(&BigInt::from_f64(floor));
        if ordering != Ordering::Equal {
            return Some(ordering);
        }
        // Equal to the whole number below it, so anything left over puts the double ahead.
        Some(if value > floor {
            Ordering::Less
        } else {
            Ordering::Equal
        })
    }

    /// How many bits the magnitude takes, none for zero.
    #[must_use]
    pub(crate) fn bit_length(&self) -> usize {
        self.limbs.last().map_or(0, |top| {
            (self.limbs.len() - 1) * LIMB_BITS + (LIMB_BITS - top.leading_zeros() as usize)
        })
    }

    /// As a double, rounding when it does not fit, which is what `Number(1n << 2000n)` does.
    #[must_use]
    pub(crate) fn to_f64(&self) -> f64 {
        let Some(&top) = self.limbs.last() else {
            return 0.0;
        };
        let bits = (self.limbs.len() - 1) * LIMB_BITS + (LIMB_BITS - top.leading_zeros() as usize);
        // Past what a double can hold at all. The sign says which infinity.
        if bits > 1024 {
            return if self.negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        // Small enough to be exact, which is the overwhelmingly common case.
        if bits <= 53 {
            let magnitude = self.limbs.first().copied().unwrap_or(0);
            let exact = magnitude as f64;
            return if self.negative { -exact } else { exact };
        }
        // Everything else is rounded once, here, from the mantissa, round bit and sticky bits,
        // never per limb.
        let drop = bits - 54;
        let (whole, part) = (drop / LIMB_BITS, drop % LIMB_BITS);
        let mut sticky = self.limbs[..whole].iter().any(|&limb| limb != 0);
        if !sticky && part > 0 {
            sticky = self.limbs[whole] & Limb::wrapping_shl(1, part as u32).wrapping_sub(1) != 0;
        }
        // Two limbs is a hundred and twenty-eight bits, and the window is fifty-four wide starting
        // less than a limb into the first, so it always lies inside them.
        let mut acc: Wide = 0;
        for (n, &limb) in self.limbs.iter().enumerate().skip(whole).take(2) {
            acc |= Wide::from(limb) << (LIMB_BITS * (n - whole));
        }
        let window = ((acc >> part) & (Wide::wrapping_shl(1, 54) - 1)) as u64;
        let mut mantissa = window >> 1;
        // Round to nearest, ties to even, the dropped bit decides, and a tie is broken by whether
        // anything at all was below it and otherwise by the mantissa's last bit.
        if window & 1 == 1 && (sticky || mantissa & 1 == 1) {
            mantissa += 1;
        }
        let scaled = (mantissa as f64) * crate::numeric::pow2(drop as i32 + 1);
        if self.negative { -scaled } else { scaled }
    }

    /// As an `i64`, if it fits.
    #[must_use]
    pub(crate) fn to_i64(&self) -> Option<i64> {
        if self.limbs.len() > 1 {
            return None;
        }
        let magnitude = self.limbs.first().copied().unwrap_or(0);
        if self.negative {
            if magnitude > 1 << 63 {
                return None;
            }
            return Some((magnitude as i64).wrapping_neg());
        }
        i64::try_from(magnitude).ok()
    }

    /// As a `u64`, if it fits, a non-negative magnitude of one limb.
    ///
    /// The counterpart of [`BigInt::to_i64`], for `BigUint64Array` elements and wasm `i64`s. Not
    /// [`BigInt::low_u64`], which wraps.
    #[must_use]
    pub(crate) fn to_u64(&self) -> Option<u64> {
        if self.negative || self.limbs.len() > 1 {
            return None;
        }
        Some(self.limbs.first().copied().unwrap_or(0))
    }

    /// How two whole numbers compare.
    #[must_use]
    pub(crate) fn compare<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
    ) -> std::cmp::Ordering {
        match (self.negative, other.negative) {
            (false, true) => std::cmp::Ordering::Greater,
            (true, false) => std::cmp::Ordering::Less,
            (false, false) => BigInt::compare_magnitude(&self.limbs, &other.limbs),
            (true, true) => BigInt::compare_magnitude(&other.limbs, &self.limbs),
        }
    }

    /// The power of two its magnitude is, `k` where it is `±2^k`.
    #[must_use]
    pub(crate) fn power_of_two(&self) -> Option<usize> {
        let (&top, below) = self.limbs.split_last()?;
        (top.is_power_of_two() && below.iter().all(|&limb| limb == 0))
            .then(|| below.len() * LIMB_BITS + top.trailing_zeros() as usize)
    }

    /// The room `self % 2^bits` needs.
    #[must_use]
    pub(crate) fn low_bits_room(&self, bits: usize) -> usize {
        self.limbs.len().min(bits.div_ceil(LIMB_BITS))
    }

    /// `self % ±2^bits` into `out` ([`BigInt::low_bits_room`]), keeping the sign.
    pub(crate) fn low_bits_into(&self, bits: usize, out: &mut [Limb]) -> (bool, usize) {
        let len = self.low_bits_room(bits);
        out[..len].copy_from_slice(&self.limbs[..len]);
        let part = bits % LIMB_BITS;
        if part != 0 && len == bits.div_ceil(LIMB_BITS) {
            out[len - 1] &= (1 << part) - 1;
        }
        sealed(self.negative, &out[..len])
    }

    /// `self / ±2^bits`, truncating toward zero, into `out`, which has the dividend's length.
    pub(crate) fn shifted_down_into(
        &self,
        bits: usize,
        negative: bool,
        out: &mut [Limb],
    ) -> (bool, usize) {
        let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
        let Some(above) = self.limbs.get(whole..) else {
            return (false, 0);
        };
        for (i, out) in out[..above.len()].iter_mut().enumerate() {
            let high = if part == 0 {
                0
            } else {
                above
                    .get(i + 1)
                    .map_or(0, |&limb| limb << (LIMB_BITS - part))
            };
            *out = above[i] >> part | high;
        }
        sealed(negative, &out[..above.len()])
    }

    /// The room `self << bits` needs ([`BigInt::shifted_up_into`]).
    #[must_use]
    pub(crate) fn shifted_up_room(&self, bits: usize) -> usize {
        self.limbs.len() + bits / LIMB_BITS + 1
    }

    /// `self << bits` into `out` ([`BigInt::shifted_up_room`]), without an owned number first.
    pub(crate) fn shifted_up_into(&self, bits: usize, out: &mut [Limb]) -> (bool, usize) {
        let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
        out[..whole].fill(0);
        let mut carry: Limb = 0;
        for (index, &limb) in self.limbs.iter().enumerate() {
            out[whole + index] = (limb << part) | carry;
            carry = if part == 0 {
                0
            } else {
                limb >> (LIMB_BITS - part)
            };
        }
        let len = whole + self.limbs.len() + 1;
        out[len - 1] = carry;
        sealed(self.negative, &out[..len])
    }

    /// The room `self >> bits` needs ([`BigInt::arithmetic_shifted_down_into`]).
    #[must_use]
    pub(crate) fn arithmetic_shifted_down_room(&self, bits: usize) -> usize {
        self.limbs.len().saturating_sub(bits / LIMB_BITS) + 1
    }

    /// `self >> bits` into `out`, rounding toward minus infinity.
    ///
    /// As `-1n >> 1n === -1n` says, with [`BigInt::arithmetic_shifted_down_room`]. What
    /// [`BigInt::shift`] makes, without an owned number first.
    pub(crate) fn arithmetic_shifted_down_into(
        &self,
        bits: usize,
        out: &mut [Limb],
    ) -> (bool, usize) {
        let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
        let mut len = self.limbs.len().saturating_sub(whole);
        for (index, slot) in out[..len].iter_mut().enumerate() {
            let at = whole + index;
            let high = if part == 0 {
                0
            } else {
                self.limbs
                    .get(at + 1)
                    .map_or(0, |&limb| limb << (LIMB_BITS - part))
            };
            *slot = self.limbs[at] >> part | high;
        }
        let dropped = self.limbs[..whole.min(self.limbs.len())]
            .iter()
            .any(|&limb| limb != 0)
            || (part != 0
                && self
                    .limbs
                    .get(whole)
                    .is_some_and(|&limb| limb & ((1 << part) - 1) != 0));
        if self.negative && dropped {
            out[len] = 0;
            for slot in &mut out[..=len] {
                let (value, over) = slot.overflowing_add(1);
                *slot = value;
                if !over {
                    break;
                }
            }
            len += 1;
        }
        sealed(self.negative, &out[..len])
    }

    /// The room `&`, `|` or `^` needs ([`BigInt::bitwise_into`]), a limb more for the sign bit.
    #[must_use]
    pub(crate) fn bitwise_room<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> usize {
        self.limbs.len().max(other.limbs.len()) + 1
    }

    /// `&`, `|` or `^` into `out` ([`BigInt::bitwise_room`]), in two's complement.
    pub(crate) fn bitwise_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        op: impl Fn(Limb, Limb) -> Limb,
        out: &mut [Limb],
    ) -> (bool, usize) {
        // Two unsigned numbers combine limb by limb, the answer unsigned too.
        if !self.negative && !other.negative {
            let (long, short): (&[Limb], &[Limb]) = if self.limbs.len() >= other.limbs.len() {
                (&self.limbs, &other.limbs)
            } else {
                (&other.limbs, &self.limbs)
            };
            for (index, slot) in out[..long.len()].iter_mut().enumerate() {
                *slot = op(long[index], short.get(index).copied().unwrap_or(0));
            }
            return sealed(false, &out[..long.len()]);
        }
        let count = self.bitwise_room(other);
        for ((slot, a), b) in out[..count]
            .iter_mut()
            .zip(self.twos_complement(count))
            .zip(other.twos_complement(count))
        {
            *slot = op(a, b);
        }
        let negative = out[count - 1] >> (LIMB_BITS - 1) == 1;
        if negative {
            let mut carry = true;
            for slot in &mut out[..count] {
                let (value, over) = (!*slot).overflowing_add(Limb::from(carry));
                *slot = value;
                carry = over;
            }
        }
        sealed(negative, &out[..count])
    }

    /// Whether its magnitude is below `other`'s.
    #[must_use]
    pub(crate) fn magnitude_below<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> bool {
        BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less
    }

    /// An owned copy, whatever holds the limbs.
    #[must_use]
    pub(crate) fn to_owned(&self) -> BigInt {
        BigInt {
            negative: self.negative,
            limbs: Limbs::from_slice(&self.limbs),
        }
    }

    /// Read where it lies.
    #[must_use]
    pub(crate) fn as_ref(&self) -> BigRef<'_> {
        BigInt {
            negative: self.negative,
            limbs: &self.limbs,
        }
    }

    /// The same number with the other sign.
    #[must_use]
    pub(crate) fn negate(&self) -> BigInt {
        let mut out = self.to_owned();
        if !out.is_zero() {
            out.negative = !out.negative;
        }
        out
    }

    /// A number read where it lies with the other sign.
    fn flipped(&self) -> BigRef<'_> {
        BigInt {
            negative: !self.negative && !self.is_zero(),
            limbs: &self.limbs,
        }
    }

    /// The room a sum or difference needs, the longer and a limb for the carry.
    #[must_use]
    pub(crate) fn sum_room<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> usize {
        self.limbs.len().max(other.limbs.len()) + 1
    }

    /// `self + other` into `out` ([`BigInt::sum_room`]), answering the sign and trimmed length.
    ///
    /// Shared by [`BigInt::add`] and [`BigInts::make`]. Always inlined.
    #[inline(always)]
    pub(crate) fn add_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
    ) -> (bool, usize) {
        let (a, b): (&[Limb], &[Limb]) = (&self.limbs, &other.limbs);
        let (negative, len) = if self.negative == other.negative {
            let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
            (self.negative, digits::add(out, long, short))
        } else if BigInt::compare_magnitude(a, b) == std::cmp::Ordering::Less {
            digits::sub(out, b, a);
            (other.negative, b.len())
        } else {
            digits::sub(out, a, b);
            (self.negative, a.len())
        };
        sealed(negative, &out[..len])
    }

    /// `self - other` into `out`, as [`BigInt::add_into`], the other read with the other sign.
    #[inline(always)]
    pub(crate) fn sub_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
    ) -> (bool, usize) {
        self.add_into(&other.flipped(), out)
    }

    /// Addition.
    #[must_use]
    pub(crate) fn add<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> BigInt {
        BigInt::made(self.sum_room(other), |out| self.add_into(other, out))
    }

    /// Subtraction.
    #[must_use]
    pub(crate) fn sub<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> BigInt {
        BigInt::made(self.sum_room(other), |out| self.sub_into(other, out))
    }

    /// The room a product needs, both lengths.
    #[must_use]
    pub(crate) fn product_room<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> usize {
        self.limbs.len() + other.limbs.len()
    }

    /// `self * other` into `out`, which has [`BigInt::product_room`], as [`BigInt::add_into`].
    pub(crate) fn mul_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
    ) -> (bool, usize) {
        if self.is_zero() || other.is_zero() {
            return (false, 0);
        }
        let (a, b): (&[Limb], &[Limb]) = (&self.limbs, &other.limbs);
        let out = &mut out[..a.len() + b.len()];
        // `x * x` is one number read twice, and a square is a little over half a product's work.
        if core::ptr::eq(a, b) {
            digits::square(out, a);
        } else {
            digits::mul(out, a, b);
        }
        sealed(self.negative != other.negative, out)
    }

    /// Multiplication, schoolbook.
    #[must_use]
    pub(crate) fn mul<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> BigInt {
        BigInt::made(self.product_room(other), |out| self.mul_into(other, out))
    }

    /// [`BigInt::mul_into`] for long factors, by halves from [`digits::SPLIT_FROM`] limbs.
    ///
    /// `stop` is asked between the halves.
    pub(crate) fn mul_into_until<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
        stop: impl Asks,
    ) -> (bool, usize) {
        if self.is_zero() || other.is_zero() {
            return (false, 0);
        }
        let (a, b): (&[Limb], &[Limb]) = (&self.limbs, &other.limbs);
        let out = &mut out[..a.len() + b.len()];
        digits::product(out, a, b, stop);
        sealed(self.negative != other.negative, out)
    }

    /// [`BigInt::mul`] by [`BigInt::mul_into_until`].
    #[must_use]
    pub(crate) fn mul_until<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        stop: impl Asks,
    ) -> BigInt {
        BigInt::made(self.product_room(other), |out| {
            self.mul_into_until(other, out, stop)
        })
    }

    /// [`BigInt::quotient_into`], asking `stop` as [`BigInt::divmod_until`] does.
    pub(crate) fn quotient_into_until<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
        stop: impl Asks,
    ) -> (bool, usize) {
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            return (false, 0);
        }
        let room = self.quotient_room(other);
        if self.reciprocal_pays(other) {
            // Asked to stop, the quotient is left unfinished and never read.
            if let Some((quotient, _)) = self.divided_by_reciprocal(other, stop) {
                out[..room].fill(0);
                out[..quotient.limbs.len()].copy_from_slice(&quotient.limbs);
            }
            return sealed(self.negative != other.negative, &out[..room]);
        }
        SCRATCH.with_borrow_mut(|scratch| {
            BigInt::divide_magnitude_until(
                &self.limbs,
                &other.limbs,
                Some(&mut *out),
                None,
                scratch,
                stop,
            );
        });
        sealed(self.negative != other.negative, &out[..room])
    }

    /// [`BigInt::remainder_into`], asking `stop` as [`BigInt::divmod_until`] does.
    pub(crate) fn remainder_into_until<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
        stop: impl Asks,
    ) -> (bool, usize) {
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            out[..self.limbs.len()].copy_from_slice(&self.limbs);
            return (self.negative, self.limbs.len());
        }
        let room = other.limbs.len();
        if self.reciprocal_pays(other) {
            // Asked to stop, the remainder is left unfinished and never read.
            if let Some((_, remainder)) = self.divided_by_reciprocal(other, stop) {
                out[..room].fill(0);
                out[..remainder.limbs.len()].copy_from_slice(&remainder.limbs);
            }
            return sealed(self.negative, &out[..room]);
        }
        SCRATCH.with_borrow_mut(|scratch| {
            BigInt::divide_magnitude_until(
                &self.limbs,
                &other.limbs,
                None,
                Some(&mut *out),
                scratch,
                stop,
            );
        });
        sealed(self.negative, &out[..room])
    }

    /// Whether a division of these lengths is by the divisor's reciprocal ([`RECIPROCAL_FROM`]).
    fn reciprocal_pays<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> bool {
        other.limbs.len() >= RECIPROCAL_FROM
            && self.limbs.len() >= other.limbs.len() + RECIPROCAL_FROM
    }

    /// The magnitudes' quotient and remainder by the divisor's reciprocal, `None` where `stop`
    /// asked.
    #[cold]
    #[inline(never)]
    fn divided_by_reciprocal<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        stop: impl Asks,
    ) -> Option<(BigInt, BigInt)> {
        let dividend = BigInt {
            negative: false,
            limbs: Limbs::from_slice(&self.limbs),
        };
        let divisor = BigInt {
            negative: false,
            limbs: Limbs::from_slice(&other.limbs),
        };
        Divisor::new(&divisor, stop)?.divmod(&dividend, stop)
    }

    /// The room a quotient by `other` needs, none where `other` is the larger.
    #[must_use]
    pub(crate) fn quotient_room<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> usize {
        (self.limbs.len() + 1).saturating_sub(other.limbs.len())
    }

    /// The room a remainder by `other` needs, the shorter of the two.
    #[must_use]
    pub(crate) fn remainder_room<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> usize {
        self.limbs.len().min(other.limbs.len())
    }

    /// `self / other`, truncating, into `out` ([`BigInt::quotient_room`]), `other` not zero.
    pub(crate) fn quotient_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
    ) -> (bool, usize) {
        debug_assert!(
            !other.is_zero(),
            "a division by zero is the caller's to refuse"
        );
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            return (false, 0);
        }
        SCRATCH.with_borrow_mut(|scratch| {
            BigInt::divide_magnitude(&self.limbs, &other.limbs, Some(&mut *out), None, scratch);
        });
        sealed(
            self.negative != other.negative,
            &out[..self.quotient_room(other)],
        )
    }

    /// `self % other` into `out` ([`BigInt::remainder_room`]), `other` not zero.
    pub(crate) fn remainder_into<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        out: &mut [Limb],
    ) -> (bool, usize) {
        debug_assert!(
            !other.is_zero(),
            "a division by zero is the caller's to refuse"
        );
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            out[..self.limbs.len()].copy_from_slice(&self.limbs);
            return (self.negative, self.limbs.len());
        }
        SCRATCH.with_borrow_mut(|scratch| {
            BigInt::divide_magnitude(&self.limbs, &other.limbs, None, Some(&mut *out), scratch);
        });
        sealed(self.negative, &out[..other.limbs.len()])
    }

    /// `a / b`, truncating toward zero, so `(-7n) / 2n` is `-3n`, `None` for a zero divisor.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn quotient<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> Option<BigInt> {
        (!other.is_zero()).then(|| {
            BigInt::made(self.quotient_room(other), |out| {
                self.quotient_into(other, out)
            })
        })
    }

    /// `a % b`, with the dividend's sign. `None` for a divisor of zero.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn remainder<M: Deref<Target = [Limb]>>(&self, other: &BigInt<M>) -> Option<BigInt> {
        (!other.is_zero()).then(|| {
            BigInt::made(self.remainder_room(other), |out| {
                self.remainder_into(other, out)
            })
        })
    }

    /// Both in one division, for `toString`, `None` for a zero divisor.
    #[must_use]
    pub(crate) fn divmod<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
    ) -> Option<(BigInt, BigInt)> {
        self.divmod_until(other, Never)
    }

    /// [`BigInt::divmod`], asking `stop` before each limb of the quotient.
    pub(crate) fn divmod_until<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        stop: impl Asks,
    ) -> Option<(BigInt, BigInt)> {
        if other.is_zero() {
            return None;
        }
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            return Some((BigInt::zero(), self.to_owned()));
        }
        if self.reciprocal_pays(other) {
            // Asked to stop, the answer is zero and never read.
            let (mut quotient, mut remainder) = self
                .divided_by_reciprocal(other, stop)
                .unwrap_or((BigInt::zero(), BigInt::zero()));
            quotient.negative = self.negative != other.negative && !quotient.is_zero();
            remainder.negative = self.negative && !remainder.is_zero();
            return Some((quotient, remainder));
        }
        Some(self.long_division(other, stop))
    }

    /// [`BigInt::divmod_until`] by Knuth's long division whatever the lengths, the divisor nonzero.
    fn long_division<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        stop: impl Asks,
    ) -> (BigInt, BigInt) {
        if BigInt::compare_magnitude(&self.limbs, &other.limbs) == std::cmp::Ordering::Less {
            return (BigInt::zero(), self.to_owned());
        }
        let (mut quotient, mut remainder): (Limbs, Limbs) = (
            smallvec![0; self.quotient_room(other)],
            smallvec![0; other.limbs.len()],
        );
        SCRATCH.with_borrow_mut(|scratch| {
            BigInt::divide_magnitude_until(
                &self.limbs,
                &other.limbs,
                Some(&mut quotient),
                Some(&mut remainder),
                scratch,
                stop,
            );
        });
        let (q, r) = (
            sealed(self.negative != other.negative, &quotient),
            sealed(self.negative, &remainder),
        );
        quotient.truncate(q.1);
        remainder.truncate(r.1);
        (
            BigInt {
                negative: q.0,
                limbs: quotient,
            },
            BigInt {
                negative: r.0,
                limbs: remainder,
            },
        )
    }

    /// The magnitude shifted up by whole bits.
    fn shift_left_bits(&self, bits: usize) -> BigInt {
        if self.is_zero() {
            return BigInt::zero();
        }
        let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
        let mut limbs: Limbs = smallvec![0; whole];
        let mut carry: Limb = 0;
        for &limb in self.limbs.iter() {
            limbs.push((limb << part) | carry);
            carry = if part == 0 {
                0
            } else {
                limb >> (LIMB_BITS - part)
            };
        }
        if carry != 0 {
            limbs.push(carry);
        }
        let mut out = BigInt {
            negative: self.negative,
            limbs,
        };
        out.trim();
        out
    }

    /// The magnitude shifted down, rounding a negative number toward minus infinity.
    fn shift_right_bits(&self, bits: usize) -> BigInt {
        let (whole, part) = (bits / LIMB_BITS, bits % LIMB_BITS);
        if whole >= self.limbs.len() {
            return if self.negative {
                BigInt::from_i64(-1)
            } else {
                BigInt::zero()
            };
        }
        let mut limbs = Limbs::with_capacity(self.limbs.len() - whole);
        for index in whole..self.limbs.len() {
            let low = self.limbs[index] >> part;
            let high = if part == 0 {
                0
            } else {
                self.limbs.get(index + 1).copied().unwrap_or(0) << (LIMB_BITS - part)
            };
            limbs.push(low | high);
        }
        let mut out = BigInt {
            negative: self.negative,
            limbs,
        };
        out.trim();
        if self.negative {
            // Any bit shifted off the bottom means the truncated answer is one too high.
            let dropped = (0..bits).any(|index| {
                index / LIMB_BITS < self.limbs.len()
                    && (self.limbs[index / LIMB_BITS] >> (index % LIMB_BITS)) & 1 == 1
            });
            if dropped {
                out = out.sub(&BigInt::from_i64(1));
            }
        }
        out
    }

    /// `None` when the shift is too large to represent, a `RangeError`.
    #[must_use]
    pub(crate) fn shift<M: Deref<Target = [Limb]>>(&self, count: &BigInt<M>) -> Option<BigInt> {
        let Some(amount) = count.to_i64() else {
            // A shift of more than nine quintillion either way, down is zero or minus one, up is
            // more memory than exists.
            return if count.negative {
                Some(if self.negative {
                    BigInt::from_i64(-1)
                } else {
                    BigInt::zero()
                })
            } else if self.is_zero() {
                Some(BigInt::zero())
            } else {
                None
            };
        };
        if amount >= 0 {
            if self.is_zero() {
                return Some(BigInt::zero());
            }
            let bits = usize::try_from(amount).ok()?;
            if bits > MAX_BITS - self.bit_length() {
                return None;
            }
            return Some(self.shift_left_bits(bits));
        }
        // `unsigned_abs`, because the count may be -2^63, whose negation no `i64` holds.
        let bits = usize::try_from(amount.unsigned_abs()).unwrap_or(usize::MAX);
        Some(self.shift_right_bits(bits))
    }

    /// `**`. Returns `None` for a negative exponent, which is a `RangeError`.
    #[must_use]
    pub(crate) fn pow<M: Deref<Target = [Limb]>>(&self, exponent: &BigInt<M>) -> Option<BigInt> {
        self.pow_until(exponent, Never)
    }

    /// [`BigInt::pow`], its products by [`BigInt::mul_until`] where something can ask.
    #[inline(always)]
    pub(crate) fn pow_until<M: Deref<Target = [Limb]>, S: Asks>(
        &self,
        exponent: &BigInt<M>,
        stop: S,
    ) -> Option<BigInt> {
        if exponent.negative {
            return None;
        }
        // Trivial bases and exponents are settled first, since `1n ** (10n ** 30n)` must answer.
        if exponent.is_zero() {
            return Some(BigInt::from_i64(1));
        }
        if self.is_zero() {
            return Some(BigInt::zero());
        }
        if *self.limbs == [1] {
            // `-1n` alternates, so only the last bit of the exponent decides.
            let odd = self.negative && exponent.limbs.first().is_some_and(|limb| limb & 1 == 1);
            return Some(BigInt::from_i64(if odd { -1 } else { 1 }));
        }
        let power = exponent.to_i64()?;
        let power_bits = usize::try_from(power)
            .ok()
            .filter(|&power| power <= MAX_BITS)?;
        // `±2^k` to a power is a shift, `2n ** n` for `n` up to the limit is one allocation, not
        // thirty squarings of ever larger numbers.
        if let Some(k) = self.power_of_two() {
            let bits = k.checked_mul(power_bits).filter(|&bits| bits < MAX_BITS)?;
            let magnitude = BigInt::from_i64(1).shift_left_bits(bits);
            let negative = self.negative && power & 1 == 1;
            return Some(if negative {
                magnitude.negate()
            } else {
                magnitude
            });
        }
        // The answer has at least `(b - 1) * power + 1` bits for a base of `b`, past the limit
        // there, it is refused before anything is multiplied.
        if (self.bit_length() - 1)
            .checked_mul(power_bits)
            .is_none_or(|bits| bits >= MAX_BITS)
        {
            return None;
        }
        // Square and multiply from the top bit down, squaring nothing the answer does not use.
        let mut result = self.to_owned();
        for bit in (0..63 - power.leading_zeros()).rev() {
            if 2 * result.limbs.len() > MAX_LIMBS {
                return None;
            }
            if S::NEVER {
                result = result.mul(&result);
                if power >> bit & 1 == 1 {
                    result = result.mul(self);
                }
                continue;
            }
            result = result.mul_until(&result, stop);
            if power >> bit & 1 == 1 {
                result = result.mul_until(self, stop);
            }
            if stop.asked() {
                return Some(result);
            }
        }
        (result.limbs.len() <= MAX_LIMBS).then_some(result)
    }

    /// The two's-complement limbs of a number, `count` of them.
    ///
    /// This is where sign-and-magnitude meets the bitwise operators, a negative number's infinite
    /// two's-complement form is its magnitude inverted plus one, extended with ones for ever.
    fn twos_complement(&self, count: usize) -> impl Iterator<Item = Limb> + '_ {
        let mut carry = self.negative;
        (0..count).map(move |index| {
            let limb = self.limbs.get(index).copied().unwrap_or(0);
            if self.negative {
                let (word, next) = (!limb).overflowing_add(Limb::from(carry));
                carry = next;
                word
            } else {
                limb
            }
        })
    }

    /// `&`, `|` and `^`, chosen by the operator.
    #[must_use]
    pub(crate) fn bitwise<M: Deref<Target = [Limb]>>(
        &self,
        other: &BigInt<M>,
        op: fn(Limb, Limb) -> Limb,
    ) -> BigInt {
        // One limb more than either needs, so the sign bit of the result has room to be itself.
        let count = self.limbs.len().max(other.limbs.len()) + 1;
        let a = self.twos_complement(count);
        let b = other.twos_complement(count);
        // Consume both representations as streams. Only the result needs storage.
        let limbs = a.zip(b).map(|(x, y)| op(x, y)).collect();
        BigInt::from_twos_complement(limbs)
    }

    /// `~x`, which is `-x - 1`.
    #[must_use]
    pub(crate) fn not(&self) -> BigInt {
        self.negate().sub(&BigInt::from_i64(1))
    }

    /// The digits in a radix from two to thirty-six.
    ///
    /// A power-of-two radix is read off the limbs. Any other takes a chunk of digits per division
    /// by its largest power under 2^32.
    #[must_use]
    pub(crate) fn to_string_radix(&self, radix: u32) -> String {
        String::from_utf8(self.to_radix_digits(radix)).expect("digits and a sign are ASCII")
    }

    /// [`BigInt::to_string_radix`]'s digits as bytes.
    #[must_use]
    pub(crate) fn to_radix_digits(&self, radix: u32) -> Vec<u8> {
        if self.is_zero() {
            return vec![b'0'];
        }
        let limbs = &self.limbs[..significant(&self.limbs)];
        // Least significant digit first, reversed at the end.
        let mut out: Vec<u8> = Vec::with_capacity(limbs.len() * LIMB_BITS);
        if radix.is_power_of_two() {
            let bits = radix.trailing_zeros() as usize;
            let mask = Limb::from(radix - 1);
            let top = limbs.len() - 1;
            let total = top * LIMB_BITS + (LIMB_BITS - limbs[top].leading_zeros() as usize);
            let mut at = 0;
            while at < total {
                let (limb, shift) = (at / LIMB_BITS, at % LIMB_BITS);
                let mut value = limbs[limb] >> shift;
                if shift + bits > LIMB_BITS && limb < top {
                    value |= limbs[limb + 1] << (LIMB_BITS - shift);
                }
                out.push(DIGITS[(value & mask) as usize]);
                at += bits;
            }
        } else {
            let mut halves = halves_of(limbs);
            if limbs.len() >= HALVED_FROM {
                let number = BigInt {
                    negative: false,
                    limbs: limbs.into(),
                };
                halved_digits(&number, radix, &mut out, Never);
            } else {
                passed_digits(radix, &mut halves, &mut out);
            }
        }
        if self.negative {
            out.push(b'-');
        }
        out.reverse();
        out
    }
}

impl<L: Deref<Target = [Limb]>> BigInt<L> {
    /// [`BigInt::to_radix_digits`] of a number of [`HALVED_FROM`] limbs or more.
    ///
    /// `stop` is asked between its halves.
    #[must_use]
    pub(crate) fn long_radix_digits(&self, radix: u32, stop: impl Asks) -> Vec<u8> {
        let number: BigInt = BigInt {
            negative: false,
            limbs: Limbs::from_slice(&self.limbs),
        };
        let mut out = Vec::with_capacity(self.limbs.len() * LIMB_BITS);
        halved_digits(&number, radix, &mut out, stop);
        if self.negative {
            out.push(b'-');
        }
        out.reverse();
        out
    }

    /// Whether [`BigInt::long_radix_digits`] is the way to this number's digits in `radix`.
    #[must_use]
    pub(crate) fn has_long_digits(&self, radix: u32) -> bool {
        !radix.is_power_of_two() && self.limbs.len() >= HALVED_FROM
    }
}

/// The digits of every radix up to thirty-six.
const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// A magnitude as 32-bit halves, most significant last, for [`chunked_digits`] to divide in place.
fn halves_of(limbs: &[Limb]) -> SmallVec<[u32; 16]> {
    limbs
        .iter()
        .flat_map(|&limb| [limb as u32, (limb >> 32) as u32])
        .collect()
}

/// [`chunked_digits`] in radix ten, the one nearly every caller asks for.
///
/// Its divisions are by constants, which the compiler makes multiplications.
fn passed_digits(radix: u32, halves: &mut SmallVec<[u32; 16]>, out: &mut Vec<u8>) {
    if radix == 10 {
        chunked_digits(10, halves, out, DIGITS);
    } else {
        chunked_digits(u64::from(radix), halves, out, DIGITS);
    }
}

/// The length in limbs from which a non-power-of-two radix's digits are made by halves.
///
/// A pass of [`chunked_digits`] divides the whole number, so the passes cost the square of its
/// length. Divided once by a power of the radix half its length, each half's digits are made apart.
const HALVED_FROM: usize = 48;

/// A positive magnitude's digits, least significant first, by halves ([`HALVED_FROM`]).
///
/// The powers are the radix's largest within a limb squared again and again, `powers[i]` writing
/// `per << i` digits. A remainder's digits are padded to its divisor's.
#[cold]
#[inline(never)]
fn halved_digits(number: &BigInt, radix: u32, out: &mut Vec<u8>, stop: impl Asks) {
    let (mut chunk, mut per) = (Limb::from(radix), 1);
    while let Some(next) = chunk.checked_mul(Limb::from(radix)) {
        chunk = next;
        per += 1;
    }
    let mut powers = vec![BigInt {
        negative: false,
        limbs: smallvec![chunk],
    }];
    // A square a stop left unfinished may be any length, so the stop ends the squaring too.
    while let Some(last) = powers.last()
        && 2 * last.limbs.len() <= number.limbs.len()
        && !stop.asked()
    {
        let squared = last.mul_until(last, stop);
        powers.push(squared);
    }
    // Each power divides every number of its level, so its reciprocal is made once.
    let divisors: Vec<Option<Divisor>> = powers
        .iter()
        .map(|power| {
            (power.limbs.len() >= POWER_RECIPROCAL_FROM)
                .then(|| Divisor::reused(power, stop))
                .flatten()
        })
        .collect();
    halve(number, &powers, &divisors, per, None, radix, out, stop);
}

/// A long text's value in a non-power-of-two radix, its groups joined two by two.
///
/// Groups of `group` digits, the first `first` long, are limbs, and neighbors join as
/// `high · radix^width + low` with the width doubling each round, so the products do the work.
#[cold]
#[inline(never)]
fn parse_by_halves(
    digits: &[u8],
    radix: u32,
    group: usize,
    first: usize,
    stop: impl Asks,
) -> Option<BigInt> {
    let value_of = |text: &[u8]| {
        text.iter().try_fold(0, |value: Limb, &byte| {
            Some(value * Limb::from(radix) + Limb::from(char::from(byte).to_digit(radix)?))
        })
    };
    let limb = |value: Limb| BigInt {
        negative: false,
        limbs: if value == 0 {
            Limbs::new()
        } else {
            smallvec![value]
        },
    };
    // Least significant first, the short first group last.
    let mut parts = Vec::with_capacity(digits.len() / group + 1);
    for at in (first..digits.len()).step_by(group).rev() {
        parts.push(limb(value_of(&digits[at..at + group])?));
    }
    parts.push(limb(value_of(&digits[..first])?));
    let mut power = limb(Limb::from(radix).pow(group as u32));
    while parts.len() > 1 {
        let mut joined = Vec::with_capacity(parts.len().div_ceil(2));
        for pair in parts.chunks(2) {
            if stop.asked() {
                return Some(BigInt::zero());
            }
            joined.push(match pair {
                [low, high] => high.mul_until(&power, stop).add(low),
                [alone] => alone.clone(),
                _ => unreachable!("chunks of two"),
            });
        }
        parts = joined;
        if parts.len() > 1 {
            power = power.mul_until(&power, stop);
        }
    }
    parts.pop()
}

/// [`halved_digits`] of `number`, `pad` the digits it must take where it is a remainder.
#[expect(
    clippy::too_many_arguments,
    reason = "the recursion's state, passed down unchanged but for the number and its pad"
)]
fn halve(
    number: &BigInt,
    powers: &[BigInt],
    divisors: &[Option<Divisor>],
    per: usize,
    pad: Option<usize>,
    radix: u32,
    out: &mut Vec<u8>,
    stop: impl Asks,
) {
    if stop.asked() {
        return;
    }
    let start = out.len();
    // A power at least half the number's length leaves a quotient of one block, which divides in a
    // single step, and one a quarter of it would take up to four.
    let n = number.limbs.len();
    let level = powers
        .iter()
        .position(|power| 2 * power.limbs.len() >= n && power.limbs.len() < n)
        .or_else(|| powers.iter().rposition(|power| 2 * power.limbs.len() <= n));
    match level {
        Some(level) if number.limbs.len() >= HALVED_FROM => {
            let width = per << level;
            let divided = match &divisors[level] {
                Some(divisor) => divisor.divmod(number, stop),
                None => number.divmod_until(&powers[level], stop),
            };
            // Only a stop leaves no answer, the powers being nonzero.
            let Some((high, low)) = divided else {
                return;
            };
            halve(&low, powers, divisors, per, Some(width), radix, out, stop);
            halve(
                &high,
                powers,
                divisors,
                per,
                pad.map(|pad| pad - width),
                radix,
                out,
                stop,
            );
        }
        _ => {
            if !number.is_zero() {
                passed_digits(radix, &mut halves_of(&number.limbs), out);
            }
            if let Some(pad) = pad {
                debug_assert!(
                    out.len() - start <= pad,
                    "a remainder has its divisor's digits"
                );
                out.resize(start + pad, b'0');
            }
        }
    }
}

/// The radix's largest power under 2^32, and how many digits it holds.
const fn chunk_of(radix: u64) -> (u64, usize) {
    let (mut chunk, mut per) = (radix, 1);
    while chunk * radix <= u32::MAX as u64 {
        chunk *= radix;
        per += 1;
    }
    (chunk, per)
}

/// A magnitude's digits in a non-power-of-two radix, least significant first.
///
/// A chunk per division of the 32-bit halves, the top chunk unpadded. Inlined, so a constant radix
/// turns divisions into multiplications.
#[inline(always)]
fn chunked_digits(
    radix: u64,
    halves: &mut SmallVec<[u32; 16]>,
    out: &mut Vec<u8>,
    digits: &[u8; 36],
) {
    let (chunk, per) = chunk_of(radix);
    while halves.last() == Some(&0) {
        halves.pop();
    }
    while !halves.is_empty() {
        let mut rest = 0u64;
        for half in halves.iter_mut().rev() {
            let held = (rest << 32) | u64::from(*half);
            *half = (held / chunk) as u32;
            rest = held % chunk;
        }
        while halves.last() == Some(&0) {
            halves.pop();
        }
        for _ in 0..per {
            if halves.is_empty() && rest == 0 {
                break;
            }
            out.push(digits[(rest % radix) as usize]);
            rest /= radix;
        }
    }
}

/// Every big integer in the engine, as cells of a cage.
///
/// A header word of sign and limb count, the limbs after it, made at exactly its size by a bump and
/// freed by the sweep. Written once whole and read in place ([`BigRef`]).
#[derive(Debug)]
pub(crate) struct BigInts {
    cage: Cage,
    /// The divisor a program keeps reducing by, and how a reduction by it is done.
    modulus: Modulus,
}

/// In a cell's header, the sign, above the limb count in the low half.
const NEGATIVE: u64 = 1 << 63;

/// Granules a cell with this header takes, the header, and a granule a limb.
const GRANULES: super::cage::Sizing = {
    assert!(
        size_of::<Limb>() == GRANULE,
        "compiled code lays `Limb` out in GRANULE bytes"
    );
    super::cage::Sizing::field(1, 0, u32::MAX as u64)
};

impl BigInts {
    /// None yet.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses the cage's address space ([`Cage::try_new`]).
    pub(crate) fn try_new() -> Option<Self> {
        let mut cage = Cage::try_new()?;
        cage.set_sized_by(GRANULES);
        Some(Self {
            cage,
            modulus: Modulus::default(),
        })
    }

    /// The cage's base, which names this heap in the out-of-memory hooks.
    #[must_use]
    pub(crate) fn cage_base(&self) -> usize {
        self.cage.base().addr()
    }

    /// A cell holding `value`, written whole, its handle.
    ///
    /// # Panics
    /// Where the cage is full, or the magnitude has four billion limbs.
    pub(crate) fn alloc<L: Deref<Target = [Limb]>>(&mut self, value: &BigInt<L>) -> BigIntId {
        make_in(&mut self.cage, value.limbs.len(), |out| {
            out.copy_from_slice(&value.limbs);
            (value.negative, value.limbs.len())
        })
    }

    /// A number made where it will live, `write` filling up to `room` limbs, then sealed.
    ///
    /// The unused room is given back ([`Cage::shrink_last`]).
    ///
    /// # Panics
    /// Where the cage is full, or `room` is four billion limbs.
    pub(crate) fn make(
        &mut self,
        room: usize,
        write: impl FnOnce(&mut [Limb]) -> (bool, usize),
    ) -> BigIntId {
        make_in(&mut self.cage, room, write)
    }

    /// `x % y` made in its cell, by the cached modulus where possible ([`Modulus`]), `y` not zero.
    pub(crate) fn remainder(&mut self, x: BigRef<'_>, y: BigRef<'_>) -> BigIntId {
        let modulus = &mut self.modulus;
        make_in(&mut self.cage, x.remainder_room(&y), |out| {
            modulus.remainder(x, y, out)
        })
    }

    /// The number a handle names, read where it lies.
    #[inline]
    #[must_use]
    pub(crate) fn get(&self, id: BigIntId) -> BigRef<'_> {
        // SAFETY: borrowed from the heap for as long as the view is, nothing can collect or make a
        // cell meanwhile.
        unsafe { self.detached(id) }
    }

    /// A number read where it lies, its view not tied to a heap borrow ([`BigInts::make`]).
    ///
    /// # Safety
    /// `id` names a live cell, which must stay live while the view is used, no collection may run
    /// meanwhile. A cell is never moved, and never written after it is made. Making another does
    /// neither.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn detached<'a>(&self, id: BigIntId) -> BigRef<'a> {
        let at = cell_at(&self.cage, id.0);
        // SAFETY: a live cell of this cage's, as the caller promises, written whole when it was
        // made and never again, the header, then as many limbs as it counts.
        unsafe {
            let header = at.read();
            BigInt {
                negative: header & NEGATIVE != 0,
                limbs: std::slice::from_raw_parts(at.add(1), header as u32 as usize),
            }
        }
    }

    /// Whether a live bigint's cell begins at the handle, for [`host`]'s checks.
    ///
    /// [`host`]: crate::host
    #[must_use]
    pub(crate) fn is_live(&self, id: BigIntId) -> bool {
        self.cage.is_cell(id.0)
    }

    /// The same, or `None` where no cell begins at the handle.
    #[must_use]
    pub(crate) fn try_get(&self, id: BigIntId) -> Option<BigRef<'_>> {
        self.cage.is_cell(id.0).then(|| self.get(id))
    }

    /// Marks a number live. It points at nothing, so marking it is the end of that walk.
    #[inline]
    pub(crate) fn mark(&self, id: BigIntId) {
        // SAFETY: a live cell, as `get`, its header says how many granules it spans.
        let header = unsafe { cell_at(&self.cage, id.0).read() };
        self.cage.mark(id.0, GRANULES.of(header));
    }

    /// The bytes a number's cell takes, for a heap snapshot.
    #[must_use]
    pub(crate) fn cell_bytes(&self, id: BigIntId) -> usize {
        (1 + self.get(id).limbs.len()) * GRANULE
    }

    /// Whether a number is marked.
    #[must_use]
    pub(crate) fn is_marked(&self, id: BigIntId) -> bool {
        self.cage.is_marked(id.0)
    }

    /// For a major collection, every mark cleared.
    pub(crate) fn clear_marks(&mut self) {
        self.cage.clear_marks();
    }

    /// The cage itself, for a heap verifier ([`Cage::snapshot_marks`]).
    ///
    /// [`Cage::snapshot_marks`]: super::cage::Cage::snapshot_marks
    pub(crate) fn cage_mut(&mut self) -> &mut Cage {
        &mut self.cage
    }

    /// The lines the marking has marked so far ([`Cage::marked_lines`]).
    #[must_use]
    pub(crate) fn marked_lines(&self) -> usize {
        self.cage.marked_lines()
    }

    /// Gives free blocks' memory back but `keep`, answering the bytes.
    ///
    /// See [`Cage::discard_free`].
    ///
    /// [`Cage::discard_free`]: super::cage::Cage::discard_free
    pub(crate) fn discard_free(&mut self, keep: usize) -> usize {
        self.cage.discard_free(keep)
    }

    /// Bytes the cage has taken from the system ([`Cage::held_bytes`]).
    ///
    /// [`Cage::held_bytes`]: super::cage::Cage::held_bytes
    #[must_use]
    pub(crate) fn held_bytes(&self) -> usize {
        self.cage.held_bytes()
    }

    /// A sweep's first part, the blocks to read ([`Cage::plan_sweep`]).
    pub(crate) fn plan_sweep(&mut self, minor: bool) -> SweepPlan {
        self.cage.plan_sweep(minor)
    }

    /// The maps, for sweeping the plan's blocks on other threads.
    #[must_use]
    pub(crate) fn sweeper(&self) -> Sweeper {
        self.cage.sweeper()
    }

    /// A sweep's last part, freeing unmarked numbers without reading them.
    pub(crate) fn finish_sweep(&mut self, minor: bool, plan: &SweepPlan) {
        self.cage
            .finish_sweep(minor, plan, |_| unreachable!("a big integer owns nothing"));
    }

    /// How many numbers there are, dead ones not yet swept among them.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ids().count()
    }

    /// How many numbers there are, as the last sweep counted them.
    #[must_use]
    pub(crate) fn population(&self) -> usize {
        self.cage.population() as usize
    }

    /// Every number not yet found dead, for a report.
    pub(crate) fn ids(&self) -> impl Iterator<Item = BigIntId> + '_ {
        self.cage.cells().map(BigIntId)
    }

    /// Bytes the numbers hold, lines live at the last sweep and allocations since.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        self.cage.memory()
    }

    /// Bytes in the lines live at the last sweep ([`Cage::live_bytes`]).
    #[must_use]
    pub(crate) fn live_bytes(&self) -> usize {
        self.cage.live_bytes()
    }
}

impl Default for BigInts {
    fn default() -> Self {
        Self::new()
    }
}

/// Where a cell's words begin, its header, then its limbs.
#[expect(
    clippy::cast_ptr_alignment,
    reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
)]
fn cell_at(cage: &Cage, handle: u32) -> *mut u64 {
    cage.address(handle).cast::<u64>()
}

/// [`BigInts::make`], over the cage alone, so that what writes the number may borrow the rest.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn make_in(
    cage: &mut Cage,
    room: usize,
    write: impl FnOnce(&mut [Limb]) -> (bool, usize),
) -> BigIntId {
    let granules = 1 + u32::try_from(room).expect("a magnitude of four billion limbs");
    let handle = cage
        .alloc(granules)
        .unwrap_or_else(|| crate::heap::out_of_memory("the big integers' cage"));
    let at = cell_at(cage, handle);
    // SAFETY: a fresh cell of `1 + room` granules, whose limbs' room follows its header and is held
    // by nothing else until this returns. Its bytes are what the cage last held there, which is
    // initialized memory. `write` writes every limb it answers for.
    let limbs = unsafe { std::slice::from_raw_parts_mut(at.add(1), room) };
    let (negative, len) = write(limbs);
    debug_assert!(
        len <= room && (len != 0 || !negative),
        "a made number is trimmed"
    );
    // SAFETY: the same cell's header, written once, before anything can read it.
    unsafe { at.write(len as u64 | if negative { NEGATIVE } else { 0 }) };
    cage.shrink_last(handle, granules, 1 + len as u32);
    BigIntId(handle)
}

/// The divisor a program keeps reducing by, reduced without a long division.
///
/// A divisor just below a limb-base power folds (Crandall), others take Barrett's reduction. Taken
/// on after a hundred reductions in a row.
#[derive(Debug, Default)]
struct Modulus {
    /// The divisor being watched, and how many reductions in a row it has been.
    candidate: Vec<Limb>,
    hits: u32,
    /// The divisor taken on. Empty where none is.
    divisor: Vec<Limb>,
    /// Where it is one the base folds onto, what `b^n` leaves, `c` in `b^n = q·p + c`.
    fold: Limb,
    /// Otherwise Barrett's reciprocal, `⌊b^(2n)/p⌋`, `n + 1` limbs.
    inverse: Vec<Limb>,
    /// Room the reduction works in.
    scratch: Vec<Limb>,
}

impl Modulus {
    /// Divisors from this many limbs are worth a reciprocal.
    const MOST: usize = 32;
    /// Reductions in a row by one divisor before it is taken on.
    const TAKEN_AT: u32 = 100;
    /// The largest `q` a fold may leave, bounding the subtractions after it.
    const FOLD_QUOTIENT: Limb = 4;

    /// `x % y` into `out` ([`BigInt::remainder_room`]) by the cached reduction.
    fn remainder(&mut self, x: BigRef<'_>, y: BigRef<'_>, out: &mut [Limb]) -> (bool, usize) {
        let n = y.limbs.len();
        if !self.divisor.is_empty() && digits::same(&self.divisor, y.limbs) {
            let len = x.limbs.len();
            if (n..=2 * n).contains(&len) {
                self.reduce(x.limbs, out);
                return sealed(x.negative, &out[..n]);
            }
            if len > 2 * n {
                self.reduce_long(x.limbs, out);
                return sealed(x.negative, &out[..n]);
            }
        } else if (2..=Self::MOST).contains(&n) {
            self.watch(y.limbs);
        }
        x.remainder_into(&y, out)
    }

    /// Counts a reduction by `divisor`, taking it on at the hundredth in a row.
    fn watch(&mut self, divisor: &[Limb]) {
        if digits::same(&self.candidate, divisor) {
            self.hits += 1;
            if self.hits == Self::TAKEN_AT {
                self.take_on(divisor);
            }
            return;
        }
        self.candidate.clear();
        self.candidate.extend_from_slice(divisor);
        self.hits = 1;
    }

    /// The divisor taken on, a fold where the base folds onto it, Barrett's reciprocal otherwise.
    fn take_on(&mut self, divisor: &[Limb]) {
        let n = divisor.len();
        let p: BigInt = BigInt {
            negative: false,
            limbs: Limbs::from_slice(divisor),
        };
        let one = BigInt::from_i64(1);
        let (q, c) = one
            .shift_left_bits(n * LIMB_BITS)
            .divmod(&p)
            .expect("a divisor is not zero");
        self.divisor.clear();
        self.divisor.extend_from_slice(divisor);
        self.inverse.clear();
        self.fold = 0;
        if q.limbs.len() == 1 && q.limbs[0] <= Self::FOLD_QUOTIENT && c.limbs.len() == 1 {
            self.fold = c.limbs[0];
            return;
        }
        let (mu, _) = one
            .shift_left_bits(2 * n * LIMB_BITS)
            .divmod(&p)
            .expect("a divisor is not zero");
        debug_assert!(mu.limbs.len() <= n + 1, "b^2n over an n-limb divisor");
        self.inverse.extend_from_slice(&mu.limbs);
        self.inverse.resize(n + 1, 0);
        // Room for a dividend of two lengths and the inverse, the estimate's product.
        self.scratch.clear();
        self.scratch.resize(3 * n + 1, 0);
    }

    /// `a mod p` into `out[..n]` for an `a` over twice the divisor's length.
    ///
    /// Its top two lengths reduced, then a length at a time down to the bottom.
    fn reduce_long(&mut self, a: &[Limb], out: &mut [Limb]) {
        let n = self.divisor.len();
        let mut start = a.len() - 2 * n;
        self.reduce(&a[start..], out);
        let mut window = [0; 2 * Self::MOST];
        while start > 0 {
            let take = start.min(n);
            start -= take;
            window[..take].copy_from_slice(&a[start..start + take]);
            window[take..take + n].copy_from_slice(&out[..n]);
            self.reduce(&window[..take + n], out);
        }
    }

    /// `a mod p` into `out[..n]`, for the divisor taken on and `a` of `n` to `2n` limbs.
    fn reduce(&mut self, a: &[Limb], out: &mut [Limb]) {
        let n = self.divisor.len();
        let out = &mut out[..n];
        if self.fold != 0 {
            self.fold_down(a, out);
        } else {
            self.barrett(a, out);
        }
    }

    /// Crandall's fold, `a = lo + hi·b^n ≡ lo + hi·c`, then subtractions.
    fn fold_down(&self, a: &[Limb], out: &mut [Limb]) {
        let (n, c, p) = (self.divisor.len(), self.fold, &self.divisor);
        if digits::fold(out, a, p, c) {
            return;
        }
        // Each column is at most `(b - 1) + (b - 1)^2 + (b - 1) = b^2 - 1`, two limbs, one carried.
        let mut carry: Limb = 0;
        for (i, out) in out.iter_mut().enumerate() {
            let high = a.get(n + i).copied().unwrap_or(0);
            let total = Wide::from(a[i]) + Wide::from(high) * Wide::from(c) + Wide::from(carry);
            *out = total as Limb;
            carry = (total >> LIMB_BITS) as Limb;
        }
        let mut top = if carry == 0 {
            0
        } else {
            let mut rest = Wide::from(carry) * Wide::from(c);
            for out in out.iter_mut() {
                if rest == 0 {
                    break;
                }
                let total = Wide::from(*out) + (rest & Wide::from(Limb::MAX));
                *out = total as Limb;
                rest = (rest >> LIMB_BITS) + (total >> LIMB_BITS);
            }
            rest as Limb
        };
        while top != 0 || digits::compare(out, p) != std::cmp::Ordering::Less {
            top -= Limb::from(digits::sub_in_place(out, p));
        }
    }

    /// Barrett's reduction, by the kernel ([`digits::reduce`]).
    fn barrett(&mut self, a: &[Limb], out: &mut [Limb]) {
        digits::reduce(out, a, &self.divisor, &self.inverse, &mut self.scratch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitwise_operators_and_shifts_made_in_place_answer_as_the_owned_ones() {
        let mut values = vec![
            BigInt::zero(),
            BigInt::from_i64(1),
            BigInt::from_u64(u64::MAX),
            BigInt::from_i128(i128::MAX),
        ];
        values.push(BigInt::from_i64(3).pow(&BigInt::from_i64(150)).unwrap());
        values.push(BigInt::from_i64(2).pow(&BigInt::from_i64(192)).unwrap());
        let negatives: Vec<BigInt> = values
            .iter()
            .filter(|value| !value.is_zero())
            .map(BigInt::negate)
            .collect();
        values.extend(negatives);
        let made = |write: &dyn Fn(&mut [Limb]) -> (bool, usize), room: usize| {
            let mut out = vec![0x5a5a_5a5a_5a5a_5a5a; room];
            let (negative, len) = write(&mut out);
            BigInt {
                negative,
                limbs: Limbs::from_slice(&out[..len]),
            }
        };
        let operators: [fn(Limb, Limb) -> Limb; 3] = [|a, b| a & b, |a, b| a | b, |a, b| a ^ b];
        for a in &values {
            for b in &values {
                for op in operators {
                    let room = a.bitwise_room(b);
                    assert_eq!(
                        made(&|out| a.bitwise_into(b, op, out), room),
                        a.bitwise(b, op),
                        "{a:?} with {b:?}"
                    );
                }
            }
            for bits in [0, 1, 3, 63, 64, 65, 130, 200, 1000] {
                let count = BigInt::from_i64(bits as i64);
                assert_eq!(
                    made(&|out| a.shifted_up_into(bits, out), a.shifted_up_room(bits)),
                    a.shift(&count).unwrap(),
                    "{a:?} << {bits}"
                );
                let down = made(
                    &|out| a.arithmetic_shifted_down_into(bits, out),
                    a.arithmetic_shifted_down_room(bits),
                );
                assert_eq!(down, a.shift(&count.negate()).unwrap(), "{a:?} >> {bits}");
            }
        }
    }

    #[test]
    fn a_cell_holds_its_number_exactly_and_is_its_limbs_and_a_header() {
        let mut cells = BigInts::new();
        let values = [
            BigInt::zero(),
            BigInt::from_i64(-1),
            BigInt::from_u64(u64::MAX),
            BigInt::from_i128(i128::MIN),
            BigInt::from_i64(3)
                .pow(&BigInt::from_i64(200))
                .unwrap()
                .negate(),
        ];
        let ids: Vec<BigIntId> = values.iter().map(|value| cells.alloc(value)).collect();
        for (value, &id) in values.iter().zip(&ids) {
            assert_eq!(cells.get(id), value.as_ref());
            assert_eq!(cells.cell_bytes(id), (1 + value.limbs.len()) * GRANULE);
        }
        // Read where it lies, a number is an operand like an owned one.
        let (a, b) = (cells.get(ids[4]), cells.get(ids[2]));
        assert_eq!(a.add(&b), values[4].add(&values[2]));
        assert_eq!(a.remainder(&b), values[4].remainder(&values[2]));
    }

    #[test]
    fn arithmetic_agrees_with_native_integers_across_limb_boundaries() {
        let values = [
            i128::MIN,
            i128::MIN + 1,
            -(1 << 96),
            -(1 << 64),
            -(1 << 63),
            -(1 << 32),
            -37,
            -1,
            0,
            1,
            37,
            (1 << 32) - 1,
            1 << 32,
            (1 << 63) - 1,
            1 << 63,
            (1 << 64) - 1,
            1 << 64,
            1 << 96,
            i128::MAX,
        ];
        for a in values {
            let x = BigInt::from_i128(a);
            assert_eq!(x.to_i128(), Some(a));
            assert_eq!(x.to_string_radix(10), a.to_string());
            assert_eq!(x.low_u64(), a as u64);
            assert_eq!(x.not().to_i128(), Some(!a));
            for bits in [0, 1, 31, 32, 63, 64, 95, 96, 127] {
                assert_eq!(x.shift_right_bits(bits).to_i128(), Some(a >> bits));
            }
            for b in values {
                let y = BigInt::from_i128(b);
                assert_eq!(x.add(&y).to_i128(), a.checked_add(b), "{a} + {b}");
                assert_eq!(x.sub(&y).to_i128(), a.checked_sub(b), "{a} - {b}");
                assert_eq!(x.mul(&y).to_i128(), a.checked_mul(b), "{a} * {b}");
                assert_eq!(x.bitwise(&y, |a, b| a & b).to_i128(), Some(a & b));
                assert_eq!(x.bitwise(&y, |a, b| a | b).to_i128(), Some(a | b));
                assert_eq!(x.bitwise(&y, |a, b| a ^ b).to_i128(), Some(a ^ b));
                if b == 0 {
                    assert!(x.divmod(&y).is_none());
                    assert!(x.quotient(&y).is_none() && x.remainder(&y).is_none());
                } else {
                    let (q, r) = x.divmod(&y).unwrap();
                    assert_eq!(q.to_i128(), a.checked_div(b));
                    assert_eq!(r.to_i128(), Some(if b == -1 { 0 } else { a % b }));
                    assert_eq!(q.mul(&y).add(&r), x);
                    // Each alone is what the pair says.
                    assert_eq!(x.quotient(&y), Some(q), "{a} / {b}");
                    assert_eq!(x.remainder(&y), Some(r), "{a} % {b}");
                }
            }
        }
    }

    #[test]
    fn wide_values_return_to_inline_storage_after_arithmetic() {
        let one = BigInt::from_i64(1);
        let high = one.shift_left_bits(256);
        let middle = one.shift_left_bits(128);
        let value = high.add(&middle).add(&BigInt::from_i64(37));
        let digits = format!("1{:032x}{:032x}", 1u128, 37u128);
        assert_eq!(value.to_string_radix(16), digits);
        assert_eq!(BigInt::parse(&digits, 16), Some(value.clone()));
        assert!(value.limbs.spilled());
        assert!(value.memory() > size_of::<BigInt>());

        let reduced = value.sub(&high).sub(&middle);
        assert_eq!(reduced.to_i64(), Some(37));
        assert!(!reduced.limbs.spilled());
        assert_eq!(reduced.memory(), size_of::<BigInt>());
        assert_eq!(value.to_string_radix(16), digits);
        assert_eq!(value.negate().low_u64(), 37u64.wrapping_neg());
        assert_eq!(value.negate().shift_right_bits(256).to_i64(), Some(-2));
        assert_eq!(value.divmod(&value), Some((one, BigInt::zero())));
    }

    #[test]
    fn every_radix_parses_what_it_prints() {
        let three = BigInt::from_i64(3);
        let values = [
            BigInt::zero(),
            BigInt::from_i64(-1),
            BigInt::from_u64(u64::MAX),
            three.pow(&BigInt::from_i64(40)).unwrap(),
            three.pow(&BigInt::from_i64(300)).unwrap().negate(),
        ];
        for radix in 2..=36 {
            for value in &values {
                let text = value.to_string_radix(radix);
                assert_eq!(
                    BigInt::parse(&text, radix).as_ref(),
                    Some(value),
                    "{text} in radix {radix}"
                );
                let padded = match text.strip_prefix('-') {
                    Some(rest) => format!("-000{rest}"),
                    None => format!("+000{text}"),
                };
                assert_eq!(
                    BigInt::parse(&padded, radix).as_ref(),
                    Some(value),
                    "{padded} in radix {radix}"
                );
            }
            let wide = BigInt::from_u64(u64::from(radix))
                .pow(&BigInt::from_i64(19))
                .unwrap();
            assert_eq!(
                BigInt::parse(&format!("1{}", "0".repeat(19)), radix),
                Some(wide),
                "radix {radix}"
            );
            let outside = format!(
                "{}{}",
                char::from_digit(radix - 1, 36).expect("a radix of at most 36"),
                if radix < 36 { "z" } else { "!" }
            );
            assert_eq!(
                BigInt::parse(&outside, radix),
                None,
                "{outside} in radix {radix}"
            );
        }
    }

    #[test]
    fn division_recovers_wide_quotients_and_signed_remainders() {
        let mut seed = 0x243f_6a88_85a3_08d3_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let one = BigInt::from_i64(1);
        for width in [1, 2, 3, 4, 8, 16, 64] {
            for shift in 0..LIMB_BITS as u32 {
                let mut divisor: BigInt = BigInt {
                    negative: false,
                    limbs: (0..width).map(|_| next()).collect(),
                };
                divisor.limbs[width - 1] = (next() | (1 << (LIMB_BITS - 1))) >> shift;
                for quotient_width in [1, 3, 17] {
                    let mut quotient: BigInt = BigInt {
                        negative: false,
                        limbs: (0..quotient_width).map(|_| next()).collect(),
                    };
                    quotient.limbs[quotient_width - 1] |= 1;
                    for remainder in [BigInt::zero(), divisor.sub(&one)] {
                        let dividend = divisor.mul(&quotient).add(&remainder);
                        for negative_a in [false, true] {
                            for negative_b in [false, true] {
                                let a = if negative_a {
                                    dividend.negate()
                                } else {
                                    dividend.clone()
                                };
                                let b = if negative_b {
                                    divisor.negate()
                                } else {
                                    divisor.clone()
                                };
                                let q = if negative_a == negative_b {
                                    quotient.clone()
                                } else {
                                    quotient.negate()
                                };
                                let r = if negative_a {
                                    remainder.negate()
                                } else {
                                    remainder.clone()
                                };
                                assert_eq!(
                                    a.quotient(&b).as_ref(),
                                    Some(&q),
                                    "quotient: width {width}, shift {shift}, quotient width {quotient_width}"
                                );
                                assert_eq!(
                                    a.remainder(&b).as_ref(),
                                    Some(&r),
                                    "remainder: width {width}, shift {shift}, quotient width {quotient_width}"
                                );
                                assert_eq!(
                                    a.divmod(&b),
                                    Some((q, r)),
                                    "width {width}, shift {shift}, quotient width {quotient_width}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn division_corrects_estimates_and_carries_at_radix_boundaries() {
        let one = BigInt::from_i64(1);
        let radix = one.shift_left_bits(LIMB_BITS);
        for top in [1, 1 << (LIMB_BITS - 2), 1 << (LIMB_BITS - 1), Limb::MAX] {
            // With a zero middle digit, checking the top two divisor digits alone cannot
            // distinguish `divisor - 1` from `divisor`, the subtraction must repair the estimate.
            let divisor: BigInt = BigInt {
                negative: false,
                limbs: smallvec![1, 0, top],
            };
            for quotient in [
                radix.sub(&one),
                radix.clone(),
                radix.add(&one),
                radix.mul(&radix).sub(&one),
            ] {
                for remainder in [BigInt::zero(), one.clone(), divisor.sub(&one)] {
                    let dividend = divisor.mul(&quotient).add(&remainder);
                    assert_eq!(
                        dividend.divmod(&divisor),
                        Some((quotient.clone(), remainder))
                    );
                }
            }
        }
    }

    #[test]
    fn remainder_does_not_retain_the_dividend_buffer() {
        let one = BigInt::from_i64(1);
        let divisor = one.shift_left_bits(255).sub(&BigInt::from_i64(19));
        let remainder = divisor.sub(&one);
        let dividend = divisor.mul(&one.shift_left_bits(4096)).add(&remainder);
        let (_, actual) = dividend.divmod(&divisor).unwrap();
        assert_eq!(actual, remainder);
        assert_eq!(
            actual.memory(),
            size_of::<BigInt>() + actual.limbs.len() * size_of::<Limb>()
        );
        let alone = dividend.remainder(&divisor).unwrap();
        assert_eq!(
            alone.memory(),
            actual.memory(),
            "the remainder alone owns only its limbs"
        );
    }

    #[test]
    fn a_modulus_taken_on_reduces_as_the_long_division_does() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let one = BigInt::from_i64(1);
        let parse = |hex: &str| BigInt::parse(hex, 16).unwrap();
        let divisors = [
            // Folded, `2^255 - 19`, and secp256k1's `2^256 - 2^32 - 977`.
            one.shift_left_bits(255).sub(&BigInt::from_i64(19)),
            parse("fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2f"),
            // Barrett, BLS12-381's field prime, ed25519's group order, and a random two-limb one.
            parse(
                "1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaab",
            ),
            parse("1000000000000000000000000000000014def9dea2f79cd65812631a5cf5d3ed"),
            BigInt {
                negative: false,
                limbs: smallvec![next() | 1, next() | 1],
            },
        ];
        for (at, p) in divisors.iter().enumerate() {
            let n = p.limbs.len();
            let mut modulus = Modulus::default();
            let mut out = vec![0; n];
            // Taken on at the hundredth reduction in a row.
            for _ in 0..Modulus::TAKEN_AT {
                let x = BigInt::from_i64(7);
                let (negative, len) = modulus.remainder(x.as_ref(), p.as_ref(), &mut out);
                assert_eq!((negative, &out[..len]), (false, &[7][..]));
            }
            assert_eq!(modulus.divisor, p.limbs.as_slice(), "taken on");
            assert_eq!(
                modulus.fold != 0,
                at < 2,
                "the first two fold, the rest take Barrett's"
            );
            for width in [n, n + 1, 2 * n - 1, 2 * n] {
                for _ in 0..200 {
                    let mut x: BigInt = BigInt {
                        negative: next() & 1 == 1,
                        limbs: (0..width).map(|_| next()).collect(),
                    };
                    x.trim();
                    let expected = x.remainder(p).unwrap();
                    let (negative, len) = modulus.remainder(x.as_ref(), p.as_ref(), &mut out);
                    assert_eq!(
                        BigInt {
                            negative,
                            limbs: &out[..len]
                        },
                        expected.as_ref(),
                        "{width} limbs mod {p:?}"
                    );
                }
            }
            // The largest dividend there is, and the divisor's own multiples and neighbors.
            for x in [
                BigInt {
                    negative: false,
                    limbs: smallvec![Limb::MAX; 2 * n],
                },
                p.clone(),
                p.mul(&BigInt::from_i64(3)),
                p.mul(p).sub(&one),
                p.mul(p).add(&p.sub(&one)),
            ] {
                if x.limbs.len() > 2 * n {
                    continue;
                }
                let expected = x.remainder(p).unwrap();
                let (negative, len) = modulus.remainder(x.as_ref(), p.as_ref(), &mut out);
                assert_eq!(
                    BigInt {
                        negative,
                        limbs: &out[..len]
                    },
                    expected.as_ref(),
                    "{x:?} mod {p:?}"
                );
            }
        }
    }

    #[test]
    fn bitwise_streams_preserve_wide_signed_operands() {
        let zero = BigInt::zero();
        let one = BigInt::from_i64(1);
        let minus_one = one.negate();
        let mut values = vec![zero.clone(), one.clone(), minus_one.clone()];
        // Long zero runs carry across the inline-storage boundary and through spilled limbs.
        for bits in [31, 32, 63, 64, 127, 128, 256, 1024] {
            let high = one.shift_left_bits(bits);
            for value in [high.sub(&one), high.clone(), high.add(&one)] {
                assert_eq!(value.negate().low_u64(), value.low_u64().wrapping_neg());
                values.push(value.negate());
                values.push(value);
            }
        }
        let original = values.clone();
        for x in &values {
            assert_eq!(x.bitwise(&minus_one, |a, b| a & b), *x);
            assert_eq!(x.bitwise(&zero, |a, b| a | b), *x);
            assert_eq!(x.bitwise(x, |a, b| a ^ b), zero);
            assert_eq!(x.bitwise(&x.not(), |a, b| a ^ b), minus_one);
            for y in &values {
                let and = x.bitwise(y, |a, b| a & b);
                let or = x.bitwise(y, |a, b| a | b);
                let xor = x.bitwise(y, |a, b| a ^ b);
                assert_eq!(and.add(&or), x.add(y));
                assert_eq!(and.add(&and).add(&xor), x.add(y));
                assert_eq!(and.not(), x.not().bitwise(&y.not(), |a, b| a | b));
                assert_eq!(or.not(), x.not().bitwise(&y.not(), |a, b| a & b));
            }
        }
        assert_eq!(values, original);
    }

    #[test]
    fn digits_by_halves_are_the_digits_by_passes() {
        let one = BigInt::from_i64(1);
        let mut values = Vec::new();
        for radix in [3, 7, 10, 36] {
            let base = BigInt::from_i64(i64::from(radix));
            // A power is one and zeros, its remainders zero all the way down, the padding's case.
            for exponent in [3000, 4500, 12_000] {
                let power = base.pow(&BigInt::from_i64(exponent)).expect("small");
                values.push(power.sub(&one));
                values.push(power.add(&one));
                values.push(power.add(&base.pow(&BigInt::from_i64(exponent / 2)).expect("small")));
                values.push(power);
            }
        }
        for bits in [3071, 3072, 3073, 10_000, 40_001] {
            let high = one.shift_left_bits(bits);
            values.push(high.sub(&one));
            values.push(
                BigInt::from_i64(-12_345)
                    .mul(&high)
                    .add(&BigInt::from_i64(987)),
            );
        }
        for value in &values {
            assert!(
                value.limbs.len() >= HALVED_FROM,
                "{} limbs",
                value.limbs.len()
            );
            for radix in [3, 7, 10, 11, 36] {
                let mut passed = Vec::new();
                passed_digits(radix, &mut halves_of(&value.limbs), &mut passed);
                if value.negative {
                    passed.push(b'-');
                }
                passed.reverse();
                assert_eq!(
                    value.to_radix_digits(radix),
                    passed,
                    "radix {radix}, {} limbs",
                    value.limbs.len()
                );
                // Parsed back by halves too, with zeros before it, and refused with a wrong digit.
                let text = String::from_utf8(passed).expect("ASCII");
                assert_eq!(
                    BigInt::parse(&text, radix).as_ref(),
                    Some(value),
                    "radix {radix}"
                );
                let (sign, digits) = text.split_at(usize::from(value.negative));
                let padded = format!("{sign}{}{digits}", "0".repeat(1000));
                assert_eq!(
                    BigInt::parse(&padded, radix).as_ref(),
                    Some(value),
                    "padded"
                );
                for at in [0, digits.len() / 2, digits.len() - 1] {
                    let mut wrong = digits.as_bytes().to_vec();
                    wrong[at] = b'!';
                    let wrong = String::from_utf8(wrong).expect("ASCII");
                    assert_eq!(BigInt::parse(&wrong, radix), None, "a wrong digit at {at}");
                }
            }
        }
    }

    #[test]
    fn digits_by_bits_and_by_chunks_are_a_division_a_digit() {
        fn by_division(value: &BigInt, radix: u32) -> String {
            if value.is_zero() {
                return "0".into();
            }
            let mut digits = Vec::new();
            let mut left = if value.negative {
                value.negate()
            } else {
                value.clone()
            };
            let divisor = BigInt::from_i64(i64::from(radix));
            while !left.is_zero() {
                let (quotient, remainder) = left.divmod(&divisor).expect("not zero");
                digits.push(char::from_digit(remainder.low_u64() as u32, radix).expect("a digit"));
                left = quotient;
            }
            if value.negative {
                digits.push('-');
            }
            digits.iter().rev().collect()
        }
        let one = BigInt::from_i64(1);
        let mut values = vec![
            BigInt::from_i64(0),
            one.clone(),
            BigInt::from_i64(-7),
            BigInt::from_i64(1_000_000_000),
        ];
        for bits in [5, 31, 32, 33, 63, 64, 65, 127, 128, 255, 256, 1024] {
            let high = one.shift_left_bits(bits);
            for value in [high.sub(&one), high.clone(), high.add(&one)] {
                values.push(value.negate());
                values.push(value);
            }
        }
        // A number whose low chunk is all zeros, and one made of every digit.
        values.push(
            BigInt::from_i64(10)
                .pow(&BigInt::from_i64(38))
                .expect("small"),
        );
        values.push(
            BigInt::from_i64(7)
                .pow(&BigInt::from_i64(150))
                .expect("small")
                .add(&one.shift_left_bits(70)),
        );
        for value in &values {
            for radix in 2..=36 {
                assert_eq!(
                    value.to_string_radix(radix),
                    by_division(value, radix),
                    "radix {radix}"
                );
            }
        }
    }
}
