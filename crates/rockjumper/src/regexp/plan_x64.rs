// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The unit counts on x86-64, by SSE2.

use core::arch::x86_64::{
    _mm_add_epi32, _mm_cmpeq_epi8, _mm_cmpeq_epi16, _mm_cvtsi128_si32, _mm_cvtsi128_si64,
    _mm_loadu_si128, _mm_sad_epu8, _mm_set1_epi8, _mm_set1_epi16, _mm_setzero_si128,
    _mm_shuffle_epi32, _mm_srli_si128, _mm_sub_epi8, _mm_sub_epi16, _mm_unpackhi_epi16,
    _mm_unpacklo_epi16,
};

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn count_byte(hay: &[u8], pin: u8) -> usize {
    let (chunks, tail) = hay.as_chunks::<16>();
    let mut total = 0;
    for block in chunks.chunks(usize::from(u8::MAX)) {
        // SAFETY: SSE2 is part of every x86-64 target, and each load reads one sixteen-byte chunk
        // of `hay`, which needs no alignment. A lane counts at most 255 matches, one per chunk of
        // the block.
        total += unsafe {
            let wanted = _mm_set1_epi8(pin as i8);
            let mut lanes = _mm_setzero_si128();
            for chunk in block {
                // A match compares as all ones, minus one, subtracting it counts it.
                let units = _mm_loadu_si128(chunk.as_ptr().cast());
                lanes = _mm_sub_epi8(lanes, _mm_cmpeq_epi8(units, wanted));
            }
            // Each half's sixteen-bit sum of its eight lanes, in its low word.
            let halves = _mm_sad_epu8(lanes, _mm_setzero_si128());
            _mm_cvtsi128_si64(halves) + _mm_cvtsi128_si64(_mm_srli_si128::<8>(halves))
        } as usize;
    }
    total
        + tail
            .iter()
            .map(|&unit| usize::from(unit == pin))
            .sum::<usize>()
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn count_wide(hay: &[u16], pin: u16) -> usize {
    let (chunks, tail) = hay.as_chunks::<8>();
    let mut total = 0;
    for block in chunks.chunks(usize::from(u16::MAX)) {
        // SAFETY: as `count_byte`'s, eight units a load.
        total += unsafe {
            let wanted = _mm_set1_epi16(pin as i16);
            let mut lanes = _mm_setzero_si128();
            for chunk in block {
                let units = _mm_loadu_si128(chunk.as_ptr().cast());
                lanes = _mm_sub_epi16(lanes, _mm_cmpeq_epi16(units, wanted));
            }
            // The eight counts widened to four thirty-two-bit sums, then added across.
            let zero = _mm_setzero_si128();
            let four = _mm_add_epi32(
                _mm_unpacklo_epi16(lanes, zero),
                _mm_unpackhi_epi16(lanes, zero),
            );
            let two = _mm_add_epi32(four, _mm_shuffle_epi32::<0b01_00_11_10>(four));
            let one = _mm_add_epi32(two, _mm_shuffle_epi32::<0b10_11_00_01>(two));
            _mm_cvtsi128_si32(one) as u32
        } as usize;
    }
    total
        + tail
            .iter()
            .map(|&unit| usize::from(unit == pin))
            .sum::<usize>()
}
