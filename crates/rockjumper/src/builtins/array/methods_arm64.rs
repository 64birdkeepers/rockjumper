// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sixteen-value element scan on arm64, by NEON.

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
    use std::arch::aarch64::{
        vceqq_u64, vcltq_u64, vdupq_n_u64, vld1q_u64, vmaxvq_u32, vorrq_u64, vreinterpretq_u32_u64,
    };
    // SAFETY: sixteen values, which are their words (`Value` is `repr(transparent)` over `u64`),
    // read two at a time. NEON is in every arm64 machine.
    unsafe {
        let words = sixteen.as_ptr().cast::<u64>();
        let (wanted, empty, tagged) = (
            vdupq_n_u64(bits),
            vdupq_n_u64(hole),
            vdupq_n_u64(rockjumper_jit::layout::TAG_BASE),
        );
        let mut seen = vdupq_n_u64(0);
        for pair in 0..8 {
            let two = vld1q_u64(words.add(2 * pair));
            let mut stops = vceqq_u64(two, wanted);
            if HOLES {
                stops = vorrq_u64(stops, vceqq_u64(two, empty));
            }
            if DOUBLES {
                stops = vorrq_u64(stops, vcltq_u64(two, tagged));
            }
            seen = vorrq_u64(seen, stops);
        }
        vmaxvq_u32(vreinterpretq_u32_u64(seen)) != 0
    }
}
