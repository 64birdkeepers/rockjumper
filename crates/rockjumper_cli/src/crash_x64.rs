// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Registers in a crash report on x86-64.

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
            "  rip 0x{:x}, rsp 0x{:x}, rbp 0x{:x}",
            state.__rip, state.__rsp, state.__rbp
        );
        eprintln!(
            "  rax {:x} rbx {:x} rcx {:x} rdx {:x} rsi {:x} rdi {:x}\n  r8 {:x} r9 {:x} r10 {:x} r11 {:x} r12 {:x} r13 {:x} r14 {:x} r15 {:x}",
            state.__rax,
            state.__rbx,
            state.__rcx,
            state.__rdx,
            state.__rsi,
            state.__rdi,
            state.__r8,
            state.__r9,
            state.__r10,
            state.__r11,
            state.__r12,
            state.__r13,
            state.__r14,
            state.__r15,
        );
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the caller's, a context whose machine state the kernel filled in.
        let held = unsafe { &(*context).uc_mcontext.gregs };
        let at = |register: libc::c_int| held[register as usize] as u64;
        eprintln!(
            "  rip 0x{:x}, rsp 0x{:x}, rbp 0x{:x}",
            at(libc::REG_RIP),
            at(libc::REG_RSP),
            at(libc::REG_RBP)
        );
        eprintln!(
            "  rax {:x} rbx {:x} rcx {:x} rdx {:x} rsi {:x} rdi {:x}\n  r8 {:x} r9 {:x} r10 {:x} r11 {:x} r12 {:x} r13 {:x} r14 {:x} r15 {:x}",
            at(libc::REG_RAX),
            at(libc::REG_RBX),
            at(libc::REG_RCX),
            at(libc::REG_RDX),
            at(libc::REG_RSI),
            at(libc::REG_RDI),
            at(libc::REG_R8),
            at(libc::REG_R9),
            at(libc::REG_R10),
            at(libc::REG_R11),
            at(libc::REG_R12),
            at(libc::REG_R13),
            at(libc::REG_R14),
            at(libc::REG_R15),
        );
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = context;
}

/// Prints the registers of an exception's context.
#[cfg(windows)]
pub(super) fn windows_registers(context: &CONTEXT) {
    eprintln!(
        "  rip 0x{:x}, rsp 0x{:x}, rbp 0x{:x}",
        context.Rip, context.Rsp, context.Rbp
    );
    eprintln!(
        "  rax {:x} rbx {:x} rcx {:x} rdx {:x} rsi {:x} rdi {:x}\n  r8 {:x} r9 {:x} r10 {:x} r11 {:x} r12 {:x} r13 {:x} r14 {:x} r15 {:x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15,
    );
}
