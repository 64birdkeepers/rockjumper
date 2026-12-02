// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The JSON string scan on x86-64, by SSE2.

use super::methods::plain_run_words;

/// The first byte from `at` a JSON string cannot hold as is, or the end.
///
/// A quote, a backslash or a control character, sixteen bytes at a time. A control character is
/// a byte its unsigned minimum with `0x1F` leaves alone.
#[expect(
    clippy::cast_ptr_alignment,
    reason = "`_mm_loadu_si128` reads unaligned"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
#[inline]
pub(super) fn plain_run(units: &[u8], mut at: usize) -> usize {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_min_epu8, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8,
    };
    // A bit a byte, the first byte lowest, of the sixteen from `from`.
    // SAFETY: the caller's sixteen bytes from `from` are inside `units`, read unaligned. SSE2 is
    // part of every x86-64.
    let hits = |from: usize| unsafe {
        let chunk = _mm_loadu_si128(units.as_ptr().add(from).cast::<__m128i>());
        let control = _mm_cmpeq_epi8(_mm_min_epu8(chunk, _mm_set1_epi8(0x1f)), chunk);
        let hit = _mm_or_si128(
            _mm_or_si128(
                _mm_cmpeq_epi8(chunk, _mm_set1_epi8(b'"' as i8)),
                _mm_cmpeq_epi8(chunk, _mm_set1_epi8(b'\\' as i8)),
            ),
            control,
        );
        _mm_movemask_epi8(hit) as u32
    };
    while at + 16 <= units.len() {
        let bits = hits(at);
        if bits != 0 {
            return at + bits.trailing_zeros() as usize;
        }
        at += 16;
    }
    // The last few as the sixteen that end at the end, its bytes before `at` left out.
    if at < units.len()
        && let Some(start) = units.len().checked_sub(16)
    {
        let bits = hits(start) & !0u32 << (at - start);
        return if bits == 0 {
            units.len()
        } else {
            start + bits.trailing_zeros() as usize
        };
    }
    plain_run_words(units, at)
}
