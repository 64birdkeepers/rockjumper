// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The JSON string scan on arm64, by NEON.

use super::methods::plain_run_words;

/// The first byte from `at` a JSON string cannot hold as is, or the end.
///
/// A quote, a backslash or a control character. What the parser scans to and the writer copies up
/// to, sixteen bytes at a time.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
#[inline]
pub(super) fn plain_run(units: &[u8], mut at: usize) -> usize {
    use core::arch::aarch64::{
        vceqq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8, vreinterpret_u64_u8,
        vreinterpretq_u16_u8, vshrn_n_u16,
    };
    // Four bits a byte, the first byte lowest, of the sixteen from `from`.
    // SAFETY: the caller's sixteen bytes from `from` are inside `units`. NEON is part of every
    // arm64 this builds for.
    let hits = |from: usize| unsafe {
        let chunk = vld1q_u8(units.as_ptr().add(from));
        let hit = vorrq_u8(
            vorrq_u8(
                vceqq_u8(chunk, vdupq_n_u8(b'"')),
                vceqq_u8(chunk, vdupq_n_u8(b'\\')),
            ),
            vcltq_u8(chunk, vdupq_n_u8(0x20)),
        );
        vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
            hit,
        ))))
    };
    while at + 16 <= units.len() {
        let bits = hits(at);
        if bits != 0 {
            return at + bits.trailing_zeros() as usize / 4;
        }
        at += 16;
    }
    // The last few as the sixteen that end at the end, its bytes before `at` left out.
    if at < units.len()
        && let Some(start) = units.len().checked_sub(16)
    {
        let bits = hits(start) & !0u64 << (4 * (at - start));
        return if bits == 0 {
            units.len()
        } else {
            start + bits.trailing_zeros() as usize / 4
        };
    }
    plain_run_words(units, at)
}
