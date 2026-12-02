// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Division by a long divisor's reciprocal.
//!
//! The reciprocal `⌊b^(2n)/d⌋` of a divisor of `n` limbs whose top bit is set is made by Newton's
//! iteration from the reciprocal of its top half, so that it costs a few products of its length. A
//! quotient of `n` limbs is then Barrett's estimate from one product with it, short by at most two,
//! which a second product's remainder corrects. Products of these lengths are by halves or by
//! transforms, so a division costs a few products rather than the product of the two lengths.

use std::cmp::Ordering;

use super::{Asks, BigInt, LIMB_BITS, Limb, Limbs, significant};
use crate::heap::ntt::{Fixed, TRANSFORMED_FROM};

/// The divisor's length up to which its reciprocal is a long division.
const DIRECT_UP_TO: usize = 48;

/// The longest divisor whose transforms a reused divisor keeps, six transforms of up to 2^21
/// residues each.
const KEPT_UP_TO: usize = 1 << 19;

/// Corrections the exact reciprocal may take after the Newton step, far more than it needs.
const MOST_CORRECTIONS: usize = 64;

/// The divisor's length from which its reciprocal is left as the Newton step made it, a few units
/// off, which Barrett's corrections absorb for less than the product that would make it exact.
const APPROXIMATE_FROM: usize = 2000;

/// A divisor with its reciprocal, for one division or for many by the same divisor.
pub(crate) struct Divisor {
    /// The divisor shifted up until its top limb's top bit is set.
    normalized: BigInt,
    /// By how many bits.
    shift: usize,
    /// `⌊b^(2n)/normalized⌋`, `n + 1` limbs.
    inverse: BigInt,
    /// For a divisor that divides many times, the reciprocal's and its own transforms.
    kept: Option<(Fixed, Fixed)>,
}

/// A magnitude from limbs, its leading zeros dropped.
fn magnitude(limbs: &[Limb]) -> BigInt {
    BigInt {
        negative: false,
        limbs: Limbs::from_slice(&limbs[..significant(limbs)]),
    }
}

/// `⌊x / b^k⌋`.
fn above(x: &BigInt, k: usize) -> BigInt {
    x.limbs.get(k..).map_or_else(BigInt::zero, magnitude)
}

/// `b^k`.
fn base_power(k: usize) -> BigInt {
    let mut limbs: Limbs = smallvec::smallvec![0; k];
    limbs.push(1);
    BigInt {
        negative: false,
        limbs,
    }
}

/// `⌊b^(2n)/d⌋` for a divisor `d` of `n` limbs whose top bit is set, or within a few units of it
/// where not `exact`.
///
/// `None` where `stop` asked.
fn reciprocal(d: &BigInt, exact: bool, stop: impl Asks) -> Option<BigInt> {
    let n = d.limbs.len();
    let target = base_power(2 * n);
    if n <= DIRECT_UP_TO {
        let (quotient, _) = target.long_division(d, stop);
        return (!stop.asked()).then_some(quotient);
    }
    // The top half's reciprocal, scaled, is the whole's to about half the limbs, and one Newton step
    // `v + v·(b^(2n) - d·v)/b^(2n)` doubles them.
    let half = n.div_ceil(2);
    let top = magnitude(&d.limbs[n - half..]);
    // The top half's reciprocal is exact, as a few units off there would be many here.
    let mut v = reciprocal(&top, true, stop)?.shift_left_bits((n - half) * LIMB_BITS);
    let product = d.mul_until(&v, stop);
    if stop.asked() {
        return None;
    }
    let (short, error) = match product.compare(&target) {
        Ordering::Greater => (true, product.sub(&target)),
        _ => (false, target.sub(&product)),
    };
    // The error's limbs below `n - 2` move the step by less than a unit.
    let cut = n - 2;
    let step = above(&v.mul_until(&above(&error, cut), stop), 2 * n - cut);
    if stop.asked() {
        return None;
    }
    v = if short { v.sub(&step) } else { v.add(&step) };
    if !exact {
        return Some(v);
    }
    // Made exact, `d·v ≤ b^(2n) < d·(v + 1)`, a few units away after the step.
    let mut product = d.mul_until(&v, stop);
    if stop.asked() {
        return None;
    }
    let one = BigInt::from_u64(1);
    for _ in 0..MOST_CORRECTIONS {
        if product.compare(&target) == Ordering::Greater {
            v = v.sub(&one);
            product = product.sub(d);
            continue;
        }
        let next = product.add(d);
        if next.compare(&target) == Ordering::Greater {
            return Some(v);
        }
        product = next;
        v = v.add(&one);
    }
    // An estimate this far off is a mistake, answered all the same by the long division.
    debug_assert!(false, "a Newton step left its reciprocal far off");
    let (quotient, _) = target.long_division(d, stop);
    (!stop.asked()).then_some(quotient)
}

impl Divisor {
    /// A divisor of any length but zero with its reciprocal, `None` where `stop` asked.
    pub(crate) fn new(divisor: &BigInt, stop: impl Asks) -> Option<Self> {
        let top = *divisor.limbs.last()?;
        let shift = top.leading_zeros() as usize;
        let mut normalized = divisor.shift_left_bits(shift);
        normalized.negative = false;
        let inverse = reciprocal(&normalized, normalized.limbs.len() < APPROXIMATE_FROM, stop)?;
        Some(Self {
            normalized,
            shift,
            inverse,
            kept: None,
        })
    }

    /// [`Divisor::new`] for many divisions, with the reciprocal's and the divisor's transforms kept
    /// for products of a block's lengths.
    pub(crate) fn reused(divisor: &BigInt, stop: impl Asks) -> Option<Self> {
        let mut made = Self::new(divisor, stop)?;
        let n = made.len();
        if (TRANSFORMED_FROM..=KEPT_UP_TO).contains(&n) {
            let inverse = Fixed::new(&made.inverse.limbs, n + 1, stop)?;
            let normalized = Fixed::new(&made.normalized.limbs, n, stop)?;
            made.kept = Some((inverse, normalized));
        }
        Some(made)
    }

    /// The divisor's length in limbs.
    pub(crate) fn len(&self) -> usize {
        self.normalized.limbs.len()
    }

    /// `⌊a/d⌋` and `a mod d` for a magnitude `a`, `None` where `stop` asked.
    ///
    /// The dividend is taken `n` limbs at a time from the top, as a long division takes a limb.
    pub(crate) fn divmod(&self, a: &BigInt, stop: impl Asks) -> Option<(BigInt, BigInt)> {
        let n = self.len();
        let shifted = a.shift_left_bits(self.shift);
        let limbs = &*shifted.limbs;
        let blocks = limbs.len().div_ceil(n).max(1);
        let mut quotient: Vec<Limb> = vec![0; blocks * n];
        let mut remainder = BigInt::zero();
        for block in (0..blocks).rev() {
            let start = block * n;
            let end = limbs.len().min(start + n);
            // The remainder so far, below the divisor, above the next `n` limbs.
            let mut window: Vec<Limb> = limbs.get(start..end).unwrap_or(&[]).to_vec();
            window.resize(n, 0);
            window.extend_from_slice(&remainder.limbs);
            let (q, r) = self.step(&magnitude(&window), stop)?;
            quotient[start..start + q.limbs.len()].copy_from_slice(&q.limbs);
            remainder = r;
        }
        let mut remainder = remainder.shift_right_bits(self.shift);
        remainder.negative = false;
        Some((magnitude(&quotient), remainder))
    }

    /// One block, `w < d·b^n`, its quotient under `b^n`.
    fn step(&self, w: &BigInt, stop: impl Asks) -> Option<(BigInt, BigInt)> {
        let n = self.len();
        let top = above(w, n - 1);
        let estimate = match &self.kept {
            Some((inverse, _)) if inverse.fits(top.limbs.len()) => {
                magnitude(&inverse.times(&top.limbs, stop)?)
            }
            _ => top.mul_until(&self.inverse, stop),
        };
        let mut q = above(&estimate, n + 1);
        let back = match &self.kept {
            Some((_, normalized)) if normalized.fits(q.limbs.len()) => {
                magnitude(&normalized.times(&q.limbs, stop)?)
            }
            _ => q.mul_until(&self.normalized, stop),
        };
        let mut r = w.sub(&back);
        if stop.asked() {
            return None;
        }
        let one = BigInt::from_u64(1);
        // Barrett's estimate is short by at most two with an exact reciprocal, and a few more either
        // way with one left a few units off.
        while r.negative {
            r = r.add(&self.normalized);
            q = q.sub(&one);
        }
        while r.compare(&self.normalized) != Ordering::Less {
            r = r.sub(&self.normalized);
            q = q.add(&one);
        }
        Some((q, r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::bigint::Never;

    /// A magnitude of `len` limbs from a seed, by xorshift, its top limb nonzero.
    fn number(seed: u64, len: usize) -> BigInt {
        let mut state = seed | 1;
        let mut limbs: Vec<Limb> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            })
            .collect();
        if let Some(top) = limbs.last_mut() {
            *top |= 1;
        }
        magnitude(&limbs)
    }

    #[test]
    fn a_reciprocal_is_the_floor_of_the_base_power_over_the_divisor() {
        for (seed, len) in [
            (1, 1),
            (2, 47),
            (3, 48),
            (4, 49),
            (5, 97),
            (6, 300),
            (7, 1100),
            (8, 4000),
        ] {
            let d = number(seed, len).shift_left_bits(0);
            let shift = d.limbs.last().map_or(0, |top| top.leading_zeros() as usize);
            let d = d.shift_left_bits(shift);
            let v = reciprocal(&d, true, Never).expect("nothing stops it");
            let (expected, _) = base_power(2 * len).long_division(&d, Never);
            assert_eq!(v.limbs, expected.limbs, "{len} limbs");
        }
    }

    #[test]
    fn division_by_a_reciprocal_is_the_long_division() {
        for (seed, (a, b)) in [
            (1, 1),
            (5, 3),
            (100, 49),
            (100, 60),
            (1000, 49),
            (2000, 999),
            (5000, 1700),
            (9000, 3000),
            (3000, 3000),
            (40, 60),
        ]
        .into_iter()
        .enumerate()
        {
            let (x, y) = (
                number(seed as u64 * 2 + 11, a),
                number(seed as u64 * 2 + 12, b),
            );
            let divisor = Divisor::new(&y, Never).expect("a divisor");
            let (q, r) = divisor.divmod(&x, Never).expect("nothing stops it");
            let (eq, er) = x.long_division(&y, Never);
            assert_eq!((q.limbs, r.limbs), (eq.limbs, er.limbs), "{a} by {b} limbs");
        }
    }

    #[test]
    fn a_reused_divisor_divides_as_a_fresh_one() {
        // One exact reciprocal and one left approximate.
        for divisor in [1600, 2600] {
            let d = number(77, divisor);
            let reused = Divisor::reused(&d, Never).expect("a divisor");
            assert!(
                reused.kept.is_some(),
                "a divisor this long keeps its transforms"
            );
            for (seed, len) in [
                (1, divisor),
                (2, 2 * divisor),
                (3, 3 * divisor + 7),
                (4, 100),
            ] {
                let x = number(seed, len);
                let (q, r) = reused.divmod(&x, Never).expect("nothing stops it");
                let (eq, er) = x.long_division(&d, Never);
                assert_eq!(
                    (q.limbs, r.limbs),
                    (eq.limbs, er.limbs),
                    "{len} by {divisor} limbs"
                );
            }
        }
    }

    #[test]
    fn divisors_at_the_edges_of_their_limbs_divide_exactly() {
        // A divisor of all ones and one of a single top bit sit at the two ends of the normalized
        // range, where the reciprocal is largest and smallest.
        for len in [60, 200, 1600, 2400] {
            let ones = magnitude(&vec![Limb::MAX; len]);
            let mut low = vec![0; len];
            low[len - 1] = 1 << 63;
            let power = magnitude(&low);
            for d in [ones, power] {
                let x = number(len as u64, 2 * len + 5);
                let (q, r) = Divisor::new(&d, Never)
                    .expect("a divisor")
                    .divmod(&x, Never)
                    .expect("ran");
                let (eq, er) = x.long_division(&d, Never);
                assert_eq!((q.limbs, r.limbs), (eq.limbs, er.limbs), "{len} limbs");
            }
        }
    }
}
