// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The floating-point control register `MXCSR` on x86-64.

/// `MXCSR`'s flush-to-zero and denormals-are-zero flags.
const FTZ_DAZ: u32 = 0x8040;

/// Whether this thread flushes denormals to zero.
#[must_use]
pub(crate) fn flushing_denormals() -> bool {
    #[expect(
        deprecated,
        reason = "the control register has no other way to be read"
    )]
    // SAFETY: reading the control register has no effect on anything else.
    let csr = unsafe { std::arch::x86_64::_mm_getcsr() };
    csr & FTZ_DAZ == FTZ_DAZ
}

/// Turns flushing denormals to zero on or off for this thread.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn flush_denormals(on: bool) {
    #[expect(
        deprecated,
        reason = "the control register has no other way to be written"
    )]
    // SAFETY: only the two flags differ from what the register held.
    unsafe {
        let csr = std::arch::x86_64::_mm_getcsr();
        std::arch::x86_64::_mm_setcsr(if on { csr | FTZ_DAZ } else { csr & !FTZ_DAZ });
    }
}
