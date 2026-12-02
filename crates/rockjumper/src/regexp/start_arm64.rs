// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The start scans on arm64, by NEON's `tbl`.

use super::start::{LEAD, Nibbles};

impl Nibbles {
    /// The first position from `at` every set admits, sixteen at a time.
    ///
    /// `Err` with where fewer than sixteen positions remain, for the caller to scan unit by unit.
    pub(crate) fn scan(&self, bytes: &[u8], at: usize) -> Result<usize, usize> {
        // A body for each number of sets, whose tables stay in registers, loaded from the list for
        // every sixteen positions, they were a third of the loop's instructions.
        match self.sets.len() {
            1 => self.scan_held::<1>(bytes, at),
            2 => self.scan_held::<2>(bytes, at),
            3 => self.scan_held::<3>(bytes, at),
            4 => self.scan_held::<4>(bytes, at),
            5 => self.scan_held::<5>(bytes, at),
            6 => self.scan_held::<6>(bytes, at),
            7 => self.scan_held::<7>(bytes, at),
            8 => self.scan_held::<8>(bytes, at),
            _ => self.scan_listed(bytes, at),
        }
    }

    /// [`Nibbles::scan`] for `N` sets, their tables loaded once.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn scan_held<const N: usize>(&self, bytes: &[u8], mut at: usize) -> Result<usize, usize> {
        use core::arch::aarch64::{
            uint8x16_t, vandq_u8, vbicq_u8, vceqzq_u8, vcltzq_s8, vdupq_n_u8, vextq_u8,
            vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8, vqtbl1q_u8, vreinterpret_u64_u8,
            vreinterpretq_s8_u8, vreinterpretq_u16_u8, vshrn_n_u16, vshrq_n_u8, vtstq_u8,
        };
        // SAFETY: NEON is part of every aarch64 target. The tables are sixteen bytes each, and
        // `self.sets` has `N` of them (the caller matched its length).
        let tables: [(uint8x16_t, uint8x16_t); N] = core::array::from_fn(|k| unsafe {
            (
                vld1q_u8(self.sets[k].0.as_ptr()),
                vld1q_u8(self.sets[k].1.as_ptr()),
            )
        });
        // SAFETY: as above.
        let exact = |at: usize| unsafe {
            let nibble = vdupq_n_u8(0x0f);
            let mut all = vdupq_n_u8(0xff);
            for (offset, &(low, high)) in tables.iter().enumerate() {
                let chunk = vld1q_u8(bytes.as_ptr().add(at + offset));
                all = vandq_u8(
                    all,
                    vtstq_u8(
                        vqtbl1q_u8(low, vandq_u8(chunk, nibble)),
                        vqtbl1q_u8(high, vshrq_n_u8::<4>(chunk)),
                    ),
                );
            }
            vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                all,
            ))))
        };
        // The rectangles first, sixteen positions a turn, each offset from its shifted answer bit.
        if N >= 3 && at + 32 <= bytes.len() {
            // SAFETY: as above. Each load reads sixteen bytes of a table, or of `bytes` at `at` or
            // `at + 16` with `at + 32 <= bytes.len()`, and `exact` reads the sets' offsets past
            // `at`, fewer than sixteen.
            unsafe {
                let nibble = vdupq_n_u8(0x0f);
                let (low, high) = (
                    vld1q_u8(self.rough.0.as_ptr()),
                    vld1q_u8(self.rough.1.as_ptr()),
                );
                let beyond = vdupq_n_u8(self.rough.2);
                let answer = |chunk| {
                    let ascii = vandq_u8(
                        vqtbl1q_u8(low, vandq_u8(chunk, nibble)),
                        vqtbl1q_u8(high, vshrq_n_u8::<4>(chunk)),
                    );
                    vorrq_u8(
                        ascii,
                        vandq_u8(vcltzq_s8(vreinterpretq_s8_u8(chunk)), beyond),
                    )
                };
                let mut here = answer(vld1q_u8(bytes.as_ptr().add(at)));
                while at + 32 <= bytes.len() {
                    let next = answer(vld1q_u8(bytes.as_ptr().add(at + 16)));
                    let mut missed = vbicq_u8(vdupq_n_u8(1), here);
                    macro_rules! offset {
                        ($k:literal) => {
                            if N > $k {
                                missed = vorrq_u8(
                                    missed,
                                    vbicq_u8(vdupq_n_u8(1 << $k), vextq_u8::<$k>(here, next)),
                                );
                            }
                        };
                    }
                    offset!(1);
                    offset!(2);
                    offset!(3);
                    offset!(4);
                    offset!(5);
                    offset!(6);
                    offset!(7);
                    let rough = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                        vreinterpretq_u16_u8(vceqzq_u8(missed)),
                    )));
                    if rough != 0 {
                        let admitted = exact(at);
                        if admitted != 0 {
                            return Ok(at + (admitted.trailing_zeros() / 4) as usize);
                        }
                    }
                    here = next;
                    at += 16;
                }
            }
        }
        while at + 16 + N - 1 <= bytes.len() {
            // SAFETY: as above. Each load reads sixteen bytes of `bytes` at `at + offset`, and
            // `at + N - 1 + 16 <= bytes.len()`.
            let admitted = unsafe {
                let nibble = vdupq_n_u8(0x0f);
                let mut all = vdupq_n_u8(0xff);
                for (offset, &(low, high)) in tables.iter().enumerate() {
                    if offset == LEAD && vmaxvq_u8(all) == 0 {
                        break;
                    }
                    let chunk = vld1q_u8(bytes.as_ptr().add(at + offset));
                    let lows = vqtbl1q_u8(low, vandq_u8(chunk, nibble));
                    let highs = vqtbl1q_u8(high, vshrq_n_u8::<4>(chunk));
                    all = vandq_u8(all, vtstq_u8(lows, highs));
                }
                vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                    all,
                ))))
            };
            if admitted != 0 {
                return Ok(at + (admitted.trailing_zeros() / 4) as usize);
            }
            at += 16;
        }
        Err(at)
    }

    /// [`Nibbles::scan`] for any number of sets, their tables read from the list.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn scan_listed(&self, bytes: &[u8], mut at: usize) -> Result<usize, usize> {
        use core::arch::aarch64::{
            vandq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vqtbl1q_u8,
            vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16, vshrq_n_u8, vtstq_u8,
        };
        let reach = self.sets.len() - 1;
        while at + 16 + reach <= bytes.len() {
            // SAFETY: NEON is part of every aarch64 target. Each load reads sixteen bytes of a
            // table or of `bytes` at `at + offset`, and `at + reach + 16 <= bytes.len()`.
            let admitted = unsafe {
                let mut all = vdupq_n_u8(0xff);
                for (offset, (low, high)) in self.sets.iter().enumerate() {
                    if offset == LEAD && vmaxvq_u8(all) == 0 {
                        break;
                    }
                    let chunk = vld1q_u8(bytes.as_ptr().add(at + offset));
                    let lows =
                        vqtbl1q_u8(vld1q_u8(low.as_ptr()), vandq_u8(chunk, vdupq_n_u8(0x0f)));
                    let highs = vqtbl1q_u8(vld1q_u8(high.as_ptr()), vshrq_n_u8::<4>(chunk));
                    all = vandq_u8(all, vtstq_u8(lows, highs));
                }
                // Four bits a lane, so that the first admitted lane is a count of trailing zeros.
                vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                    all,
                ))))
            };
            if admitted != 0 {
                return Ok(at + (admitted.trailing_zeros() / 4) as usize);
            }
            at += 16;
        }
        Err(at)
    }

    /// [`Nibbles::scan`] over a wide subject, sixteen units narrowed to bytes, saturating at 255.
    ///
    /// Narrowing loses nothing, the tables answering 255 as every unit from 128 up.
    #[cfg(not(miri))]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn scan_wide(&self, units: &[u16], mut at: usize) -> Result<usize, usize> {
        use core::arch::aarch64::{
            vandq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vld1q_u16, vmaxvq_u8, vqmovn_high_u16,
            vqmovn_u16, vqtbl1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
            vshrq_n_u8, vtstq_u8,
        };
        let reach = self.sets.len() - 1;
        while at + 16 + reach <= units.len() {
            // SAFETY: NEON is part of every aarch64 target. Each load reads sixteen bytes of a
            // table, or eight units of `units` at `at + offset` and eight more after them, and
            // `at + reach + 16 <= units.len()`.
            let admitted = unsafe {
                let mut all = vdupq_n_u8(0xff);
                for (offset, (low, high)) in self.sets.iter().enumerate() {
                    if offset == LEAD && vmaxvq_u8(all) == 0 {
                        break;
                    }
                    let start = units.as_ptr().add(at + offset);
                    let chunk =
                        vqmovn_high_u16(vqmovn_u16(vld1q_u16(start)), vld1q_u16(start.add(8)));
                    let lows =
                        vqtbl1q_u8(vld1q_u8(low.as_ptr()), vandq_u8(chunk, vdupq_n_u8(0x0f)));
                    let highs = vqtbl1q_u8(vld1q_u8(high.as_ptr()), vshrq_n_u8::<4>(chunk));
                    all = vandq_u8(all, vtstq_u8(lows, highs));
                }
                vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                    all,
                ))))
            };
            if admitted != 0 {
                return Ok(at + (admitted.trailing_zeros() / 4) as usize);
            }
            at += 16;
        }
        Err(at)
    }
}
