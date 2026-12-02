// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Substring search on arm64 with NEON, two or four registers at a time.
//!
//! Candidates are filtered by the first and last unit, so a common first unit costs no more.

use core::arch::aarch64::{
    uint8x16_t, uint16x8_t, vandq_u8, vandq_u16, vceqq_u8, vceqq_u16, vdupq_n_u8, vdupq_n_u16,
    vget_lane_u64, vld1q_u8, vld1q_u16, vorrq_u8, vorrq_u16, vreinterpret_u64_u8,
    vreinterpretq_u16_u8, vshrn_n_u16,
};

use super::text::{matches_at, matches_units_at};

/// A comparison's sixteen lanes as one bit each, bit `4k + 3` for lane `k`.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn byte_lanes(answer: uint8x16_t) -> u64 {
    // SAFETY: NEON is part of every aarch64 target, and this reads registers only.
    let packed = unsafe {
        vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
            answer,
        ))))
    };
    packed & 0x8888_8888_8888_8888
}

/// The same for eight sixteen-bit lanes, bit `8k + 7` for lane `k`.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn unit_lanes(answer: uint16x8_t) -> u64 {
    // SAFETY: as for `byte_lanes`.
    let packed = unsafe { vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(answer))) };
    packed & 0x8080_8080_8080_8080
}

/// Where `byte` first appears, sixty-four bytes a turn, one test for all four registers.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn find_byte(hay: &[u8], byte: u8) -> Option<usize> {
    let (base, len) = (hay.as_ptr(), hay.len());
    let mut at = 0;
    // SAFETY: NEON is part of every aarch64 target. Every load reads sixteen bytes starting at
    // `at + 16k` and ending at or before `len`, which each loop's condition ensures.
    unsafe {
        let wanted = vdupq_n_u8(byte);
        while at + 64 <= len {
            let lanes =
                [0, 16, 32, 48].map(|offset| vceqq_u8(vld1q_u8(base.add(at + offset)), wanted));
            if byte_lanes(vorrq_u8(
                vorrq_u8(lanes[0], lanes[1]),
                vorrq_u8(lanes[2], lanes[3]),
            )) != 0
            {
                for (k, answer) in lanes.into_iter().enumerate() {
                    let hits = byte_lanes(answer);
                    if hits != 0 {
                        return Some(at + 16 * k + (hits.trailing_zeros() / 4) as usize);
                    }
                }
            }
            at += 64;
        }
        while at + 16 <= len {
            let hits = byte_lanes(vceqq_u8(vld1q_u8(base.add(at)), wanted));
            if hits != 0 {
                return Some(at + (hits.trailing_zeros() / 4) as usize);
            }
            at += 16;
        }
        // Fewer than sixteen left, so one more register ending at the last byte. Its lanes before
        // `at` were already checked.
        if at < len && len >= 16 {
            let from = len - 16;
            let hits =
                byte_lanes(vceqq_u8(vld1q_u8(base.add(from)), wanted)) & (!0 << (4 * (at - from)));
            return (hits != 0).then(|| from + (hits.trailing_zeros() / 4) as usize);
        }
    }
    hay[at..]
        .iter()
        .position(|&unit| unit == byte)
        .map(|offset| at + offset)
}

/// The same over sixteen-bit units, thirty-two a turn.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn find_unit(hay: &[u16], unit: u16) -> Option<usize> {
    let (base, len) = (hay.as_ptr(), hay.len());
    let mut at = 0;
    // SAFETY: as in `find_byte`, eight units a load.
    unsafe {
        let wanted = vdupq_n_u16(unit);
        while at + 32 <= len {
            let lanes =
                [0, 8, 16, 24].map(|offset| vceqq_u16(vld1q_u16(base.add(at + offset)), wanted));
            if unit_lanes(vorrq_u16(
                vorrq_u16(lanes[0], lanes[1]),
                vorrq_u16(lanes[2], lanes[3]),
            )) != 0
            {
                for (k, answer) in lanes.into_iter().enumerate() {
                    let hits = unit_lanes(answer);
                    if hits != 0 {
                        return Some(at + 8 * k + (hits.trailing_zeros() / 8) as usize);
                    }
                }
            }
            at += 32;
        }
        while at + 8 <= len {
            let hits = unit_lanes(vceqq_u16(vld1q_u16(base.add(at)), wanted));
            if hits != 0 {
                return Some(at + (hits.trailing_zeros() / 8) as usize);
            }
            at += 8;
        }
        if at < len && len >= 8 {
            let from = len - 8;
            let hits = unit_lanes(vceqq_u16(vld1q_u16(base.add(from)), wanted))
                & (!0 << (8 * (at - from)));
            return (hits != 0).then(|| from + (hits.trailing_zeros() / 8) as usize);
        }
    }
    hay[at..]
        .iter()
        .position(|&held| held == unit)
        .map(|offset| at + offset)
}

/// Where `pin` first appears, by its first and last bytes, thirty-two starts a turn.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn find_bytes(hay: &[u8], pin: &[u8]) -> Option<usize> {
    let (len, needle_len) = (hay.len(), pin.len());
    if needle_len > len {
        return None;
    }
    if needle_len == 1 {
        return find_byte(hay, pin[0]);
    }
    let base = hay.as_ptr();
    // The number of starts. Loads of sixteen at `at` and at `at + needle_len - 1` stay inside `hay`
    // while `at + 16 <= starts`.
    let starts = len - needle_len + 1;
    let reach = needle_len - 1;
    let mut at = 0;
    // SAFETY: NEON is part of every aarch64 target. `both(start)` reads sixteen bytes at
    // `start` and at `start + reach`, and is asked only where `start + 16 <= starts`, so the
    // last byte read is before `starts + reach == len`.
    unsafe {
        let (first, last) = (vdupq_n_u8(pin[0]), vdupq_n_u8(pin[reach]));
        let both = |start: usize| {
            let head = vceqq_u8(vld1q_u8(base.add(start)), first);
            vandq_u8(head, vceqq_u8(vld1q_u8(base.add(start + reach)), last))
        };
        while at + 32 <= starts {
            let (low, high) = (both(at), both(at + 16));
            if byte_lanes(vorrq_u8(low, high)) != 0 {
                for (half, answer) in [low, high].into_iter().enumerate() {
                    let mut lanes = byte_lanes(answer);
                    while lanes != 0 {
                        let start = at + 16 * half + (lanes.trailing_zeros() / 4) as usize;
                        // Two bytes are both ends, already compared.
                        if reach == 1 || matches_at(hay, start, pin) {
                            return Some(start);
                        }
                        lanes &= lanes - 1;
                    }
                }
            }
            at += 32;
        }
        // Sixteen starts a turn, then one more register ending at the last start for the rest. Its
        // lanes before `at` were already checked.
        while at < starts && starts >= 16 {
            let from = at.min(starts - 16);
            let mut lanes = byte_lanes(both(from)) & (!0 << (4 * (at - from)));
            while lanes != 0 {
                let start = from + (lanes.trailing_zeros() / 4) as usize;
                if reach == 1 || matches_at(hay, start, pin) {
                    return Some(start);
                }
                lanes &= lanes - 1;
            }
            at = from + 16;
        }
    }
    (at..starts).find(|&start| hay[start] == pin[0] && matches_at(hay, start, pin))
}

/// The same over sixteen-bit units, sixteen starts a turn.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn find_units(hay: &[u16], pin: &[u16]) -> Option<usize> {
    let (len, needle_len) = (hay.len(), pin.len());
    if needle_len > len {
        return None;
    }
    if needle_len == 1 {
        return find_unit(hay, pin[0]);
    }
    let base = hay.as_ptr();
    let starts = len - needle_len + 1;
    let reach = needle_len - 1;
    let mut at = 0;
    // SAFETY: as in `find_bytes`, eight units a load, asked only where `start + 8 <= starts`.
    unsafe {
        let (first, last) = (vdupq_n_u16(pin[0]), vdupq_n_u16(pin[reach]));
        let both = |start: usize| {
            let head = vceqq_u16(vld1q_u16(base.add(start)), first);
            vandq_u16(head, vceqq_u16(vld1q_u16(base.add(start + reach)), last))
        };
        while at + 16 <= starts {
            let (low, high) = (both(at), both(at + 8));
            if unit_lanes(vorrq_u16(low, high)) != 0 {
                for (half, answer) in [low, high].into_iter().enumerate() {
                    let mut lanes = unit_lanes(answer);
                    while lanes != 0 {
                        let start = at + 8 * half + (lanes.trailing_zeros() / 8) as usize;
                        if matches_units_at(hay, start, pin) {
                            return Some(start);
                        }
                        lanes &= lanes - 1;
                    }
                }
            }
            at += 16;
        }
        while at < starts && starts >= 8 {
            let from = at.min(starts - 8);
            let mut lanes = unit_lanes(both(from)) & (!0 << (8 * (at - from)));
            while lanes != 0 {
                let start = from + (lanes.trailing_zeros() / 8) as usize;
                if matches_units_at(hay, start, pin) {
                    return Some(start);
                }
                lanes &= lanes - 1;
            }
            at = from + 8;
        }
    }
    (at..starts).find(|&start| hay[start] == pin[0] && matches_units_at(hay, start, pin))
}
