// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The deopt thunk on arm64.

use super::convention::Convention;
use super::thunks::REGISTER_WORDS;
use crate::abi::World;

/// Makes the deopt thunk, which every exit of every body goes to.
///
/// Entered with the body's frame standing and `T1` naming the exit, it saves every register, has
/// the engine finish in the interpreter, and returns to the body's caller.
pub(crate) fn deopt(target: usize) -> Option<Vec<u8>> {
    use crate::native::machine::{FReg, Machine, Reg};
    use crate::native::machine_arm64::Arm64;
    let mut asm = Arm64::new();
    let words = REGISTER_WORDS as u32 * 8;
    asm.sub_sp(words);
    for reg in 0..31 {
        asm.str(Reg(reg), Arm64::SP, i32::from(reg) * 8);
    }
    for reg in 0..32 {
        asm.str_d(FReg(reg), Arm64::SP, 256 + i32::from(reg) * 8);
    }
    asm.ldr(
        Arm64::ARG[0],
        <Arm64 as Convention>::JS_WORLD,
        World::ENGINE,
    );
    asm.mov_from_sp(Arm64::ARG[1]);
    asm.mov(Arm64::ARG[2], Arm64::FP);
    asm.mov(Arm64::ARG[3], Reg(30));
    asm.mov(Arm64::ARG[4], Arm64::T1);
    asm.load64(Arm64::T0, target as u64);
    asm.blr(Arm64::T0);
    for reg in 19..=28 {
        asm.ldr(Reg(reg), Arm64::SP, i32::from(reg) * 8);
    }
    for reg in 8..=15 {
        asm.ldr_d(FReg(reg), Arm64::SP, 256 + i32::from(reg) * 8);
    }
    // The body's frame, popped, its record names its caller's frame and return.
    asm.pop_frame_record();
    asm.ret();
    asm.finish()
}
