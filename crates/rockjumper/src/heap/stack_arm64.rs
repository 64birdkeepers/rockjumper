// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machine stack's frame records and callee-saved registers on arm64.

/// The caller's frame's own words, from its stack pointer to its saved registers.
///
/// For [`stack::scan`] to pass over, the prologue's 144 saved bytes under the frame record.
///
/// [`stack::scan`]: super::stack::scan
#[inline(always)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "`None` on every other machine, whose layout is not known"
)]
pub(crate) fn own_words() -> Option<(usize, usize)> {
    let (sp, fp): (usize, usize);
    // SAFETY: reads two registers.
    unsafe {
        std::arch::asm!("mov {0}, sp", "mov {1}, x29", out(reg) sp, out(reg) fp, options(nomem, nostack, preserves_flags));
    };
    Some((sp, fp - 144))
}

/// The return address into the function whose frame holds `address`, and that frame's record.
///
/// For [`switches::stack_roots`], read up the record chain. Just under the record lie its
/// callers' saved registers ([`own_words`]), below them its own slots.
///
/// [`switches::stack_roots`]: crate::switches::stack_roots
#[inline(never)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn owner_of(address: usize, top: usize) -> Option<(usize, usize)> {
    let mut fp: usize;
    // SAFETY: reads the frame pointer.
    unsafe {
        std::arch::asm!("mov {0}, x29", out(reg) fp, options(nomem, nostack, preserves_flags));
    };
    let mut owner = None;
    while fp != 0 && fp < address && fp < top {
        // SAFETY: a frame record of this thread's live stack, below `top`, as the chain from
        // here leads to it, the caller's frame pointer, then the return address into the
        // caller.
        let (next, back) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        owner = Some((back, next));
        if next <= fp {
            return None;
        }
        fp = next;
    }
    owner
}

/// The callee-saved registers, holding compiled code's values across the Rust frames here.
///
/// `x19` to `x28`, and the low halves of `d8` to `d15`, the callee-saved part. Until a frame
/// saves them, where the stack scan finds them instead.
#[inline(always)]
pub(super) fn callee_saved() -> [u64; 18] {
    let mut saved = [0u64; 18];
    // SAFETY: stores the eighteen registers into a local array of exactly that many words.
    unsafe {
        std::arch::asm!(
            "stp x19, x20, [{0}, #0]",
            "stp x21, x22, [{0}, #16]",
            "stp x23, x24, [{0}, #32]",
            "stp x25, x26, [{0}, #48]",
            "stp x27, x28, [{0}, #64]",
            "stp d8, d9, [{0}, #80]",
            "stp d10, d11, [{0}, #96]",
            "stp d12, d13, [{0}, #112]",
            "stp d14, d15, [{0}, #128]",
            in(reg) saved.as_mut_ptr(),
            options(nostack, preserves_flags),
        );
    }
    saved
}

/// Calls `body(argument, bottom)` above every callee-saved register, stored from `bottom` up.
///
/// So the frames under it can be passed over whole ([`stack::in_precise_frame`]), and the scan
/// still reads what compiled code above left in those registers.
///
/// [`stack::in_precise_frame`]: super::stack::in_precise_frame
#[unsafe(naked)]
pub(super) unsafe extern "C" fn precise_call(
    argument: *mut u8,
    body: unsafe extern "C" fn(*mut u8, usize),
) {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-160]!",
        "mov x29, sp",
        "stp x19, x20, [sp, #16]",
        "stp x21, x22, [sp, #32]",
        "stp x23, x24, [sp, #48]",
        "stp x25, x26, [sp, #64]",
        "stp x27, x28, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "mov x2, x1",
        "add x1, sp, #16",
        "blr x2",
        "ldp x29, x30, [sp], #160",
        "ret",
    );
}

/// The caller's frame's words, from its stack pointer to `bottom` ([`precise_call`]).
#[inline(always)]
pub(crate) fn words_down_to(bottom: usize) -> Option<(usize, usize)> {
    let sp: usize;
    // SAFETY: reads the stack pointer.
    unsafe {
        std::arch::asm!("mov {0}, sp", out(reg) sp, options(nomem, nostack, preserves_flags));
    };
    (sp < bottom).then_some((sp, bottom))
}
