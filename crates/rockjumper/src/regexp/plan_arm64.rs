// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The unit counts on arm64, by NEON.

/// How many units of `hay` are `pin`, sixteen bytes at a time.
///
/// Into sixteen byte-wide counters added up before one could wrap.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn count_byte(hay: &[u8], pin: u8) -> usize {
    use core::arch::aarch64::{vaddlvq_u8, vceqq_u8, vdupq_n_u8, vld1q_u8, vsubq_u8};
    let (chunks, tail) = hay.as_chunks::<16>();
    let mut total = 0;
    for block in chunks.chunks(usize::from(u8::MAX)) {
        // SAFETY: NEON is part of every aarch64 target, and each load reads one sixteen-byte chunk
        // of `hay`. A lane counts at most 255 matches, one per chunk of the block.
        total += usize::from(unsafe {
            let wanted = vdupq_n_u8(pin);
            let mut lanes = vdupq_n_u8(0);
            for chunk in block {
                // A match compares as all ones, minus one, subtracting it counts it.
                lanes = vsubq_u8(lanes, vceqq_u8(vld1q_u8(chunk.as_ptr()), wanted));
            }
            vaddlvq_u8(lanes)
        });
    }
    total
        + tail
            .iter()
            .map(|&unit| usize::from(unit == pin))
            .sum::<usize>()
}

/// How many units of `hay` are `pin`, eight at a time.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn count_wide(hay: &[u16], pin: u16) -> usize {
    use core::arch::aarch64::{vaddlvq_u16, vceqq_u16, vdupq_n_u16, vld1q_u16, vsubq_u16};
    let (chunks, tail) = hay.as_chunks::<8>();
    let mut total = 0;
    for block in chunks.chunks(usize::from(u16::MAX)) {
        // SAFETY: as `count_byte`'s, eight units a load.
        total += unsafe {
            let wanted = vdupq_n_u16(pin);
            let mut lanes = vdupq_n_u16(0);
            for chunk in block {
                lanes = vsubq_u16(lanes, vceqq_u16(vld1q_u16(chunk.as_ptr()), wanted));
            }
            vaddlvq_u16(lanes)
        } as usize;
    }
    total
        + tail
            .iter()
            .map(|&unit| usize::from(unit == pin))
            .sum::<usize>()
}
