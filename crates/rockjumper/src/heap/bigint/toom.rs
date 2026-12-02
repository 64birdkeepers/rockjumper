// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Products of middling magnitudes by Toom's three-way split.
//!
//! Each factor is split in three parts of `k` limbs, a polynomial of degree two in `b^k`, and their
//! product, of degree four, is known from its values at five points, 0, 1, -1, -2 and infinity.
//! Five products of a third the length take the place of the nine the columns take, and Bodrato's
//! sequence of sums, halvings and one exact division by three turns the values back into the
//! coefficients.

use super::{Asks, BigInt, LIMB_BITS, Limb, Limbs, significant};

/// The shorter factor's length from which a balanced product is split in three.
pub(crate) const SPLIT_IN_THREE_FROM: usize = 150;

/// A magnitude from limbs, its leading zeros dropped.
fn magnitude(limbs: &[Limb]) -> BigInt {
    BigInt {
        negative: false,
        limbs: Limbs::from_slice(&limbs[..significant(limbs)]),
    }
}

/// `z = x·y` from five products a third as long, `z` as long as both factors.
///
/// Asked to stop, it leaves `z` unfinished.
#[cold]
#[inline(never)]
pub(crate) fn product(z: &mut [Limb], x: &[Limb], y: &[Limb], stop: impl Asks) {
    let k = x.len().max(y.len()).div_ceil(3);
    let part = |from: &[Limb], at: usize| {
        let start = (at * k).min(from.len());
        let end = ((at + 1) * k).min(from.len());
        magnitude(&from[start..end])
    };
    let points = |from: &[Limb]| {
        let (a0, a1, a2) = (part(from, 0), part(from, 1), part(from, 2));
        let even = a0.add(&a2);
        let at_one = even.add(&a1);
        let at_minus_one = even.sub(&a1);
        // `a0 - 2·a1 + 4·a2`
        let at_minus_two = a0.sub(&a1.shift_left_bits(1)).add(&a2.shift_left_bits(2));
        (a0, at_one, at_minus_one, at_minus_two, a2)
    };
    let (x0, x1, xm1, xm2, x8) = points(x);
    let (y0, y1, ym1, ym2, y8) = points(y);
    let r0 = x0.mul_until(&y0, stop);
    let r1 = x1.mul_until(&y1, stop);
    let rm1 = xm1.mul_until(&ym1, stop);
    let rm2 = xm2.mul_until(&ym2, stop);
    let r8 = x8.mul_until(&y8, stop);
    if stop.asked() {
        return;
    }
    // Bodrato's sequence, every division exact.
    let three = BigInt::from_u64(3);
    let (mut c3, _) = rm2.sub(&r1).divmod(&three).expect("three is not zero");
    let mut c1 = r1.sub(&rm1).shift_right_bits(1);
    let mut c2 = rm1.sub(&r0);
    c3 = c2.sub(&c3).shift_right_bits(1).add(&r8.shift_left_bits(1));
    c2 = c2.add(&c1).sub(&r8);
    c1 = c1.sub(&c3);
    let mut total = r0;
    for (at, coefficient) in [(1, c1), (2, c2), (3, c3), (4, r8)] {
        debug_assert!(
            !coefficient.negative,
            "a product's coefficients are not negative"
        );
        total = total.add(&coefficient.shift_left_bits(at * k * LIMB_BITS));
    }
    let len = x.len() + y.len();
    z[..len].fill(0);
    z[..total.limbs.len()].copy_from_slice(&total.limbs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::bigint::Never;
    use crate::heap::digits;

    fn limbs(seed: u64, len: usize) -> Vec<Limb> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            })
            .collect()
    }

    #[test]
    fn products_split_in_three_are_the_columns_products() {
        for (seed, (a, b)) in [
            (1, 1),
            (2, 3),
            (3, 150),
            (150, 150),
            (200, 151),
            (301, 299),
            (500, 500),
            (700, 480),
        ]
        .into_iter()
        .enumerate()
        {
            for (x, y) in [
                (limbs(seed as u64 * 2 + 1, a), limbs(seed as u64 * 2 + 2, b)),
                (vec![Limb::MAX; a], vec![Limb::MAX; b]),
            ] {
                let mut by_columns = vec![0; a + b];
                digits::mul(&mut by_columns, &x, &y);
                let mut split = vec![0; a + b];
                product(&mut split, &x, &y, Never);
                assert_eq!(split, by_columns, "{a} by {b} limbs");
            }
        }
    }
}
