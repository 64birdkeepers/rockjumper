// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Frame records on x86-64, `rbp` chaining them.

/// The frame pointer of the function this is inlined into, where the record chain begins.
///
/// The record is the caller's frame pointer, then the return address.
#[cfg(not(any(miri, windows)))]
#[inline(always)]
pub(super) fn frame_pointer() -> usize {
    let value: usize;
    // SAFETY: reads a register.
    unsafe {
        std::arch::asm!("mov {}, rbp", out(reg) value, options(nomem, nostack, preserves_flags));
    };
    value
}

/// The stack pointer of the function this is inlined into, the lowest record.
///
/// From here to the stack's base is the live stack, so a followed frame pointer is read only there.
#[cfg(not(miri))]
#[inline(always)]
pub(super) fn stack_pointer() -> usize {
    let value: usize;
    // SAFETY: reads a register.
    unsafe {
        std::arch::asm!("mov {}, rsp", out(reg) value, options(nomem, nostack, preserves_flags));
    };
    value
}

/// Where a sampled frame returns to while it has no frame record.
///
/// In an entry's first instructions ([`Compiled::framing`]) and at an epilogue's `ret`.
///
/// [`Compiled::framing`]: rockjumper_jit::backend::Compiled::framing
#[cfg(any(unix, windows))]
pub(super) fn unframed_return(
    raw: &crate::os::sampler::Raw<'_>,
    body: &crate::jit::Body,
) -> Option<usize> {
    let offset = (raw.pc - body.start) as u32;
    let framing = body
        .compiled
        .framing
        .iter()
        .find(|&&(from, to)| (from..to).contains(&offset));
    // SAFETY: an instruction of a compiled body that is there, readable as all its code is.
    let first = unsafe { (raw.pc as *const u8).read() };
    // `mov rbp, rsp`, the last of the record's two, `rbp` pushed, the address above it.
    if framing.is_some_and(|&(_, to)| offset + 3 == to) {
        return Some(raw.back[1]);
    }
    // Before it, or at `ret`, the address at the stack pointer.
    (framing.is_some() || first == 0xc3).then_some(raw.back[0])
}
