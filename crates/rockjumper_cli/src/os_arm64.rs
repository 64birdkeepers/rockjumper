// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The floating-point control register `FPCR` on arm64.

/// Whether this thread flushes denormals to zero, `FPCR.FZ`.
#[must_use]
pub(crate) fn flushing_denormals() -> bool {
    let fpcr: u64;
    // SAFETY: reading the floating-point control register has no effect on anything else.
    unsafe { std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack)) };
    fpcr & (1 << 24) != 0
}

/// Turns flushing denormals to zero on or off for this thread.
pub(crate) fn flush_denormals(on: bool) {
    let fpcr: u64;
    // SAFETY: reading the floating-point control register has no effect on anything else.
    unsafe { std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack)) };
    let wanted = if on {
        fpcr | (1 << 24)
    } else {
        fpcr & !(1 << 24)
    };
    // SAFETY: only the flush-to-zero bit differs from what the register held.
    unsafe { std::arch::asm!("msr fpcr, {}", in(reg) wanted, options(nomem, nostack)) };
}
