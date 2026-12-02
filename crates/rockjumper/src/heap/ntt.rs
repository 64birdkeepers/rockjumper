// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Products of long magnitudes by number-theoretic transforms.
//!
//! The limbs of each factor are the coefficients of a polynomial, and their product is the
//! convolution of the two. It is taken modulo three primes below 2^63, each time as the inverse
//! transform of the pointwise product of the factors' transforms, and the Chinese remainder theorem
//! joins the three residues into each column, which is under 2^186. The columns' carries then
//! spread over the product's limbs. A column of `n` products of two limbs is under n·2^128, so the
//! three primes cover factors of up to 2^57 limbs, and their groups hold the roots of unity of every
//! power of two up to 2^33, the longest transform.
//!
//! Residues stay in their ordinary form and the roots in Montgomery's, so that one Montgomery
//! multiplication is a residue times a root. Below 2^62, four times a prime fits a limb, so the
//! butterflies keep residues below twice the prime and reduce them fully only at the end (Harvey).
//! The forward transform takes the coefficients in order and leaves them in bit-reversed order, the
//! inverse takes them so and puts them back, and no permutation is needed between.

use super::bigint::{Asks, Limb};

/// The shorter factor's length from which a product is made by transforms.
pub(crate) const TRANSFORMED_FROM: usize = 800;

/// The bytes outside the heap a product of `len` limbs takes in transforms, three residues and two
/// factors of the transforms' length, none where the shorter factor is below [`TRANSFORMED_FROM`].
pub(crate) fn transient_bytes(shorter: usize, len: usize) -> usize {
    if shorter < TRANSFORMED_FROM {
        return 0;
    }
    len.next_power_of_two().saturating_mul(5 * size_of::<u64>())
}

/// One of the transforms' primes, `c·2^33 + 1` between 2^61 and 2^62, so that four times it fits a
/// limb.
#[derive(Clone, Copy)]
struct Prime {
    p: u64,
    /// `-p^-1` modulo 2^64, for Montgomery's reduction.
    neg_inv: u64,
    /// 2^64 modulo `p`, Montgomery's form of one.
    r: u64,
    /// `2p`, the bound the butterflies keep residues under.
    twice: u64,
    /// `2^62 - p`, what 2^62 leaves modulo `p`.
    delta: u64,
    /// A generator of the multiplicative group modulo `p`.
    generator: u64,
    /// Its place among [`PRIMES`], which names its roots.
    index: usize,
}

/// `a·b mod p` by a wide remainder, for the constants alone.
const fn mul_mod(a: u64, b: u64, p: u64) -> u64 {
    ((a as u128 * b as u128) % p as u128) as u64
}

/// `a^e mod p` by squaring, for the constants alone.
const fn pow_mod(mut a: u64, mut e: u64, p: u64) -> u64 {
    let mut out = 1 % p;
    a %= p;
    while e > 0 {
        if e & 1 == 1 {
            out = mul_mod(out, a, p);
        }
        a = mul_mod(a, a, p);
        e >>= 1;
    }
    out
}

const fn prime(p: u64, generator: u64, index: usize) -> Prime {
    // Newton's iteration for the inverse modulo 2^64. An odd `p` is its own inverse to three bits,
    // and each step doubles the bits that are right.
    let mut inv = p;
    let mut step = 0;
    while step < 5 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(p.wrapping_mul(inv)));
        step += 1;
    }
    let r = ((1u128 << 64) % p as u128) as u64;
    Prime {
        p,
        neg_inv: inv.wrapping_neg(),
        r,
        twice: 2 * p,
        delta: (1 << 62) - p,
        generator,
        index,
    }
}

/// The three primes, largest first, as Garner's reconstruction below wants them.
const PRIMES: [Prime; 3] = [
    prime(0x3fff_ffee_0000_0001, 3, 0),
    prime(0x3fff_ffb4_0000_0001, 19, 1),
    prime(0x3fff_ffa0_0000_0001, 3, 2),
];

/// Each prime's roots of unity of order `2^k` at `k`, in Montgomery's form, forward and inverse.
const ROOTS: [[[u64; 34]; 2]; 3] = [
    [roots(PRIMES[0], false), roots(PRIMES[0], true)],
    [roots(PRIMES[1], false), roots(PRIMES[1], true)],
    [roots(PRIMES[2], false), roots(PRIMES[2], true)],
];

const fn roots(prime: Prime, inverse: bool) -> [u64; 34] {
    let mut out = [0; 34];
    let mut k = 0;
    while k < 34 {
        let mut root = pow_mod(prime.generator, (prime.p - 1) >> k, prime.p);
        if inverse {
            root = pow_mod(root, prime.p - 2, prime.p);
        }
        out[k] = prime.montgomery(root);
        k += 1;
    }
    out
}

/// The largest stage whose twiddles a thread keeps, a few megabytes for every prime and direction.
const KEPT_HALF: usize = 1 << 16;

thread_local! {
    /// The twiddles of every stage up to [`KEPT_HALF`], for each prime and direction, a stage of
    /// `h` pairs at `h - 1` to `2h - 1`, made as the transforms first need them.
    static TWIDDLES: std::cell::RefCell<[Vec<u64>; 6]> = const {
        std::cell::RefCell::new([Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()])
    };
}

impl Prime {
    /// `a·b·2^-64` modulo `p`, below `2p`, for `a·b` under `4p²`, as a residue below `4p` times a root
    /// below `p` or two residues below `2p` are.
    #[inline(always)]
    fn mul_lazy(self, a: u64, b: u64) -> u64 {
        let t = u128::from(a) * u128::from(b);
        let m = (t as u64).wrapping_mul(self.neg_inv);
        ((t + u128::from(m) * u128::from(self.p)) >> 64) as u64
    }

    /// [`Prime::mul_lazy`] reduced below `p`, a residue times a root in Montgomery's form being the
    /// plain product.
    #[inline(always)]
    fn mul(self, a: u64, b: u64) -> u64 {
        self.full(self.mul_lazy(a, b))
    }

    /// A value below `2p` brought below `p`.
    #[inline(always)]
    fn full(self, v: u64) -> u64 {
        if v >= self.p { v - self.p } else { v }
    }

    /// A value below `4p` brought below `2p`.
    #[inline(always)]
    fn half(self, v: u64) -> u64 {
        if v >= self.twice { v - self.twice } else { v }
    }

    #[inline(always)]
    fn add(self, a: u64, b: u64) -> u64 {
        self.full(a + b)
    }

    #[inline(always)]
    fn sub(self, a: u64, b: u64) -> u64 {
        if a >= b { a - b } else { a + self.p - b }
    }

    /// A residue below `2p` of a value below twice another prime, as Garner's steps carry.
    #[inline(always)]
    fn reduce(self, v: u64) -> u64 {
        self.full(v)
    }

    /// A limb's residue, folding its top two bits by `2^62 ≡ delta`.
    #[inline(always)]
    fn reduce_limb(self, limb: Limb) -> u64 {
        // Under 2^62 plus three deltas, which is under twice the prime.
        self.full((limb & ((1 << 62) - 1)) + (limb >> 62) * self.delta)
    }

    /// A plain residue in Montgomery's form.
    const fn montgomery(self, a: u64) -> u64 {
        mul_mod(a, self.r, self.p)
    }

    /// Montgomery's form of a root of unity of order `n`, a power of two, or of its inverse.
    fn root(self, n: usize, inverse: bool) -> u64 {
        ROOTS[self.index][usize::from(inverse)][n.trailing_zeros() as usize]
    }

    /// `run` with the twiddles of the stage of `half` pairs, kept up to [`KEPT_HALF`] and made into
    /// `table` past it.
    fn with_twiddles(
        self,
        inverse: bool,
        half: usize,
        table: &mut [u64],
        run: impl FnOnce(&[u64]),
    ) {
        if half > KEPT_HALF {
            self.powers(self.root(2 * half, inverse), half, table);
            run(&table[..half]);
            return;
        }
        TWIDDLES.with_borrow_mut(|kept| {
            let kept = &mut kept[2 * self.index + usize::from(inverse)];
            // The stages are kept in order, the next one's pairs as many as all before plus one.
            while kept.len() < 2 * half - 1 {
                let stage = kept.len() + 1;
                let w = self.root(2 * stage, inverse);
                let mut at = self.r;
                for _ in 0..stage {
                    kept.push(at);
                    at = self.mul(at, w);
                }
            }
            run(&kept[half - 1..2 * half - 1]);
        });
    }

    /// `w^0, w^1, … w^(half-1)` in Montgomery's form into `table`.
    fn powers(self, w: u64, half: usize, table: &mut [u64]) {
        let mut at = self.r;
        for slot in &mut table[..half] {
            *slot = at;
            at = self.mul(at, w);
        }
    }

    /// The transform of `a` in place, its length a power of two, the output in bit-reversed order.
    ///
    /// Residues below `2p` in and out.
    fn forward(self, a: &mut [u64], table: &mut [u64]) {
        let n = a.len();
        let mut half = n / 2;
        while half >= 1 {
            self.with_twiddles(false, half, table, |twiddles| {
                for block in a.chunks_exact_mut(2 * half) {
                    let (low, high) = block.split_at_mut(half);
                    for ((x, y), &w) in low.iter_mut().zip(high.iter_mut()).zip(twiddles) {
                        let (u, v) = (*x, *y);
                        *x = self.half(u + v);
                        *y = self.mul_lazy(u + self.twice - v, w);
                    }
                }
            });
            half /= 2;
        }
    }

    /// The inverse of [`Prime::forward`] but for the factor of the length, input in bit-reversed
    /// order and output in order.
    ///
    /// Residues below `2p` in and out.
    fn inverse(self, a: &mut [u64], table: &mut [u64]) {
        let n = a.len();
        let mut half = 1;
        while half < n {
            self.with_twiddles(true, half, table, |twiddles| {
                for block in a.chunks_exact_mut(2 * half) {
                    let (low, high) = block.split_at_mut(half);
                    for ((x, y), &w) in low.iter_mut().zip(high.iter_mut()).zip(twiddles) {
                        let (u, v) = (*x, self.mul_lazy(*y, w));
                        *x = self.half(u + v);
                        *y = self.half(u + self.twice - v);
                    }
                }
            });
            half *= 2;
        }
    }

    /// A factor's limbs as residues, `n` long, transformed.
    fn transformed(self, from: &[Limb], n: usize, table: &mut [u64]) -> Vec<u64> {
        let mut out = vec![0u64; n];
        for (slot, &limb) in out.iter_mut().zip(from) {
            *slot = self.reduce_limb(limb);
        }
        self.forward(&mut out, table);
        out
    }

    /// The convolution of `x` and `y` modulo this prime, `n` long.
    ///
    /// `None` where `stop` asked between the transforms.
    fn convolution(
        self,
        x: &[Limb],
        y: &[Limb],
        n: usize,
        table: &mut [u64],
        stop: impl Asks,
    ) -> Option<Vec<u64>> {
        let mut a = self.transformed(x, n, table);
        if stop.asked() {
            return None;
        }
        if std::ptr::eq(x, y) {
            for v in &mut a {
                *v = self.mul_lazy(*v, *v);
            }
        } else {
            let b = self.transformed(y, n, table);
            if stop.asked() {
                return None;
            }
            for (v, &w) in a.iter_mut().zip(&b) {
                *v = self.mul_lazy(*v, w);
            }
        }
        self.finished(&mut a, table);
        Some(a)
    }

    /// The pointwise products `a` transformed back, below `p`.
    fn finished(self, a: &mut [u64], table: &mut [u64]) {
        self.inverse(a, table);
        // The pointwise products took a factor 2^-64 and the inverse one of the length, both undone
        // at once by a factor in Montgomery's form.
        let n_inverse = pow_mod(a.len() as u64 % self.p, self.p - 2, self.p);
        let scale = self.montgomery(mul_mod(n_inverse, self.r, self.p));
        for v in a.iter_mut() {
            *v = self.mul(*v, scale);
        }
    }
}

/// A factor transformed once for its products with others up to a length, as a divisor's are many
/// times over.
pub(crate) struct Fixed {
    /// The factor's length in limbs.
    len: usize,
    /// The transforms' length.
    n: usize,
    /// The factor's transform modulo each prime, below twice it.
    transforms: Vec<Vec<u64>>,
}

impl Fixed {
    /// `factor` transformed for products with factors of up to `other` limbs, `None` where `stop`
    /// asked.
    pub(crate) fn new(factor: &[Limb], other: usize, stop: impl Asks) -> Option<Self> {
        let n = (factor.len() + other - 1).next_power_of_two();
        let mut table = vec![0u64; n / 2 + 1];
        let mut transforms = Vec::with_capacity(3);
        for prime in PRIMES {
            transforms.push(prime.transformed(factor, n, &mut table));
            if stop.asked() {
                return None;
            }
        }
        Some(Self {
            len: factor.len(),
            n,
            transforms,
        })
    }

    /// Whether a product with a factor of `other` limbs fits the transforms.
    pub(crate) fn fits(&self, other: usize) -> bool {
        other > 0 && self.len + other - 1 <= self.n
    }

    /// `x` times the factor, as long as both, `None` where `stop` asked.
    pub(crate) fn times(&self, x: &[Limb], stop: impl Asks) -> Option<Vec<Limb>> {
        debug_assert!(self.fits(x.len()), "a product its transforms hold");
        let mut table = vec![0u64; self.n / 2 + 1];
        let mut residues = Vec::with_capacity(3);
        for (prime, fixed) in PRIMES.into_iter().zip(&self.transforms) {
            let mut a = prime.transformed(x, self.n, &mut table);
            if stop.asked() {
                return None;
            }
            for (v, &w) in a.iter_mut().zip(fixed) {
                *v = prime.mul_lazy(*v, w);
            }
            prime.finished(&mut a, &mut table);
            residues.push(a);
        }
        let mut z = vec![0; x.len() + self.len];
        join(&mut z, self.n, &residues);
        Some(z)
    }
}

/// Garner's constants for joining the three residues, each in Montgomery's form for its prime.
struct Garner {
    /// `p0^-1 mod p1`.
    inv01: u64,
    /// `p0 mod p2`.
    p0_mod2: u64,
    /// `(p0·p1)^-1 mod p2`.
    inv012: u64,
    /// `p0·p1`, under 2^126.
    p01: u128,
}

const GARNER: Garner = {
    let [p0, p1, p2] = [PRIMES[0].p, PRIMES[1].p, PRIMES[2].p];
    let p01_mod2 = mul_mod(p0 % p2, p1 % p2, p2);
    Garner {
        inv01: PRIMES[1].montgomery(pow_mod(p0 % p1, p1 - 2, p1)),
        p0_mod2: PRIMES[2].montgomery(p0 % p2),
        inv012: PRIMES[2].montgomery(pow_mod(p01_mod2, p2 - 2, p2)),
        p01: p0 as u128 * p1 as u128,
    }
};

/// `z = x·y` by transforms, `z` as long as both, the shorter factor from [`TRANSFORMED_FROM`]
/// limbs.
///
/// `stop` is asked between the transforms. Asked to stop, it leaves `z` unfinished.
#[cold]
#[inline(never)]
pub(crate) fn product(z: &mut [Limb], x: &[Limb], y: &[Limb], stop: impl Asks) {
    let len = x.len() + y.len();
    debug_assert!(z.len() >= len, "the product has room for both factors");
    let n = (len - 1).next_power_of_two();
    let mut table = vec![0u64; n / 2 + 1];
    let mut residues = Vec::with_capacity(3);
    for prime in PRIMES {
        let Some(residue) = prime.convolution(x, y, n, &mut table, stop) else {
            return;
        };
        residues.push(residue);
    }
    join(&mut z[..len], n, &residues);
    z[len..].fill(0);
}

/// The columns the three residues name, joined by Garner's steps and their carries spread over
/// `z`, which is the product's length.
fn join(z: &mut [Limb], n: usize, residues: &[Vec<u64>]) {
    let [p0, p1, p2] = PRIMES;
    let Garner {
        inv01,
        p0_mod2,
        inv012,
        p01,
    } = GARNER;
    let (p01_low, p01_high) = (p01 as u64, (p01 >> 64) as u64);
    // The carry into the next column, under 2^126.
    let mut carry: u128 = 0;
    for (at, slot) in z.iter_mut().enumerate() {
        let (r0, r1, r2) = match at {
            at if at < n => (residues[0][at], residues[1][at], residues[2][at]),
            _ => (0, 0, 0),
        };
        // `x = t0 + p0·t1 + p0·p1·t2` with each `t` below its prime.
        let t0 = r0;
        let t1 = p1.mul(p1.sub(r1, p1.reduce(t0)), inv01);
        let below01 = p2.add(p2.reduce(t0), p2.mul(p2.reduce(t1), p0_mod2));
        let t2 = p2.mul(p2.sub(r2, below01), inv012);
        let low_part = u128::from(t0) + u128::from(p0.p) * u128::from(t1);
        let low_product = u128::from(p01_low) * u128::from(t2);
        let high_product = u128::from(p01_high) * u128::from(t2);
        let (column_low, overflow) = (low_part as u64).overflowing_add(low_product as u64);
        let column_high =
            (low_part >> 64) + (low_product >> 64) + high_product + u128::from(overflow);
        let sum = u128::from(column_low) + (carry & u128::from(u64::MAX));
        *slot = sum as u64;
        carry = (carry >> 64) + column_high + (sum >> 64);
    }
    debug_assert!(carry == 0, "the product fits both factors' limbs");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::bigint::Never;
    use crate::heap::digits;

    /// A run of limbs from a seed, by xorshift.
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

    fn by_columns(x: &[Limb], y: &[Limb]) -> Vec<Limb> {
        let mut z = vec![0; x.len() + y.len()];
        digits::mul(&mut z, x, y);
        z
    }

    fn by_transforms(x: &[Limb], y: &[Limb]) -> Vec<Limb> {
        let mut z = vec![0; x.len() + y.len()];
        product(&mut z, x, y, Never);
        z
    }

    #[test]
    fn the_primes_hold_their_roots_and_reductions() {
        for prime in PRIMES {
            assert!(prime.p > 1 << 61 && prime.p < 1 << 62 && (prime.p - 1) % (1 << 33) == 0);
            for limb in [
                0,
                1,
                prime.p - 1,
                prime.p,
                2 * prime.p,
                1 << 62,
                Limb::MAX,
                Limb::MAX - 7,
            ] {
                assert_eq!(
                    prime.reduce_limb(limb),
                    limb % prime.p,
                    "{limb:#x} modulo {:#x}",
                    prime.p
                );
            }
            assert_eq!(prime.p.wrapping_mul(prime.neg_inv.wrapping_neg()), 1);
            // A root of order 2^33 has order exactly that, its 2^32nd power being minus one.
            let root = pow_mod(prime.generator, (prime.p - 1) >> 33, prime.p);
            assert_eq!(pow_mod(root, 1 << 32, prime.p), prime.p - 1);
            assert_eq!(prime.mul(prime.montgomery(7), 1), 7);
            // A root times its inverse is one, at every order the table holds.
            for k in [1, 12, 33] {
                assert_eq!(
                    prime.mul(prime.root(1 << k, false), prime.root(1 << k, true)),
                    prime.r
                );
            }
        }
    }

    #[test]
    fn transformed_products_are_the_columns_products() {
        for (seed, (a, b)) in [
            (1, 1),
            (2, 1),
            (3, 5),
            (64, 64),
            (100, 37),
            (1000, 1000),
            (1500, 3001),
            (4096, 4096),
            (5000, 17),
        ]
        .into_iter()
        .enumerate()
        {
            let (x, y) = (limbs(seed as u64 * 2 + 1, a), limbs(seed as u64 * 2 + 2, b));
            assert_eq!(
                by_transforms(&x, &y),
                by_columns(&x, &y),
                "{a} by {b} limbs"
            );
        }
    }

    #[test]
    fn a_fixed_factor_multiplies_as_a_fresh_one() {
        let fixed = limbs(91, 1700);
        let held = Fixed::new(&fixed, 2000, Never).expect("nothing stops it");
        for (seed, len) in [(1, 1), (2, 999), (3, 2000)] {
            let x = limbs(seed, len);
            assert!(held.fits(len));
            assert_eq!(
                held.times(&x, Never).expect("nothing stops it"),
                by_columns(&x, &fixed)
            );
        }
    }

    #[test]
    fn the_largest_columns_fit_the_three_primes() {
        // Every limb all ones makes every column as large as its length allows.
        for (a, b) in [(1, 1), (2048, 2048), (3000, 1000)] {
            let (x, y) = (vec![Limb::MAX; a], vec![Limb::MAX; b]);
            assert_eq!(
                by_transforms(&x, &y),
                by_columns(&x, &y),
                "{a} by {b} limbs of ones"
            );
        }
        let x = vec![Limb::MAX; 2000];
        let mut z = vec![0; 4000];
        product(&mut z, &x, &x, Never);
        assert_eq!(z, by_columns(&x, &x), "a square");
    }
}
