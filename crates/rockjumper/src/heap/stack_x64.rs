// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machine stack's callee-saved registers on x86-64.

/// The callee-saved registers, holding compiled code's values across the Rust frames here.
///
/// System V's six, and on Windows also `rsi`, `rdi` and the low halves of `xmm6` to `xmm15`.
/// Until a frame saves them, where the stack scan finds them instead.
#[inline(always)]
pub(super) fn callee_saved() -> [u64; CALLEE_SAVED] {
    let mut saved = [0u64; CALLEE_SAVED];
    // SAFETY: stores the System V callee-saved registers into a local array of that many words.
    unsafe {
        std::arch::asm!(
            "mov [{0}], rbx",
            "mov [{0} + 8], rbp",
            "mov [{0} + 16], r12",
            "mov [{0} + 24], r13",
            "mov [{0} + 32], r14",
            "mov [{0} + 40], r15",
            in(reg) saved.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    #[cfg(windows)]
    // SAFETY: stores what Windows also keeps across a call into the twelve words after the System
    // V ones.
    unsafe {
        std::arch::asm!(
            "mov [{0} + 48], rsi",
            "mov [{0} + 56], rdi",
            "movq [{0} + 64], xmm6",
            "movq [{0} + 72], xmm7",
            "movq [{0} + 80], xmm8",
            "movq [{0} + 88], xmm9",
            "movq [{0} + 96], xmm10",
            "movq [{0} + 104], xmm11",
            "movq [{0} + 112], xmm12",
            "movq [{0} + 120], xmm13",
            "movq [{0} + 128], xmm14",
            "movq [{0} + 136], xmm15",
            in(reg) saved.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    saved
}

#[cfg(windows)]
const CALLEE_SAVED: usize = 18;
#[cfg(not(windows))]
const CALLEE_SAVED: usize = 6;

/// Calls `body(argument, bottom)` above every callee-saved register, stored from `bottom` up.
///
/// So the frames under it can be passed over whole ([`stack::in_precise_frame`]), and the scan
/// still reads what compiled code above left in those registers. System V's, not Windows'.
///
/// [`stack::in_precise_frame`]: super::stack::in_precise_frame
#[cfg(not(windows))]
#[unsafe(naked)]
pub(super) unsafe extern "C" fn precise_call(
    argument: *mut u8,
    body: unsafe extern "C" fn(*mut u8, usize),
) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "sub rsp, 8",
        "mov rax, rsi",
        "lea rsi, [rsp + 8]",
        "call rax",
        "add rsp, 8",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

/// The caller's frame's words, from its stack pointer to `bottom` ([`precise_call`]).
#[cfg(not(windows))]
#[inline(always)]
pub(crate) fn words_down_to(bottom: usize) -> Option<(usize, usize)> {
    let sp: usize;
    // SAFETY: reads the stack pointer.
    unsafe {
        std::arch::asm!("mov {0}, rsp", out(reg) sp, options(nomem, nostack, preserves_flags));
    };
    (sp < bottom).then_some((sp, bottom))
}
