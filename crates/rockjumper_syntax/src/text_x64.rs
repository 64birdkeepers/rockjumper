// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Substring search on x86-64 with SSE2, using `pmovmskb` for the lane bits.

use core::arch::x86_64::{
    __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_cmpeq_epi16, _mm_loadu_si128, _mm_movemask_epi8,
    _mm_or_si128, _mm_set1_epi8, _mm_set1_epi16,
};

use super::text::{matches_at, matches_units_at};

/// A comparison's sixteen lanes as one bit each, bit `k` for lane `k`.
#[inline(always)]
fn byte_lanes(answer: __m128i) -> u32 {
    // SAFETY: SSE2 is part of every x86-64 target, and this reads a register only.
    (unsafe { _mm_movemask_epi8(answer) }) as u32
}

/// The same for eight sixteen-bit lanes, bit `2k` for lane `k`.
#[inline(always)]
fn unit_lanes(answer: __m128i) -> u32 {
    byte_lanes(answer) & 0x5555
}

/// Sixteen bytes from `at` on.
///
/// # Safety
/// `base + at` to `base + at + 16` is readable.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn bytes(base: *const u8, at: usize) -> __m128i {
    // SAFETY: the caller's. The load needs no alignment.
    unsafe { _mm_loadu_si128(base.add(at).cast()) }
}

/// Eight units from `at` on.
///
/// # Safety
/// `base + at` to `base + at + 8` is readable.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn units(base: *const u16, at: usize) -> __m128i {
    // SAFETY: the caller's. The load needs no alignment.
    unsafe { _mm_loadu_si128(base.add(at).cast()) }
}

/// Where `byte` first appears, sixty-four bytes a turn, one test for all four registers.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(super) fn find_byte(hay: &[u8], byte: u8) -> Option<usize> {
    let (base, len) = (hay.as_ptr(), hay.len());
    let mut at = 0;
    // SAFETY: SSE2 is part of every x86-64 target. Every load reads sixteen bytes starting at
    // `at + 16k` and ending at or before `len`, which each loop's condition ensures.
    unsafe {
        let wanted = _mm_set1_epi8(byte as i8);
        while at + 64 <= len {
            let lanes =
                [0, 16, 32, 48].map(|offset| _mm_cmpeq_epi8(bytes(base, at + offset), wanted));
            if byte_lanes(_mm_or_si128(
                _mm_or_si128(lanes[0], lanes[1]),
                _mm_or_si128(lanes[2], lanes[3]),
            )) != 0
            {
                for (k, answer) in lanes.into_iter().enumerate() {
                    let hits = byte_lanes(answer);
                    if hits != 0 {
                        return Some(at + 16 * k + hits.trailing_zeros() as usize);
                    }
                }
            }
            at += 64;
        }
        while at + 16 <= len {
            let hits = byte_lanes(_mm_cmpeq_epi8(bytes(base, at), wanted));
            if hits != 0 {
                return Some(at + hits.trailing_zeros() as usize);
            }
            at += 16;
        }
        // Fewer than sixteen left, so one more register ending at the last byte. Its lanes before
        // `at` were already checked.
        if at < len && len >= 16 {
            let from = len - 16;
            let hits = byte_lanes(_mm_cmpeq_epi8(bytes(base, from), wanted)) & (!0 << (at - from));
            return (hits != 0).then(|| from + hits.trailing_zeros() as usize);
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
        let wanted = _mm_set1_epi16(unit as i16);
        while at + 32 <= len {
            let lanes =
                [0, 8, 16, 24].map(|offset| _mm_cmpeq_epi16(units(base, at + offset), wanted));
            if unit_lanes(_mm_or_si128(
                _mm_or_si128(lanes[0], lanes[1]),
                _mm_or_si128(lanes[2], lanes[3]),
            )) != 0
            {
                for (k, answer) in lanes.into_iter().enumerate() {
                    let hits = unit_lanes(answer);
                    if hits != 0 {
                        return Some(at + 8 * k + (hits.trailing_zeros() / 2) as usize);
                    }
                }
            }
            at += 32;
        }
        while at + 8 <= len {
            let hits = unit_lanes(_mm_cmpeq_epi16(units(base, at), wanted));
            if hits != 0 {
                return Some(at + (hits.trailing_zeros() / 2) as usize);
            }
            at += 8;
        }
        if at < len && len >= 8 {
            let from = len - 8;
            let hits =
                unit_lanes(_mm_cmpeq_epi16(units(base, from), wanted)) & (!0 << (2 * (at - from)));
            return (hits != 0).then(|| from + (hits.trailing_zeros() / 2) as usize);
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
    // SAFETY: SSE2 is part of every x86-64 target. `both(start)` reads sixteen bytes at `start`
    // and at `start + reach`, and is asked only where `start + 16 <= starts`, so the last byte
    // read is before `starts + reach == len`.
    unsafe {
        let (first, last) = (_mm_set1_epi8(pin[0] as i8), _mm_set1_epi8(pin[reach] as i8));
        let both = |start: usize| {
            _mm_and_si128(
                _mm_cmpeq_epi8(bytes(base, start), first),
                _mm_cmpeq_epi8(bytes(base, start + reach), last),
            )
        };
        while at + 32 <= starts {
            let (low, high) = (both(at), both(at + 16));
            if byte_lanes(_mm_or_si128(low, high)) != 0 {
                for (half, answer) in [low, high].into_iter().enumerate() {
                    let mut lanes = byte_lanes(answer);
                    while lanes != 0 {
                        let start = at + 16 * half + lanes.trailing_zeros() as usize;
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
            let mut lanes = byte_lanes(both(from)) & (!0 << (at - from));
            while lanes != 0 {
                let start = from + lanes.trailing_zeros() as usize;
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
        let (first, last) = (
            _mm_set1_epi16(pin[0] as i16),
            _mm_set1_epi16(pin[reach] as i16),
        );
        let both = |start: usize| {
            _mm_and_si128(
                _mm_cmpeq_epi16(units(base, start), first),
                _mm_cmpeq_epi16(units(base, start + reach), last),
            )
        };
        while at + 16 <= starts {
            let (low, high) = (both(at), both(at + 8));
            if unit_lanes(_mm_or_si128(low, high)) != 0 {
                for (half, answer) in [low, high].into_iter().enumerate() {
                    let mut lanes = unit_lanes(answer);
                    while lanes != 0 {
                        let start = at + 8 * half + (lanes.trailing_zeros() / 2) as usize;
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
            let mut lanes = unit_lanes(both(from)) & (!0 << (2 * (at - from)));
            while lanes != 0 {
                let start = from + (lanes.trailing_zeros() / 2) as usize;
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
