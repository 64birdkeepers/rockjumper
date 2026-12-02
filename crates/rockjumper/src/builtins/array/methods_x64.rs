// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sixteen-value element scan on x86-64, by SSE4.2's sixty-four-bit compares.

use crate::value::Value;

/// Whether any of sixteen values has either word's bits, a hole, or a double.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn any_of<const HOLES: bool, const DOUBLES: bool>(
    sixteen: &[Value; 16],
    bits: u64,
    hole: u64,
) -> bool {
    use core::arch::x86_64::{
        _mm_cmpeq_epi64, _mm_cmpgt_epi64, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi64x,
        _mm_setzero_si128, _mm_testz_si128, _mm_xor_si128,
    };
    // SAFETY: sixteen values, which are their words (`Value` is `repr(transparent)` over `u64`),
    // read two at a time with loads that need no alignment. SSE4.2 is in the build's target
    // features, which this is compiled only with.
    unsafe {
        let words = sixteen.as_ptr();
        let (wanted, empty) = (_mm_set1_epi64x(bits as i64), _mm_set1_epi64x(hole as i64));
        // A double is below the tags as unsigned words, or as signed with the sign bits flipped.
        let sign = _mm_set1_epi64x(i64::MIN);
        let tagged = _mm_set1_epi64x((rockjumper_jit::layout::TAG_BASE ^ (1 << 63)) as i64);
        let mut seen = _mm_setzero_si128();
        for pair in 0..8 {
            let two = _mm_loadu_si128(words.add(2 * pair).cast());
            let mut stops = _mm_cmpeq_epi64(two, wanted);
            if HOLES {
                stops = _mm_or_si128(stops, _mm_cmpeq_epi64(two, empty));
            }
            if DOUBLES {
                stops = _mm_or_si128(stops, _mm_cmpgt_epi64(tagged, _mm_xor_si128(two, sign)));
            }
            seen = _mm_or_si128(seen, stops);
        }
        _mm_testz_si128(seen, seen) == 0
    }
}
