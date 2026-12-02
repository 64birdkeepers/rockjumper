// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the WebAssembly tier's code generator asks of a machine.
//!
//! [`emit`] decides where values live and asks a [`Machine`] for instructions. Each
//! operation is phrased so the destination may be either source, an immediate is offered only where
//! it fits, and a float comparison is a question with a machine-specific answer.
//!
//! [`emit`]: super::emit

pub(super) use crate::heap::shared::Rmw;

/// An integer comparison's outcome, as a branch or a `cset` takes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Cond {
    Eq,
    Ne,
    /// Signed.
    Lt,
    Le,
    Gt,
    Ge,
    /// Unsigned.
    Lo,
    Ls,
    Hi,
    Hs,
}

impl Cond {
    pub(super) fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Lo => Self::Hs,
            Self::Hs => Self::Lo,
            Self::Ls => Self::Hi,
            Self::Hi => Self::Ls,
        }
    }
}

/// A floating-point comparison, in wasm's terms, `Ne` is true for a NaN, the others false.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FCond {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

/// How a float is rounded to an integer value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Round {
    Nearest,
    Down,
    Up,
    Zero,
}

pub(super) use rockjumper_jit::vector::{VBin, VUn};

/// A machine, as the generator sees it, its registers and instructions.
///
/// Arithmetic takes its destination first, either source allowed as it. `wide` means 64-bit,
/// `single` `f32`. A 32-bit answer zeroes its register's upper half.
pub(super) trait Machine {
    type Reg: Copy + Eq + std::fmt::Debug + 'static;
    type FReg: Copy + Eq + std::fmt::Debug + 'static;
    type Label: Copy + Eq + std::fmt::Debug + 'static;

    /// The context, the memory's base and length, and a shim's status register, all callee-saved.
    const CTX: Self::Reg;
    const MEM: Self::Reg;
    const LEN: Self::Reg;
    const KEEP: Self::Reg;
    /// Where the next reference goes on a body's reference stack, in its own frame.
    ///
    /// Callee-saved, and no local's home in a body with references.
    const RREF: Self::Reg;
    /// The registers caching the reference stack's top (`emit`'s `refs`), unused between calls.
    ///
    /// None on a machine where every such register has a use.
    const REF_CACHE: &'static [Self::Reg];
    /// Scratch, never a home. `T3` and `FT2` are free outside a call's argument set-up.
    const T0: Self::Reg;
    const T1: Self::Reg;
    const T2: Self::Reg;
    const T3: Self::Reg;
    const FT0: Self::FReg;
    const FT1: Self::FReg;
    const FT2: Self::FReg;
    const SP: Self::Reg;
    /// A C call's argument and return registers, a shim's, and where the context arrives.
    const SHIM_ARGS: &'static [Self::Reg];
    const RET: Self::Reg;
    /// The homes of operand-stack positions, by depth, and of locals, by use.
    const STACK_REGS: &'static [Self::Reg];
    const STACK_FREGS: &'static [Self::FReg];
    const LOCAL_REGS: &'static [Self::Reg];
    const LOCAL_FREGS: &'static [Self::FReg];
    /// Where parameters and results go, integers, then floats and vectors.
    const ARG_REGS: &'static [Self::Reg];
    const ARG_FREGS: &'static [Self::FReg];
    /// Whether the machine's vector unit is driven by this backend yet.
    const VECTORS: bool;
    /// Vector registers a vector instruction freely writes besides the shared ones below.
    ///
    /// Never a local's home, since x86-64's two-operand sequences want three no operand is.
    const VECTOR_SCRATCH: [Self::FReg; 3];

    fn callee_saved(reg: Self::Reg) -> bool;
    fn callee_saved_f(reg: Self::FReg) -> bool;

    fn new() -> Self;

    // labels and the code

    fn label(&mut self) -> Self::Label;
    fn bind(&mut self, label: Self::Label);
    /// The current position, in bytes.
    fn here(&self) -> usize;
    /// Where `label` was bound, in bytes, once it has been.
    fn offset_of(&self, label: Self::Label) -> Option<usize>;
    fn finish(self) -> Option<Vec<u8>>;
    /// Every branch reaching the body's whole length, where conditional branches would not.
    fn long_branches(&mut self);
    /// Sixteen bytes of data at a label, for a vector constant.
    fn data128(&mut self, label: Self::Label, bits: u128);
    /// One entry of a jump table, the distance from `base` to `target`.
    fn table_word(&mut self, target: Self::Label, base: Self::Label);

    /// How much of a body's frame is on the stack before its first instruction.
    ///
    /// The return address on x64, nothing on arm64, where it arrives in the link register.
    const ENTERED_WITH: u32;

    /// Opens a frame of `bytes`, keeping the return address and frame pointer in it.
    ///
    /// The stack pointer then addresses the frame's bottom.
    fn prologue(&mut self, bytes: u32);
    /// Closes it and returns.
    fn epilogue(&mut self, bytes: u32);
    /// The way in's smaller frame, room for `bytes` past a saved frame record and `CTX`.
    fn way_in_prologue(&mut self, bytes: u32);
    fn way_in_epilogue(&mut self, bytes: u32);
    /// `reg = sp`, and `reg = sp + offset`.
    fn sp_into(&mut self, reg: Self::Reg);
    fn sp_offset_into(&mut self, reg: Self::Reg, offset: u32);

    fn b(&mut self, label: Self::Label);
    fn b_cond(&mut self, cond: Cond, label: Self::Label);
    fn cbz(&mut self, reg: Self::Reg, label: Self::Label);
    fn cbz_w(&mut self, reg: Self::Reg, label: Self::Label);
    fn cbnz_w(&mut self, reg: Self::Reg, label: Self::Label);
    fn call_label(&mut self, label: Self::Label);
    fn call_reg(&mut self, reg: Self::Reg);
    fn call_address(&mut self, address: usize);
    /// `reg = ` the address `label` is at.
    fn address_of(&mut self, reg: Self::Reg, label: Self::Label);
    /// Stores the frame pointer, the body's frame record, at `base + offset`.
    fn store_frame_pointer(&mut self, base: Self::Reg, offset: i32);
    /// Jumps through a table of words at `table`, by the clamped 32-bit `index`.
    ///
    /// May use `T1` and `T2`.
    fn jump_table(&mut self, index: Self::Reg, table: Self::Label);

    // moves, loads and stores

    fn mov(&mut self, rd: Self::Reg, rn: Self::Reg);
    /// The low word, zero-extended.
    fn mov_w(&mut self, rd: Self::Reg, rn: Self::Reg);
    /// `rd = base + (low word of handle << shift)`, a handle made an address. `rd` is not `base`.
    fn add_handle(&mut self, rd: Self::Reg, base: Self::Reg, handle: Self::Reg, shift: u32);
    fn zero(&mut self, rd: Self::Reg);
    fn load32(&mut self, rd: Self::Reg, value: u32);
    fn load64(&mut self, rd: Self::Reg, value: u64);
    fn ldr(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldr_w(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrb(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrsb_w(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrsb(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrh(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrsh_w(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrsh(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn ldrsw(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn str(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    /// Two registers to two adjacent words at `offset`, by a pair store where one reaches.
    fn str_pair(&mut self, first: Self::Reg, second: Self::Reg, base: Self::Reg, offset: i32) {
        self.str(first, base, offset);
        self.str(second, base, offset + 8);
    }
    /// The same, loaded.
    fn ldr_pair(&mut self, first: Self::Reg, second: Self::Reg, base: Self::Reg, offset: i32) {
        self.ldr(first, base, offset);
        self.ldr(second, base, offset + 8);
    }
    fn str_w(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn strb(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    fn strh(&mut self, rt: Self::Reg, base: Self::Reg, offset: i32);
    /// A zero word to memory.
    fn str_zero(&mut self, base: Self::Reg, offset: i32);
    fn ldr_s(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn ldr_d(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn ldr_q(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn str_s(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn str_d(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn str_q(&mut self, rt: Self::FReg, base: Self::Reg, offset: i32);
    fn ldr_q_literal(&mut self, rt: Self::FReg, label: Self::Label);
    fn fmov_s(&mut self, rd: Self::FReg, rn: Self::FReg);
    fn fmov_d(&mut self, rd: Self::FReg, rn: Self::FReg);
    /// The whole vector register.
    fn vmov(&mut self, rd: Self::FReg, rn: Self::FReg);
    fn vzero(&mut self, rd: Self::FReg);
    fn fmov_to_s(&mut self, rd: Self::FReg, rn: Self::Reg);
    fn fmov_to_d(&mut self, rd: Self::FReg, rn: Self::Reg);
    fn fmov_from_s(&mut self, rd: Self::Reg, rn: Self::FReg);
    fn fmov_from_d(&mut self, rd: Self::Reg, rn: Self::FReg);

    fn add(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn sub(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn mul(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn and(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn or(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn xor(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    /// The shifts by a register's count, masked to the width as wasm has it.
    fn shl(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn shr_s(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn shr_u(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn rotl(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    fn rotr(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg);
    /// Whether an immediate fits the add, sub and compare forms, or the logical ones.
    ///
    /// `bits` is the operand's width, a 32-bit value zero-extended.
    fn fits_arith_imm(wide: bool, imm: u64) -> bool;
    /// Whether an access of `size` bytes at `[base, #offset]` is one instruction with no other
    /// register.
    fn reaches(offset: i32, size: u32) -> bool;
    fn fits_logical_imm(wide: bool, bits: u64) -> bool;
    fn add_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, imm: u64);
    /// A 64-bit add that branches to `carry` where the sum wrapped.
    fn add_trap_carry(&mut self, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg, carry: Self::Label);
    fn sub_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, imm: u64);
    fn and_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, bits: u64);
    fn or_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, bits: u64);
    fn xor_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, bits: u64);
    fn shl_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, count: u32);
    fn shr_s_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, count: u32);
    fn shr_u_imm(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, count: u32);
    fn clz(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg);
    fn ctz(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg);
    /// May use `FT0` and `T1`.
    fn popcnt(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg);
    fn sxtb(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg);
    fn sxth(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg);
    fn sxtw(&mut self, rd: Self::Reg, rn: Self::Reg);
    /// The flags of `rn - rm`, for a `b_cond`, a `cset` or a `csel` right after.
    fn cmp(&mut self, wide: bool, rn: Self::Reg, rm: Self::Reg);
    fn cmp_imm(&mut self, wide: bool, rn: Self::Reg, imm: u64);
    fn cset(&mut self, rd: Self::Reg, cond: Cond);
    fn csel(&mut self, wide: bool, rd: Self::Reg, rn: Self::Reg, rm: Self::Reg, cond: Cond);
    /// A division or remainder, trapping to `zero` and, signed, to `overflow`.
    ///
    /// May use `T0` and `T3`. `rn` may be `T1` and `rm` may be `T2`.
    #[expect(
        clippy::too_many_arguments,
        reason = "an instruction's widths, signedness, registers and trap labels, as every machine takes them"
    )]
    fn divide(
        &mut self,
        wide: bool,
        signed: bool,
        remainder: bool,
        rd: Self::Reg,
        rn: Self::Reg,
        rm: Self::Reg,
        zero: Self::Label,
        overflow: Self::Label,
    );

    fn fadd(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn fsub(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn fmul(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn fdiv(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    /// `min` and `max` as wasm has them, a NaN wins, and `-0` is below `+0`. May use `FT2`.
    fn fmin(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn fmax(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn fsqrt(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg);
    fn fabs(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg);
    fn fneg(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg);
    fn fround(&mut self, single: bool, round: Round, rd: Self::FReg, rn: Self::FReg);
    fn fcvt_s_d(&mut self, rd: Self::FReg, rn: Self::FReg);
    fn fcvt_d_s(&mut self, rd: Self::FReg, rn: Self::FReg);
    /// `copysign`, the second's sign on the first's magnitude. May use `T1` and `T2`.
    fn copysign(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    /// An integer of the width `wide` says, signed or not, into a float. May use `T0` and `T2`.
    fn int_to_float(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Self::FReg,
        rn: Self::Reg,
    );
    /// A float into an integer, saturating, NaN becomes zero. May use `FT1`, `FT2`, `T1`, `T2`.
    fn float_to_int_sat(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Self::Reg,
        rn: Self::FReg,
    );
    /// The same, trapping to `invalid` on a NaN and to `overflow` out of range.
    ///
    /// May use `FT1`, `FT2`, `T1` and `T2`.
    #[expect(
        clippy::too_many_arguments,
        reason = "an instruction's widths, signedness, registers and trap labels, as every machine takes them"
    )]
    fn float_to_int_trapping(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Self::Reg,
        rn: Self::FReg,
        invalid: Self::Label,
        overflow: Self::Label,
    );
    /// A comparison's answer as 0 or 1. May use `T1`.
    fn fcmp_set(
        &mut self,
        single: bool,
        rd: Self::Reg,
        rn: Self::FReg,
        rm: Self::FReg,
        cond: FCond,
    );
    /// The flags for `b_fcond` with the same `cond`, possibly with swapped operands.
    ///
    /// Only moves may come between the two.
    fn fcmp(&mut self, single: bool, rn: Self::FReg, rm: Self::FReg, cond: FCond);
    /// A branch taken where the comparison `fcmp` set up holds, or fails with `negate`.
    fn b_fcond(&mut self, cond: FCond, negate: bool, label: Self::Label);
    /// `rd = cond ? rn : rm` on the flags an integer `cmp` just set.
    fn fcsel(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg, cond: Cond);
    /// The same for whole vectors.
    fn vcsel(&mut self, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg, cond: Cond);

    // Vectors, asked only where `VECTORS` is true, each free to use `FT1`, `FT2`, `T1` and `T2`.

    fn v_bin(&mut self, op: VBin, size: u32, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);
    fn v_un(&mut self, op: VUn, size: u32, rd: Self::FReg, rn: Self::FReg);
    /// A shift of every lane by the integer in `count`, masked to the lane width.
    fn v_shift(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: Self::FReg,
        rn: Self::FReg,
        count: Self::Reg,
    );
    /// The same by a count known at compile time, already modulo the lane's width.
    fn v_shift_by(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: Self::FReg,
        rn: Self::FReg,
        count: u32,
    );
    fn v_splat(&mut self, size: u32, rd: Self::FReg, rn: Self::Reg);
    fn v_splat_f(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg);
    fn v_extract(&mut self, size: u32, signed: bool, rd: Self::Reg, rn: Self::FReg, lane: u32);
    fn v_extract_f(&mut self, single: bool, rd: Self::FReg, rn: Self::FReg, lane: u32);
    fn v_replace(&mut self, size: u32, rd: Self::FReg, rn: Self::FReg, lane: u32, value: Self::Reg);
    fn v_replace_f(
        &mut self,
        single: bool,
        rd: Self::FReg,
        rn: Self::FReg,
        lane: u32,
        value: Self::FReg,
    );
    /// `i8x16.shuffle`, the thirty-two-way mask at `mask`.
    fn v_shuffle(&mut self, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg, mask: Self::Label);
    /// `bitselect`, `rn` where the mask is set, `rm` where clear.
    fn v_bitselect(&mut self, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg, mask: Self::FReg);
    fn v_any_true(&mut self, rd: Self::Reg, rn: Self::FReg);
    fn v_all_true(&mut self, size: u32, rd: Self::Reg, rn: Self::FReg);
    /// The sign bit of every lane, gathered. `powers` is a literal of the lane weights.
    fn v_bitmask(&mut self, size: u32, rd: Self::Reg, rn: Self::FReg, powers: Self::Label);
    /// `i64x2.mul`, which has no lane instruction on either machine.
    fn v_mul64(&mut self, rd: Self::FReg, rn: Self::FReg, rm: Self::FReg);

    // Atomics, sequentially consistent on `bytes` at the address in `T0`, checked in bounds and
    // aligned by the caller, answers zero-extended.

    /// A load into `rd`.
    fn atomic_load(&mut self, bytes: u32, rd: Self::Reg);
    /// A store of `T2`'s low `bytes`. `T2` is not kept.
    fn atomic_store(&mut self, bytes: u32);
    /// The memory changed by `op` with `T3` in one step, the old value in `T2`.
    ///
    /// May use `T1` and `RET`.
    fn atomic_rmw(&mut self, op: Rmw, bytes: u32);
    /// Stores `T3`'s low `bytes` where memory holds `T2`'s, its old value left in `T2`.
    ///
    /// May use `T1` and `RET`.
    fn atomic_cmpxchg(&mut self, bytes: u32);
    /// `atomic.fence`, no access moves across it.
    fn fence(&mut self);

    /// `T0:T1 = T0:T1 + T2:T3`, or `-` when `subtract`, over 64-bit halves, the low first.
    fn wide_add(&mut self, subtract: bool);
    /// `T0:T1 = T0 * T2`, the whole 128-bit product, signed or not, low half in `T0`.
    fn wide_mul(&mut self, signed: bool);
}
