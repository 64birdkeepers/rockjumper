// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The limb kernels over little-endian runs of 64-bit limbs.
//!
//! Products, squares, sums, differences and the cached modulus's reduction for [`bigint`].
//! Up to [`WRITTEN_OUT`] limbs the columns are written out per length so they unroll whole, and
//! longer operands take schoolbook columns in four running sums.
//!
//! [`bigint`]: super::bigint

use std::cmp::Ordering;

use super::bigint::{Asks, Limb};

/// Two limbs' worth, what a product of two limbs is held in.
type Wide = u128;
/// How wide a limb is.
const LIMB_BITS: u32 = Limb::BITS;

/// The longest operand a written-out kernel takes, eight limbs, 512 bits.
const WRITTEN_OUT: usize = 8;

/// `a·b` as its low and its high limb.
#[inline(always)]
fn wide_mul(a: Limb, b: Limb) -> (Limb, Limb) {
    let product = Wide::from(a) * Wide::from(b);
    (product as Limb, (product >> LIMB_BITS) as Limb)
}

/// A column's running sum, three limbs, the lowest first.
///
/// Eight limb products and the carry from below stay below `b^3`.
type Sum = (Limb, Limb, Limb);

/// `a·b` added into a column's sum, carries chained by `adds`, `adcs` and `cinc`.
#[inline(always)]
fn mac(sum: &mut Sum, a: Limb, b: Limb) {
    let (low, high) = wide_mul(a, b);
    let (first, carry) = sum.0.overflowing_add(low);
    let (second, over) = sum.1.carrying_add(high, carry);
    *sum = (first, second, sum.2 + Limb::from(over));
}

/// A finished column's limb, the sum moved down a limb for the next.
#[inline(always)]
fn shift(sum: &mut Sum) -> Limb {
    let low = sum.0;
    *sum = (sum.1, sum.2, 0);
    low
}

/// Column `k` of `x·y`, for lengths known here, added into `sum`.
#[inline(always)]
fn column<const X: usize, const Y: usize>(k: usize, x: &[Limb; X], y: &[Limb; Y], sum: &mut Sum) {
    let mut i = k.saturating_sub(Y - 1);
    while i <= k.min(X - 1) {
        mac(sum, x[i], y[k - i]);
        i += 1;
    }
}

/// Column `k` of `x²` added into `sum`.
///
/// Each cross product is made once and doubled, and an even column's diagonal square added alone.
#[inline(always)]
fn square_column<const N: usize>(k: usize, x: &[Limb; N], sum: &mut Sum) {
    let mut cross: Sum = (0, 0, 0);
    let mut i = k.saturating_sub(N - 1);
    while 2 * i < k {
        mac(&mut cross, x[i], x[k - i]);
        i += 1;
    }
    let doubled = (
        cross.0 << 1,
        cross.1 << 1 | cross.0 >> (LIMB_BITS - 1),
        cross.2 << 1 | cross.1 >> (LIMB_BITS - 1),
    );
    let (first, carry) = sum.0.overflowing_add(doubled.0);
    let (second, over) = sum.1.carrying_add(doubled.1, carry);
    *sum = (first, second, sum.2 + doubled.2 + Limb::from(over));
    if k.is_multiple_of(2) {
        mac(sum, x[k / 2], x[k / 2]);
    }
}

/// `k` bound to each literal in turn, the block written out once for each.
macro_rules! unroll {
    ($k:ident in [$($n:literal)*] $body:block) => { $( { let $k: usize = $n; $body } )* };
}

/// The kernels for one length, `N` limbs, `W` twice it, `M` one more.
///
/// The column lists of an `N`-by-`N` product, of a `2N`-by-`M` one from `2N - 2` up, and the lowest
/// `M` columns.
macro_rules! written_out {
    ($name:ident, $n:literal, $w:literal, $m:literal, [$($product:literal)*], [$($high:literal)*], [$($low:literal)*]) => {
        /// The kernels written out for this many limbs.
        mod $name {
            use super::{column, square_column, shift, Limb, Sum};

            const N: usize = $n;
            const W: usize = $w;
            const M: usize = $m;
            const _: () = assert!(W == 2 * N && M == N + 1);

            /// `z = x·y`.
            #[inline(always)]
            pub(super) fn product(z: &mut [Limb; W], x: &[Limb; N], y: &[Limb; N]) {
                let mut sum: Sum = (0, 0, 0);
                unroll!(k in [$($product)*] {
                    column::<N, N>(k, x, y, &mut sum);
                    z[k] = shift(&mut sum);
                });
                z[W - 1] = sum.0;
            }

            /// `z = x²`.
            #[inline(always)]
            pub(super) fn square(z: &mut [Limb; W], x: &[Limb; N]) {
                let mut sum: Sum = (0, 0, 0);
                unroll!(k in [$($product)*] {
                    square_column::<N>(k, x, &mut sum);
                    z[k] = shift(&mut sum);
                });
                z[W - 1] = sum.0;
            }

            /// `r = a mod p` for `a` below `b^2N`, by Barrett's `inverse`, `⌊b^2N / p⌋`.
            ///
            /// The quotient is estimated from `a·inverse`'s columns from `2N - 2` up.
            #[inline(always)]
            pub(super) fn reduce(r: &mut [Limb], a: &[Limb; W], p: &[Limb; N], inverse: &[Limb; M]) {
                let mut sum: Sum = (0, 0, 0);
                let mut quotient = [0; M];
                unroll!(k in [$($high)*] {
                    column::<W, M>(k, a, inverse, &mut sum);
                    let limb = shift(&mut sum);
                    if k >= W {
                        quotient[k - W] = limb;
                    }
                });
                quotient[N] = sum.0;
                // The quotient times `p`, modulo `b^(N+1)`, the lowest `M` columns.
                let mut sum: Sum = (0, 0, 0);
                let mut product = [0; M];
                unroll!(k in [$($low)*] {
                    column::<N, M>(k, p, &quotient, &mut sum);
                    product[k] = shift(&mut sum);
                });
                let mut rest = [0; M];
                let mut borrow = false;
                for ((rest, &a), &product) in rest.iter_mut().zip(a).zip(&product) {
                    (*rest, borrow) = a.borrowing_sub(product, borrow);
                }
                loop {
                    let mut less = [0; M];
                    let mut borrow = false;
                    for (i, less) in less.iter_mut().enumerate() {
                        (*less, borrow) = rest[i].borrowing_sub(if i < N { p[i] } else { 0 }, borrow);
                    }
                    if borrow {
                        break;
                    }
                    rest = less;
                }
                r.copy_from_slice(&rest[..N]);
            }
        }
    };
}

written_out!(two, 2, 4, 3, [0 1 2], [2 3 4 5], [0 1 2]);
written_out!(three, 3, 6, 4, [0 1 2 3 4], [4 5 6 7 8], [0 1 2 3]);
written_out!(four, 4, 8, 5, [0 1 2 3 4 5 6], [6 7 8 9 10 11], [0 1 2 3 4]);
written_out!(five, 5, 10, 6, [0 1 2 3 4 5 6 7 8], [8 9 10 11 12 13 14], [0 1 2 3 4 5]);
written_out!(six, 6, 12, 7, [0 1 2 3 4 5 6 7 8 9 10], [10 11 12 13 14 15 16 17], [0 1 2 3 4 5 6]);
written_out!(seven, 7, 14, 8, [0 1 2 3 4 5 6 7 8 9 10 11 12], [12 13 14 15 16 17 18 19 20], [0 1 2 3 4 5 6 7]);
written_out!(eight, 8, 16, 9, [0 1 2 3 4 5 6 7 8 9 10 11 12 13 14], [14 15 16 17 18 19 20 21 22 23], [0 1 2 3 4 5 6 7 8]);

/// `from` padded with zeros to `N` limbs, at most `N` given.
///
/// A limb at a time, avoiding a `memcpy` call for a few limbs.
#[inline(always)]
fn padded<const N: usize>(from: &[Limb]) -> [Limb; N] {
    if let Ok(whole) = <[Limb; N]>::try_from(from) {
        return whole;
    }
    std::array::from_fn(|i| from.get(i).copied().unwrap_or(0))
}

/// A written-out product of `N`-limb kernels into `z`, past whose length it does not reach.
#[inline(always)]
fn into<const W: usize>(z: &mut [Limb], made: &[Limb; W]) {
    if let Ok(whole) = <&mut [Limb; W]>::try_from(&mut *z) {
        *whole = *made;
    } else {
        debug_assert!(
            made[z.len()..].iter().all(|&limb| limb == 0),
            "a product fits its room"
        );
        for (out, &limb) in z.iter_mut().zip(made) {
            *out = limb;
        }
    }
}

/// `z = x·y`, where `z` has exactly both lengths' room and neither is empty.
pub(crate) fn mul(z: &mut [Limb], x: &[Limb], y: &[Limb]) {
    debug_assert!(
        !x.is_empty() && !y.is_empty() && z.len() == x.len() + y.len(),
        "the product has room for both factors' limbs"
    );
    let (long, short) = if x.len() >= y.len() { (x, y) } else { (y, x) };
    if short.len() == 1 {
        return mul_single(z, long, short[0]);
    }
    macro_rules! written {
        ($kernel:ident, $n:literal, $w:literal) => {{
            let mut made = [0; $w];
            $kernel::product(&mut made, &padded::<$n>(long), &padded::<$n>(short));
            into(z, &made);
        }};
    }
    match long.len() {
        2 => written!(two, 2, 4),
        3 => written!(three, 3, 6),
        4 => written!(four, 4, 8),
        5 => written!(five, 5, 10),
        6 => written!(six, 6, 12),
        7 => written!(seven, 7, 14),
        8 => written!(eight, 8, 16),
        _ => {
            columns(z, long, short, 0);
        }
    }
}

/// The shorter factor's length from which a product is split in halves (Karatsuba).
///
/// Three half products and some sums cost less than the four half products the columns take from
/// about here.
pub(crate) const SPLIT_FROM: usize = 40;

/// `z = x·y` as [`mul`], or [`square`] for one slice, by halves from [`SPLIT_FROM`] limbs, in
/// thirds for balanced factors from [`toom::SPLIT_IN_THREE_FROM`] and by transforms from
/// [`ntt::TRANSFORMED_FROM`].
///
/// `stop` is asked between the halves. Small numbers take [`mul`] alone.
///
/// [`ntt::TRANSFORMED_FROM`]: super::ntt::TRANSFORMED_FROM
/// [`toom::SPLIT_IN_THREE_FROM`]: super::bigint::toom::SPLIT_IN_THREE_FROM
pub(crate) fn product(z: &mut [Limb], x: &[Limb], y: &[Limb], stop: impl Asks) {
    let (long, short) = if x.len() >= y.len() { (x, y) } else { (y, x) };
    if short.len() >= super::ntt::TRANSFORMED_FROM {
        super::ntt::product(z, long, short, stop);
    } else if short.len() >= super::bigint::toom::SPLIT_IN_THREE_FROM
        && 3 * short.len() >= 2 * long.len()
    {
        super::bigint::toom::product(z, long, short, stop);
    } else if short.len() >= SPLIT_FROM {
        split_product(z, long, short, stop);
    } else if std::ptr::eq(x, y) {
        square(z, x);
    } else {
        mul(z, x, y);
    }
}

/// `z = x·y` by halves, `x` no shorter than `y` and `y` from [`SPLIT_FROM`] limbs.
///
/// With `m` half of `x`, `x·y = x₁y₁·b^2m + ((x₀ + x₁)(y₀ + y₁) - x₀y₀ - x₁y₁)·b^m + x₀y₀`,
/// a much longer `x` taken a `y` at a time. Asked to stop, it leaves `z` unfinished.
#[cold]
#[inline(never)]
fn split_product(z: &mut [Limb], x: &[Limb], y: &[Limb], stop: impl Asks) {
    let (n, k) = (x.len(), y.len());
    if stop.asked() {
        return;
    }
    if 2 * k <= n {
        z.fill(0);
        let mut piece = vec![0; 2 * k];
        for (at, part) in x.chunks(k).enumerate() {
            let piece = &mut piece[..part.len() + k];
            product(piece, part, y, stop);
            if stop.asked() {
                return;
            }
            add_at(&mut z[at * k..], piece);
        }
        return;
    }
    let m = n / 2;
    let (x0, x1) = (trimmed(&x[..m]), &x[m..]);
    let (y0, y1) = (trimmed(&y[..m]), &y[m..]);
    let (low, high) = z.split_at_mut(2 * m);
    product_or_zero(low, x0, y0, stop);
    product_or_zero(high, x1, y1, stop);
    let sum_x = sum(x0, x1);
    let sum_y = (!std::ptr::eq(x, y)).then(|| sum(y0, y1));
    let sum_y = sum_y.as_deref().unwrap_or(&sum_x);
    let mut middle = vec![0; sum_x.len() + sum_y.len()];
    product_or_zero(&mut middle, &sum_x, sum_y, stop);
    if stop.asked() {
        return;
    }
    let borrow = sub_at(&mut middle, &z[..2 * m]) | sub_at(&mut middle, &z[2 * m..]);
    debug_assert!(!borrow, "the middle product holds both halves' products");
    let middle = trimmed(&middle);
    add_at(&mut z[m..], middle);
}

/// `z = x·y`, or zero where either is.
fn product_or_zero(z: &mut [Limb], x: &[Limb], y: &[Limb], stop: impl Asks) {
    let (x, y) = (trimmed(x), trimmed(y));
    if x.is_empty() || y.is_empty() {
        z.fill(0);
        return;
    }
    let made = x.len() + y.len();
    product(&mut z[..made], x, y, stop);
    z[made..].fill(0);
}

/// `x + y`, trimmed.
fn sum(x: &[Limb], y: &[Limb]) -> Vec<Limb> {
    let (long, short) = if x.len() >= y.len() { (x, y) } else { (y, x) };
    let mut out = long.to_vec();
    out.push(0);
    add_at(&mut out, short);
    let len = trimmed(&out).len();
    out.truncate(len);
    out
}

/// `z += y`, the carry run up through `z`, which has room for it.
fn add_at(z: &mut [Limb], y: &[Limb]) {
    let mut carry = false;
    for (out, &y) in z.iter_mut().zip(y) {
        (*out, carry) = out.carrying_add(y, carry);
    }
    for out in &mut z[y.len()..] {
        if !carry {
            return;
        }
        (*out, carry) = out.overflowing_add(1);
    }
    debug_assert!(!carry, "the sum has room");
}

/// `z -= y` for `y` no longer than `z`, true where the borrow leaves the top.
fn sub_at(z: &mut [Limb], y: &[Limb]) -> bool {
    let y = trimmed(y);
    let mut borrow = false;
    for (out, &y) in z.iter_mut().zip(y) {
        (*out, borrow) = out.borrowing_sub(y, borrow);
    }
    for out in &mut z[y.len()..] {
        if !borrow {
            return false;
        }
        (*out, borrow) = out.overflowing_sub(1);
    }
    borrow
}

/// `x` without its zero limbs at the top.
fn trimmed(x: &[Limb]) -> &[Limb] {
    let len = x
        .iter()
        .rposition(|&limb| limb != 0)
        .map_or(0, |top| top + 1);
    &x[..len]
}

/// `z = x²`, where `z` has twice `x`'s length and `x` is not empty.
pub(crate) fn square(z: &mut [Limb], x: &[Limb]) {
    debug_assert!(
        !x.is_empty() && z.len() == 2 * x.len(),
        "the square has room for twice the limbs"
    );
    macro_rules! written {
        ($kernel:ident, $n:literal, $w:literal) => {{
            let mut made = [0; $w];
            $kernel::square(&mut made, &padded::<$n>(x));
            into(z, &made);
        }};
    }
    match x.len() {
        1 => mul_single(z, x, x[0]),
        2 => written!(two, 2, 4),
        3 => written!(three, 3, 6),
        4 => written!(four, 4, 8),
        5 => written!(five, 5, 10),
        6 => written!(six, 6, 12),
        7 => written!(seven, 7, 14),
        8 => written!(eight, 8, 16),
        _ => square_columns(z, x),
    }
}

/// `z = x·y` for one limb `y`.
fn mul_single(z: &mut [Limb], x: &[Limb], y: Limb) {
    let mut carry = 0;
    for (out, &limb) in z.iter_mut().zip(x) {
        (*out, carry) = limb.carrying_mul(y, carry);
    }
    z[x.len()] = carry;
    z[x.len() + 1..].fill(0);
}

/// Columns of `x·y` from `from` up, into `z[from..]`.
///
/// Neither `x` nor `y` is empty.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn columns(z: &mut [Limb], x: &[Limb], y: &[Limb], from: usize) {
    let (xl, yl) = (x.len(), y.len());
    assert!(xl > 0 && yl > 0, "a product of limbs");
    let (xs, ys) = (x.as_ptr(), y.as_ptr());
    let (mut next, mut next_carry, mut carry): (Limb, Limb, Limb) = (0, 0, 0);
    for (k, out) in z.iter_mut().enumerate().skip(from) {
        let (mut limb, over) = next.overflowing_add(carry);
        next = next_carry + Limb::from(over);
        (carry, next_carry) = (0, 0);
        let last = k.min(xl - 1);
        let mut i = k.saturating_sub(yl - 1);
        while i <= last {
            // SAFETY: `i` is at most `last`, below `x`'s length. It starts at `k - (yl - 1)` or
            // zero, so `k - i` is at most `yl - 1` and never below zero.
            let (low, high) = unsafe { wide_mul(*xs.add(i), *ys.add(k - i)) };
            let (sum, over) = limb.overflowing_add(low);
            limb = sum;
            carry += Limb::from(over);
            let (sum, over) = next.overflowing_add(high);
            next = sum;
            next_carry += Limb::from(over);
            i += 1;
        }
        *out = limb;
    }
}

/// `z = x²` past the written-out kernels' length.
///
/// The cross products once, doubled, and the diagonal's squares.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn square_columns(z: &mut [Limb], x: &[Limb]) {
    let n = x.len();
    let xs = x.as_ptr();
    let mut sum: Sum = (0, 0, 0);
    for (k, out) in z.iter_mut().enumerate() {
        let mut cross: Sum = (0, 0, 0);
        let mut i = k.saturating_sub(n - 1);
        while 2 * i < k {
            // SAFETY: `i` is below `k - i`, which is at most `n - 1` because `i` starts at
            // `k - (n - 1)` or zero, both are indices of `x`.
            unsafe { mac(&mut cross, *xs.add(i), *xs.add(k - i)) };
            i += 1;
        }
        let doubled = (
            cross.0 << 1,
            cross.1 << 1 | cross.0 >> (LIMB_BITS - 1),
            cross.2 << 1 | cross.1 >> (LIMB_BITS - 1),
        );
        let (first, carry) = sum.0.overflowing_add(doubled.0);
        let (second, over) = sum.1.carrying_add(doubled.1, carry);
        sum = (first, second, sum.2 + doubled.2 + Limb::from(over));
        if k.is_multiple_of(2) && k / 2 < n {
            mac(&mut sum, x[k / 2], x[k / 2]);
        }
        *out = shift(&mut sum);
    }
}

/// `r = a mod p`, Barrett's reduction by the cached `inverse`, `⌊b^2n / p⌋`.
///
/// `a` has `n` to `2n` limbs, `r` has `n`, `scratch` room for `a` and the inverse. Written out for
/// small `p`.
pub(crate) fn reduce(
    r: &mut [Limb],
    a: &[Limb],
    p: &[Limb],
    inverse: &[Limb],
    scratch: &mut [Limb],
) {
    let n = p.len();
    debug_assert!(
        n >= 2 && (n..=2 * n).contains(&a.len()) && inverse.len() == n + 1 && r.len() == n,
        "the operands have the sizes the reciprocal was made for"
    );
    macro_rules! written {
        ($kernel:ident, $n:literal, $w:literal, $m:literal) => {{
            let (Ok(p), Ok(inverse)) =
                (<&[Limb; $n]>::try_from(p), <&[Limb; $m]>::try_from(inverse))
            else {
                unreachable!("the divisor and its inverse have their lengths")
            };
            return $kernel::reduce(r, &padded::<$w>(a), p, inverse);
        }};
    }
    if n <= WRITTEN_OUT && a.len() + 1 >= 2 * n {
        match n {
            2 => written!(two, 2, 4, 3),
            3 => written!(three, 3, 6, 4),
            4 => written!(four, 4, 8, 5),
            5 => written!(five, 5, 10, 6),
            6 => written!(six, 6, 12, 7),
            7 => written!(seven, 7, 14, 8),
            8 => written!(eight, 8, 16, 9),
            _ => {}
        }
    }
    // The estimate, `a·inverse` from column `2n - 2`, the quotient from 2n up.
    let space = a.len() + inverse.len();
    let scratch = &mut scratch[..space];
    columns(scratch, a, inverse, 2 * n - 2);
    let (low, quotient) = scratch.split_at_mut(2 * n);
    // The estimate times `p`, modulo `b^(n+1)`.
    let product = &mut low[..=n];
    columns(product, p, quotient, 0);
    let mut borrow = false;
    for ((r, &a), &product) in r.iter_mut().zip(a).zip(&*product) {
        (*r, borrow) = a.borrowing_sub(product, borrow);
    }
    let mut top = a
        .get(n)
        .copied()
        .unwrap_or(0)
        .wrapping_sub(product[n])
        .wrapping_sub(Limb::from(borrow));
    while top != 0 || compare(r, p) != Ordering::Less {
        top = top.wrapping_sub(Limb::from(sub_in_place(r, p)));
    }
}

/// `z = x + y` for `x` at least as long as `y`, into `z` one limb longer.
///
/// Answers the limbs the sum takes. Written out up to [`WRITTEN_OUT`] limbs, as the products are.
#[inline]
pub(crate) fn add(z: &mut [Limb], x: &[Limb], y: &[Limb]) -> usize {
    debug_assert!(
        x.len() >= y.len() && z.len() > x.len(),
        "the longer operand comes first and the result has room for a carry"
    );
    match x.len() {
        2 => return add_written::<2>(z, x, y),
        3 => return add_written::<3>(z, x, y),
        4 => return add_written::<4>(z, x, y),
        5 => return add_written::<5>(z, x, y),
        6 => return add_written::<6>(z, x, y),
        7 => return add_written::<7>(z, x, y),
        8 => return add_written::<8>(z, x, y),
        _ => {}
    }
    let mut carry = false;
    for ((out, &x), &y) in z.iter_mut().zip(x).zip(y) {
        (*out, carry) = x.carrying_add(y, carry);
    }
    for (out, &x) in z[y.len()..].iter_mut().zip(&x[y.len()..]) {
        (*out, carry) = x.overflowing_add(Limb::from(carry));
    }
    z[x.len()] = Limb::from(carry);
    x.len() + usize::from(carry)
}

/// [`add`] at `N` limbs.
#[inline(always)]
fn add_written<const N: usize>(z: &mut [Limb], x: &[Limb], y: &[Limb]) -> usize {
    let (x, y, z) = (padded::<N>(x), padded::<N>(y), &mut z[..=N]);
    let mut carry = false;
    for i in 0..N {
        (z[i], carry) = x[i].carrying_add(y[i], carry);
    }
    z[N] = Limb::from(carry);
    N + usize::from(carry)
}

/// `z = x - y` for an `x` no smaller than `y`, into `z` of `x`'s length. Written out as [`add`] is.
#[inline]
pub(crate) fn sub(z: &mut [Limb], x: &[Limb], y: &[Limb]) {
    debug_assert!(
        x.len() >= y.len() && z.len() >= x.len(),
        "the longer operand comes first and the result has room for it"
    );
    match x.len() {
        2 => return sub_written::<2>(z, x, y),
        3 => return sub_written::<3>(z, x, y),
        4 => return sub_written::<4>(z, x, y),
        5 => return sub_written::<5>(z, x, y),
        6 => return sub_written::<6>(z, x, y),
        7 => return sub_written::<7>(z, x, y),
        8 => return sub_written::<8>(z, x, y),
        _ => {}
    }
    let mut borrow = false;
    for ((out, &x), &y) in z.iter_mut().zip(x).zip(y) {
        (*out, borrow) = x.borrowing_sub(y, borrow);
    }
    for (out, &x) in z[y.len()..].iter_mut().zip(&x[y.len()..]) {
        (*out, borrow) = x.overflowing_sub(Limb::from(borrow));
    }
    debug_assert!(!borrow, "the larger less the smaller");
}

/// [`sub`] at `N` limbs.
#[inline(always)]
fn sub_written<const N: usize>(z: &mut [Limb], x: &[Limb], y: &[Limb]) {
    let (x, y, z) = (padded::<N>(x), padded::<N>(y), &mut z[..N]);
    let mut borrow = false;
    for i in 0..N {
        (z[i], borrow) = x[i].borrowing_sub(y[i], borrow);
    }
    debug_assert!(!borrow, "the larger less the smaller");
}

/// `x -= y` over `y`'s length, answering whether it borrowed out of the top.
///
/// The cached modulus's subtractions, of its own length, are written out.
#[inline]
pub(crate) fn sub_in_place(x: &mut [Limb], y: &[Limb]) -> bool {
    if x.len() == y.len() {
        match y.len() {
            4 => return sub_in_place_written::<4>(x, y),
            6 => return sub_in_place_written::<6>(x, y),
            _ => {}
        }
    }
    let mut borrow = false;
    for (x, &y) in x.iter_mut().zip(y) {
        (*x, borrow) = x.borrowing_sub(y, borrow);
    }
    borrow
}

/// [`sub_in_place`] at `N` limbs of both.
#[inline(always)]
fn sub_in_place_written<const N: usize>(x: &mut [Limb], y: &[Limb]) -> bool {
    let (x, y) = (
        <&mut [Limb; N]>::try_from(x).expect("N limbs"),
        <&[Limb; N]>::try_from(y).expect("N limbs"),
    );
    let mut borrow = false;
    for i in 0..N {
        (x[i], borrow) = x[i].borrowing_sub(y[i], borrow);
    }
    borrow
}

/// `a mod p` by Crandall's fold, written out for a four-limb `p`, into `out[..4]`.
///
/// For `a` of four to eight limbs with `b^4 = q·p + c`, as for `2^255 - 19` and secp256k1's prime.
/// `false` for another length. A subtraction of `p` is kept unless it borrowed.
#[inline]
pub(crate) fn fold(out: &mut [Limb], a: &[Limb], p: &[Limb], c: Limb) -> bool {
    match p.len() {
        4 => fold_written::<4>(out, a, p, c),
        _ => return false,
    }
    true
}

#[inline(always)]
fn fold_written<const N: usize>(out: &mut [Limb], a: &[Limb], p: &[Limb], c: Limb) {
    let (low, high, p) = (padded::<N>(&a[..N]), padded::<N>(&a[N..]), padded::<N>(p));
    // `low + high·c`, each column at most `(b - 1) + (b - 1)·c + c`, two limbs.
    let (mut t, mut carry) = ([0; N], 0);
    for i in 0..N {
        let total = Wide::from(low[i]) + Wide::from(high[i]) * Wide::from(c) + Wide::from(carry);
        (t[i], carry) = (total as Limb, (total >> LIMB_BITS) as Limb);
    }
    // What came out of the top folded the same way, two limbs at most, and a carry out of all.
    let rest = Wide::from(carry) * Wide::from(c);
    let mut top = false;
    (t[0], top) = t[0].carrying_add(rest as Limb, top);
    (t[1], top) = t[1].carrying_add((rest >> LIMB_BITS) as Limb, top);
    for limb in &mut t[2..] {
        (*limb, top) = limb.carrying_add(0, top);
    }
    let mut top = Limb::from(top);
    loop {
        let (mut less, mut borrow) = ([0; N], false);
        for i in 0..N {
            (less[i], borrow) = t[i].borrowing_sub(p[i], borrow);
        }
        if top == 0 && borrow {
            break;
        }
        (t, top) = (less, top - Limb::from(borrow));
    }
    out[..N].copy_from_slice(&t);
}

/// Whether two runs of limbs are equal, a limb at a time.
///
/// Avoids `memcmp` for a cached divisor's few limbs.
#[inline]
pub(crate) fn same(a: &[Limb], b: &[Limb]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    // A field element's four limbs at once, without a branch for each.
    if let (Ok(a), Ok(b)) = (<&[Limb; 4]>::try_from(a), <&[Limb; 4]>::try_from(b)) {
        return (a[0] ^ b[0]) | (a[1] ^ b[1]) | (a[2] ^ b[2]) | (a[3] ^ b[3]) == 0;
    }
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return false;
        }
    }
    true
}

/// How two runs of limbs of one length compare as magnitudes, leading zeros and all.
#[inline]
pub(crate) fn compare(a: &[Limb], b: &[Limb]) -> Ordering {
    debug_assert_eq!(a.len(), b.len(), "both operands have as many limbs");
    for (x, y) in a.iter().rev().zip(b.iter().rev()) {
        if x != y {
            return x.cmp(y);
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A product the slow way, row by row, for the kernels to agree with.
    fn product(x: &[Limb], y: &[Limb]) -> Vec<Limb> {
        let mut z = vec![0; x.len() + y.len()];
        for (i, &a) in x.iter().enumerate() {
            let mut carry = 0;
            for (j, &b) in y.iter().enumerate() {
                (z[i + j], carry) = a.carrying_mul_add(b, z[i + j], carry);
            }
            z[i + y.len()] = carry;
        }
        z
    }

    /// Limbs from a generator reaching both extremes and xorshift values between.
    fn limbs(state: &mut u64, len: usize) -> Vec<Limb> {
        (0..len)
            .map(|_| {
                *state ^= *state << 13;
                *state ^= *state >> 7;
                *state ^= *state << 17;
                match *state % 7 {
                    0 => Limb::MAX,
                    1 => 0,
                    2 => 1 << 63,
                    _ => *state,
                }
            })
            .collect()
    }

    #[test]
    fn products_and_squares_agree_with_rows_at_every_length() {
        let mut state = 0x9e37_79b9_7f4a_7c15;
        for long in 1..=12 {
            for short in 1..=long {
                for _ in 0..40 {
                    let (x, y) = (limbs(&mut state, long), limbs(&mut state, short));
                    let mut z = vec![0; long + short];
                    mul(&mut z, &x, &y);
                    assert_eq!(z, product(&x, &y), "{long} by {short} limbs");
                    mul(&mut z, &y, &x);
                    assert_eq!(z, product(&x, &y), "{short} by {long} limbs");
                }
            }
            for _ in 0..40 {
                let x = limbs(&mut state, long);
                let mut z = vec![0; 2 * long];
                square(&mut z, &x);
                assert_eq!(z, product(&x, &x), "{long} limbs squared");
            }
        }
    }

    #[test]
    fn products_split_in_halves_agree_with_rows() {
        let mut state = 0x51_7cc1_b727_220a;
        let lengths = [40, 41, 47, 63, 64, 80, 81, 97, 130, 257];
        for &long in &lengths {
            for short in [40, 41, long / 2 + 1, long - 1, long]
                .into_iter()
                .filter(|&s| s >= 40 && s <= long)
            {
                for _ in 0..4 {
                    let (x, y) = (limbs(&mut state, long), limbs(&mut state, short));
                    let mut z = vec![0; long + short];
                    super::product(&mut z, &x, &y, super::super::bigint::Never);
                    assert_eq!(z, product(&x, &y), "{long} by {short} limbs");
                }
            }
            // A factor twice the other's length and more, taken the shorter's length at a time.
            let (x, y) = (limbs(&mut state, 3 * long + 5), limbs(&mut state, 40));
            let mut z = vec![0; x.len() + 40];
            super::product(&mut z, &x, &y, super::super::bigint::Never);
            assert_eq!(z, product(&x, &y), "{} by 40 limbs", x.len());
            // Halves of nothing but zero, and of nothing but ones, where the carries run furthest.
            for fill in [0, Limb::MAX] {
                let mut x = limbs(&mut state, long);
                x[..long / 2].fill(fill);
                let mut z = vec![0; 2 * long];
                super::product(&mut z, &x, &x.clone(), super::super::bigint::Never);
                assert_eq!(z, product(&x, &x), "{long} limbs, half {fill:#x}");
                super::product(&mut z, &x, &x, super::super::bigint::Never);
                assert_eq!(z, product(&x, &x), "{long} limbs squared, half {fill:#x}");
            }
            let x = limbs(&mut state, long);
            let mut z = vec![0; 2 * long];
            super::product(&mut z, &x, &x, super::super::bigint::Never);
            assert_eq!(z, product(&x, &x), "{long} limbs squared");
        }
    }

    #[test]
    fn sums_and_differences_agree_with_a_limb_at_a_time_at_every_length() {
        let mut state = 0x2545_f491_4f6c_dd1d;
        for long in 1..=12 {
            for short in 1..=long {
                for _ in 0..40 {
                    let (x, y) = (limbs(&mut state, long), limbs(&mut state, short));
                    let mut wanted = vec![0; long + 1];
                    let mut carry = false;
                    for i in 0..long {
                        (wanted[i], carry) =
                            x[i].carrying_add(y.get(i).copied().unwrap_or(0), carry);
                    }
                    wanted[long] = Limb::from(carry);
                    let mut z = vec![0; long + 1];
                    assert_eq!(
                        add(&mut z, &x, &y),
                        long + usize::from(carry),
                        "{long} + {short} limbs"
                    );
                    assert_eq!(z, wanted, "{long} + {short} limbs");
                    // The sum less either term is the other.
                    let mut back = vec![0; long + 1];
                    sub(&mut back, &wanted, &y);
                    assert_eq!(back[..long], x[..], "{long} + {short} - {short} limbs");
                    if short == long {
                        let mut x2 = x.clone();
                        let borrowed = sub_in_place(&mut x2, &y);
                        let mut in_full = vec![0; long + 1];
                        let mut x_wide = x;
                        x_wide.push(1);
                        sub(&mut in_full, &x_wide, &y);
                        assert_eq!(x2[..], in_full[..long], "{long} -= {short} limbs");
                        assert_eq!(
                            borrowed,
                            in_full[long] == 0,
                            "{long} -= {short} limbs borrows"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_reduction_agrees_with_the_long_division_at_every_length() {
        use crate::heap::bigint::BigInt;
        let mut state = 0x2545_f491_4f6c_dd1d;
        for n in 2..=11 {
            for _ in 0..30 {
                let mut p = limbs(&mut state, n);
                p[n - 1] |= 1 << (state % 64);
                let divisor = BigInt {
                    negative: false,
                    limbs: p.as_slice(),
                };
                let mut power = vec![0; 2 * n + 1];
                power[2 * n] = 1;
                let (inverse, _) = BigInt {
                    negative: false,
                    limbs: power.as_slice(),
                }
                .divmod(&divisor)
                .expect("a divisor is not zero");
                let mut inverse = inverse.limbs.to_vec();
                inverse.resize(n + 1, 0);
                let mut scratch = vec![0; 3 * n + 1];
                for len in n..=2 * n {
                    let mut a = limbs(&mut state, len);
                    a[len - 1] |= 1;
                    let dividend = BigInt {
                        negative: false,
                        limbs: a.as_slice(),
                    };
                    let want = dividend.remainder(&divisor).expect("a divisor is not zero");
                    let mut want = want.limbs.to_vec();
                    want.resize(n, 0);
                    let mut r = vec![0; n];
                    reduce(&mut r, &a, &p, &inverse, &mut scratch);
                    assert_eq!(r, want, "{len} limbs by {n}");
                }
            }
        }
    }
}
