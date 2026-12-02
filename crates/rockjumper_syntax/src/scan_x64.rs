// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lexer's bulk scans on x86-64, with SSE2.
//!
//! As on arm64 the intrinsics are `#[target_feature]` functions. SSE2 is part of every x86-64
//! target, and the one load reads the sixteen bytes its reference names.

use core::arch::x86_64::{
    __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_min_epu8, _mm_movemask_epi8, _mm_or_si128,
    _mm_set1_epi8, _mm_sub_epi8,
};

/// A byte for `_mm_set1_epi8`, which takes it signed.
#[inline(always)]
const fn splat(b: u8) -> i8 {
    b as i8
}

/// The lanes where `v` is `b`.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn eq(v: __m128i, b: u8) -> __m128i {
    // SAFETY: SSE2, as the module says.
    unsafe { _mm_cmpeq_epi8(v, _mm_set1_epi8(splat(b))) }
}

/// Unsigned `x < n` per lane, true where the smaller of `x` and `n - 1` is `x`.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn below(x: __m128i, n: u8) -> __m128i {
    // SAFETY: SSE2, as the module says.
    unsafe { _mm_cmpeq_epi8(_mm_min_epu8(x, _mm_set1_epi8(splat(n - 1))), x) }
}

/// The index of the first lane set in `bits` (a `movemask`), or sixteen.
#[inline(always)]
fn first(bits: i32) -> usize {
    (bits as u32 | 1 << 16).trailing_zeros() as usize
}

#[inline(always)]
fn load(chunk: &[u8; 16]) -> __m128i {
    // SAFETY: SSE2, and an unaligned load of the sixteen bytes `chunk` names.
    unsafe { _mm_loadu_si128(chunk.as_ptr().cast()) }
}

#[inline(always)]
fn or(a: __m128i, b: __m128i) -> __m128i {
    // SAFETY: SSE2, as the module says.
    unsafe { _mm_or_si128(a, b) }
}

#[inline(always)]
fn mask(v: __m128i) -> i32 {
    // SAFETY: SSE2, as the module says.
    unsafe { _mm_movemask_epi8(v) }
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn ident_run(chunk: &[u8; 16]) -> usize {
    let v = load(chunk);
    // SAFETY: SSE2, as the module says.
    let (letter, digit) = unsafe {
        let lower = _mm_or_si128(v, _mm_set1_epi8(0x20));
        (
            below(_mm_sub_epi8(lower, _mm_set1_epi8(splat(b'a'))), 26),
            below(_mm_sub_epi8(v, _mm_set1_epi8(splat(b'0'))), 10),
        )
    };
    let ident = or(or(letter, digit), or(eq(v, b'_'), eq(v, b'$')));
    first(!mask(ident) & 0xffff)
}

#[inline(always)]
pub(super) fn blank_run(chunk: &[u8; 16]) -> usize {
    let v = load(chunk);
    first(!mask(or(eq(v, b' '), eq(v, b'\t'))) & 0xffff)
}

#[inline(always)]
pub(super) fn until3(chunk: &[u8; 16], a: u8, b: u8, c: u8) -> usize {
    let v = load(chunk);
    first(mask(or(or(eq(v, a), eq(v, b)), eq(v, c))))
}

#[inline(always)]
pub(super) fn until4(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
    let v = load(chunk);
    first(mask(or(or(eq(v, a), eq(v, b)), or(eq(v, c), eq(v, d)))))
}

#[inline(always)]
pub(super) fn until3_or_wide(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
    let v = load(chunk);
    // A byte at or above 0x80 has its sign bit set, which is what `movemask` reads.
    first(mask(or(or(eq(v, a), eq(v, b)), or(eq(v, c), eq(v, d)))) | mask(v))
}
