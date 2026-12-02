// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Registers in a crash report on arm64.

#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;

/// Prints the registers of a signal's `ucontext_t`.
///
/// # Safety
/// `context` is the non-null context the kernel passed to a `SA_SIGINFO` handler.
#[cfg(unix)]
#[cfg_attr(
    target_os = "macos",
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
pub(super) unsafe fn unix_registers(context: *const libc::ucontext_t) {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the caller's, a context whose machine state the kernel filled in.
        let state = unsafe { (*(*context).uc_mcontext).__ss };
        eprintln!(
            "  pc 0x{:x}, lr 0x{:x}, sp 0x{:x}, fp 0x{:x}",
            state.__pc, state.__lr, state.__sp, state.__fp
        );
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the caller's, a context whose machine state the kernel filled in.
        let state = unsafe { &(*context).uc_mcontext };
        eprintln!(
            "  pc 0x{:x}, lr 0x{:x}, sp 0x{:x}, fp 0x{:x}",
            state.pc, state.regs[30], state.sp, state.regs[29]
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = context;
}

/// Prints the registers of an exception's context.
#[cfg(windows)]
pub(super) fn windows_registers(context: &CONTEXT) {
    // SAFETY: the union's named registers and its array are the same thirty-one words.
    unsafe {
        let named = context.Anonymous.Anonymous;
        eprintln!(
            "  pc 0x{:x}, lr 0x{:x}, sp 0x{:x}, fp 0x{:x}",
            context.Pc, named.Lr, context.Sp, named.Fp
        );
    }
}
