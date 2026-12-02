// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The start scans on x86-64, by SSSE3's `pshufb`.

use super::start::{LEAD, Nibbles};

impl Nibbles {
    /// The first position from `at` every set admits, sixteen at a time.
    ///
    /// `Err` with where fewer than sixteen positions remain, for the caller to scan unit by unit.
    pub(crate) fn scan(&self, bytes: &[u8], at: usize) -> Result<usize, usize> {
        // As on arm64, for three sets and more.
        let at = match self.sets.len() {
            3 => self.scan_rough::<3>(bytes, at),
            4 => self.scan_rough::<4>(bytes, at),
            5 => self.scan_rough::<5>(bytes, at),
            6 => self.scan_rough::<6>(bytes, at),
            7 => self.scan_rough::<7>(bytes, at),
            8 => self.scan_rough::<8>(bytes, at),
            _ => Err(at),
        };
        at.or_else(|at| self.scan_listed(bytes, at))
    }

    /// [`Nibbles::scan`] by the rectangles first, as on arm64, `palignr` for `ext`.
    ///
    /// `Err` with where fewer than thirty-two bytes are left.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn scan_rough<const N: usize>(&self, bytes: &[u8], mut at: usize) -> Result<usize, usize> {
        use core::arch::x86_64::{
            _mm_alignr_epi8, _mm_and_si128, _mm_andnot_si128, _mm_cmpeq_epi8, _mm_cmpgt_epi8,
            _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_setzero_si128,
            _mm_shuffle_epi8, _mm_srli_epi16,
        };
        if at + 32 > bytes.len() {
            return Err(at);
        }
        // SAFETY: SSSE3 is part of every x86_64 target this builds for. Each load reads sixteen
        // bytes of a table, or of `bytes` at `at` or `at + 16` with `at + 32 <= bytes.len()`, and
        // `admitted` reads the sets' offsets past `at`, fewer than sixteen.
        unsafe {
            let nibble = _mm_set1_epi8(0x0f);
            let (low, high) = (
                _mm_loadu_si128(self.rough.0.as_ptr().cast()),
                _mm_loadu_si128(self.rough.1.as_ptr().cast()),
            );
            let beyond = _mm_set1_epi8(self.rough.2 as i8);
            let answer = |chunk| {
                let ascii = _mm_and_si128(
                    _mm_shuffle_epi8(low, _mm_and_si128(chunk, nibble)),
                    _mm_shuffle_epi8(high, _mm_and_si128(_mm_srli_epi16::<4>(chunk), nibble)),
                );
                _mm_or_si128(
                    ascii,
                    _mm_and_si128(_mm_cmpgt_epi8(_mm_setzero_si128(), chunk), beyond),
                )
            };
            let mut here = answer(_mm_loadu_si128(bytes.as_ptr().add(at).cast()));
            while at + 32 <= bytes.len() {
                let next = answer(_mm_loadu_si128(bytes.as_ptr().add(at + 16).cast()));
                let mut missed = _mm_andnot_si128(here, _mm_set1_epi8(1));
                macro_rules! offset {
                    ($k:literal) => {
                        if N > $k {
                            missed = _mm_or_si128(
                                missed,
                                _mm_andnot_si128(
                                    _mm_alignr_epi8::<$k>(next, here),
                                    _mm_set1_epi8(1 << $k),
                                ),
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
                if _mm_movemask_epi8(_mm_cmpeq_epi8(missed, _mm_setzero_si128())) != 0 {
                    let admitted = self
                        .admitted(|offset| _mm_loadu_si128(bytes.as_ptr().add(at + offset).cast()));
                    if admitted != 0 {
                        return Ok(at + admitted.trailing_zeros() as usize);
                    }
                }
                here = next;
                at += 16;
            }
        }
        Err(at)
    }

    /// [`Nibbles::scan`] for any number of sets, a set at a time.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn scan_listed(&self, bytes: &[u8], mut at: usize) -> Result<usize, usize> {
        let reach = self.sets.len() - 1;
        while at + 16 + reach <= bytes.len() {
            // SAFETY: SSSE3 is part of every x86_64 target this builds for (macOS's baseline is
            // `core2`). Each load reads sixteen bytes of a table or of `bytes` at `at + offset`,
            // and `at + reach + 16 <= bytes.len()`.
            let admitted = unsafe {
                self.admitted(|offset| {
                    core::arch::x86_64::_mm_loadu_si128(bytes.as_ptr().add(at + offset).cast())
                })
            };
            if admitted != 0 {
                return Ok(at + admitted.trailing_zeros() as usize);
            }
            at += 16;
        }
        Err(at)
    }

    /// The lanes of sixteen positions every set admits, a bit each.
    ///
    /// # Safety
    /// `chunk` must be safe to call for every offset of [`Nibbles::sets`].
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn admitted(&self, chunk: impl Fn(usize) -> core::arch::x86_64::__m128i) -> u32 {
        use core::arch::x86_64::{
            _mm_and_si128, _mm_andnot_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8,
            _mm_set1_epi8, _mm_setzero_si128, _mm_shuffle_epi8, _mm_srli_epi16,
        };
        // SAFETY: as the caller's. The tables are sixteen bytes each.
        unsafe {
            let nibble = _mm_set1_epi8(0x0f);
            let mut all = _mm_set1_epi8(-1);
            for (offset, (low, high)) in self.sets.iter().enumerate() {
                if offset == LEAD && _mm_movemask_epi8(all) == 0 {
                    break;
                }
                let chunk = chunk(offset);
                let lows = _mm_shuffle_epi8(
                    _mm_loadu_si128(low.as_ptr().cast()),
                    _mm_and_si128(chunk, nibble),
                );
                let highs = _mm_shuffle_epi8(
                    _mm_loadu_si128(high.as_ptr().cast()),
                    _mm_and_si128(_mm_srli_epi16::<4>(chunk), nibble),
                );
                all = _mm_andnot_si128(
                    _mm_cmpeq_epi8(_mm_and_si128(lows, highs), _mm_setzero_si128()),
                    all,
                );
            }
            _mm_movemask_epi8(all) as u32
        }
    }

    /// [`Nibbles::scan`] over a wide subject, each unit first held to 255 (`pminuw`).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn scan_wide(&self, units: &[u16], mut at: usize) -> Result<usize, usize> {
        use core::arch::x86_64::{
            _mm_loadu_si128, _mm_min_epu16, _mm_packus_epi16, _mm_set1_epi16,
        };
        let reach = self.sets.len() - 1;
        while at + 16 + reach <= units.len() {
            // SAFETY: SSE4.1 is part of every x86_64 target this builds for. Each load reads eight
            // units of `units` at `at + offset` and eight more after them, and
            // `at + reach + 16 <= units.len()`.
            let admitted = unsafe {
                self.admitted(|offset| {
                    let start = units.as_ptr().add(at + offset);
                    let byte = _mm_set1_epi16(0xff);
                    _mm_packus_epi16(
                        _mm_min_epu16(_mm_loadu_si128(start.cast()), byte),
                        _mm_min_epu16(_mm_loadu_si128(start.add(8).cast()), byte),
                    )
                })
            };
            if admitted != 0 {
                return Ok(at + admitted.trailing_zeros() as usize);
            }
            at += 16;
        }
        Err(at)
    }
}
