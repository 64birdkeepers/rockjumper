// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The deopt thunk on x86-64.

use super::convention::Convention;
use super::thunks::REGISTER_WORDS;
use crate::abi::World;

/// Makes the deopt thunk, which every exit of every body goes to.
///
/// The protocol of arm64's, with the return address on the stack.
pub(crate) fn deopt(target: usize) -> Option<Vec<u8>> {
    use crate::native::machine::{FReg, Machine, Reg};
    use crate::native::machine_x64::X64;
    let mut asm = X64::new();
    let words = REGISTER_WORDS as u32 * 8 + 8;
    asm.sub_sp(words);
    for reg in (0..16).filter(|&reg| Reg(reg) != X64::SP) {
        asm.str(Reg(reg), X64::SP, i32::from(reg) * 8);
    }
    for reg in 0..16 {
        asm.str_d(FReg(reg), X64::SP, 256 + i32::from(reg) * 8);
    }
    // Every argument register is in the buffer now. `T1`, the exit, is read before its own is
    // written.
    asm.mov(X64::ARG[4], X64::T1);
    asm.ldr(X64::ARG[3], X64::SP, words as i32);
    asm.mov(X64::ARG[2], X64::FP);
    asm.mov_from_sp(X64::ARG[1]);
    asm.ldr(X64::ARG[0], <X64 as Convention>::JS_WORLD, World::ENGINE);
    asm.load64(X64::T0, target as u64);
    asm.blr(X64::T0);
    // System V's callee-saved registers but the frame pointer, which the record below restores.
    for reg in [3u8, 12, 13, 14, 15] {
        asm.ldr(Reg(reg), X64::SP, i32::from(reg) * 8);
    }
    asm.pop_frame_record();
    asm.ret();
    asm.finish()
}
