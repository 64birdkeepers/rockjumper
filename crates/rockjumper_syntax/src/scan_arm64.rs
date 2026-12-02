// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lexer's bulk scans on arm64, with NEON.
//!
//! The intrinsics are `#[target_feature(enable = "neon")]` functions, so calling one is `unsafe`.
//! Every block below rests on NEON being present, which it is on every arm64 target, and its one
//! load reads the sixteen bytes its reference names.

use core::arch::aarch64::{
    uint8x16_t, vceqq_u8, vcgeq_u8, vcltq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmvnq_u8,
    vorrq_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16, vsubq_u8,
};

/// The index of the first byte whose lane is set, or sixteen.
///
/// `shrn` keeps four bits of each lane in one word, and the trailing zeros count to the first.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn first(mask: uint8x16_t) -> usize {
    // SAFETY: NEON, as the module says.
    let packed = unsafe {
        vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
            mask,
        ))))
    };
    if packed == 0 {
        16
    } else {
        (packed.trailing_zeros() >> 2) as usize
    }
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn ident_run(chunk: &[u8; 16]) -> usize {
    // SAFETY: NEON, and a load of the sixteen bytes `chunk` names.
    let rest = unsafe {
        let v = vld1q_u8(chunk.as_ptr());
        // A letter of either case is `(b | 0x20) - 'a' < 26`, a digit `b - '0' < 10`.
        let lower = vorrq_u8(v, vdupq_n_u8(0x20));
        let letter = vcltq_u8(vsubq_u8(lower, vdupq_n_u8(b'a')), vdupq_n_u8(26));
        let digit = vcltq_u8(vsubq_u8(v, vdupq_n_u8(b'0')), vdupq_n_u8(10));
        let marks = vorrq_u8(vceqq_u8(v, vdupq_n_u8(b'_')), vceqq_u8(v, vdupq_n_u8(b'$')));
        vmvnq_u8(vorrq_u8(vorrq_u8(letter, digit), marks))
    };
    first(rest)
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn blank_run(chunk: &[u8; 16]) -> usize {
    // SAFETY: NEON, and a load of the sixteen bytes `chunk` names.
    let rest = unsafe {
        let v = vld1q_u8(chunk.as_ptr());
        vmvnq_u8(vorrq_u8(
            vceqq_u8(v, vdupq_n_u8(b' ')),
            vceqq_u8(v, vdupq_n_u8(b'\t')),
        ))
    };
    first(rest)
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn until3(chunk: &[u8; 16], a: u8, b: u8, c: u8) -> usize {
    // SAFETY: NEON, and a load of the sixteen bytes `chunk` names.
    let hit = unsafe {
        let v = vld1q_u8(chunk.as_ptr());
        vorrq_u8(
            vorrq_u8(vceqq_u8(v, vdupq_n_u8(a)), vceqq_u8(v, vdupq_n_u8(b))),
            vceqq_u8(v, vdupq_n_u8(c)),
        )
    };
    first(hit)
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn until4(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
    // SAFETY: NEON, and a load of the sixteen bytes `chunk` names.
    let hit = unsafe {
        let v = vld1q_u8(chunk.as_ptr());
        let one = vorrq_u8(vceqq_u8(v, vdupq_n_u8(a)), vceqq_u8(v, vdupq_n_u8(b)));
        let two = vorrq_u8(vceqq_u8(v, vdupq_n_u8(c)), vceqq_u8(v, vdupq_n_u8(d)));
        vorrq_u8(one, two)
    };
    first(hit)
}

#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn until3_or_wide(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
    // SAFETY: NEON, and a load of the sixteen bytes `chunk` names.
    let hit = unsafe {
        let v = vld1q_u8(chunk.as_ptr());
        let one = vorrq_u8(vceqq_u8(v, vdupq_n_u8(a)), vceqq_u8(v, vdupq_n_u8(b)));
        let two = vorrq_u8(vceqq_u8(v, vdupq_n_u8(c)), vceqq_u8(v, vdupq_n_u8(d)));
        vorrq_u8(vorrq_u8(one, two), vcgeq_u8(v, vdupq_n_u8(0x80)))
    };
    first(hit)
}
