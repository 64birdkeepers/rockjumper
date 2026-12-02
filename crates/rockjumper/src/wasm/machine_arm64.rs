// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! arm64 as a [`Machine`], over the jit crate's assembler.
//!
//! With the few sequences the trait asks for that the instruction set has no single instruction
//! for.

use rockjumper_jit::arm64::{self, Assembler, FReg, Label, Reg, SP as ASM_SP, ZR};

use super::machine::{Cond, FCond, Machine, Rmw, Round, VBin, VUn};

const FP: Reg = Reg(29);
const LR: Reg = Reg(30);

pub(super) struct Arm64 {
    asm: Assembler,
}

fn arm_cond(cond: Cond) -> arm64::Cond {
    match cond {
        Cond::Eq => arm64::Cond::Eq,
        Cond::Ne => arm64::Cond::Ne,
        Cond::Lt => arm64::Cond::Lt,
        Cond::Le => arm64::Cond::Le,
        Cond::Gt => arm64::Cond::Gt,
        Cond::Ge => arm64::Cond::Ge,
        Cond::Lo => arm64::Cond::Lo,
        Cond::Ls => arm64::Cond::Ls,
        Cond::Hi => arm64::Cond::Hi,
        Cond::Hs => arm64::Cond::Hs,
    }
}

/// The flags `fcmp` leaves for each comparison, false for a NaN except `ne`.
fn fcond(cond: FCond) -> arm64::Cond {
    match cond {
        FCond::Eq => arm64::Cond::Eq,
        FCond::Ne => arm64::Cond::Ne,
        FCond::Lt => arm64::Cond::Mi,
        FCond::Gt => arm64::Cond::Gt,
        FCond::Le => arm64::Cond::Ls,
        FCond::Ge => arm64::Cond::Ge,
    }
}

impl Arm64 {
    /// The return address in a prologue or at `ret`, read from the sample's link register.
    #[cfg(any(unix, windows))]
    pub(super) fn unframed_return(pc: usize, offset: usize, back: [usize; 2]) -> Option<usize> {
        // SAFETY: an instruction of placed code, readable as all of it is.
        let word = unsafe { (pc as *const u32).read_unaligned() };
        (offset < 8 || word == 0xd65f_03c0).then_some(back[0])
    }

    /// The four bytes pointing the direct call at `site` to `target`, `None` out of reach.
    pub(super) fn direct_word(site: u64, target: u64) -> Option<u32> {
        arm64::bl_word(site, target)
    }

    fn compare(&mut self, single: bool, rn: FReg, rm: FReg) {
        if single {
            self.asm.fcmp_s(rn, rm);
        } else {
            self.asm.fcmp(rn, rm);
        }
    }

    /// `rd = base + offset` by immediates alone, which take no other register.
    fn address_into(&mut self, rd: Reg, base: Reg, offset: i32) {
        if offset >= 0 {
            self.asm.add_imm(rd, base, offset as u32);
        } else {
            self.asm.sub_imm(rd, base, offset.unsigned_abs());
        }
    }

    /// A load into `rt` at `[base, #offset]`, an access of `size` bytes, its address made in `rt`
    /// where the offset is past both immediates.
    ///
    /// The assembler would take `x17`, `x16` or `x8` for the offset, which are this machine's
    /// temporaries and may hold what the body still needs.
    fn load_at(
        &mut self,
        rt: Reg,
        base: Reg,
        offset: i32,
        size: i32,
        load: fn(&mut Assembler, Reg, Reg, i32),
    ) {
        if near(offset, size) {
            load(&mut self.asm, rt, base, offset);
        } else {
            self.address_into(rt, base, offset);
            load(&mut self.asm, rt, rt, 0);
        }
    }

    /// Any other access at `[base, #offset]` of `size` bytes, its address, where past both
    /// immediates, made in a register pushed below the stack and popped after, none of `busy`.
    fn access_at(
        &mut self,
        busy: Option<Reg>,
        base: Reg,
        offset: i32,
        size: i32,
        access: impl FnOnce(&mut Assembler, Reg, i32),
    ) {
        if near(offset, size) {
            access(&mut self.asm, base, offset);
            return;
        }
        let spare = [Reg(16), Reg(17), Reg(8)]
            .into_iter()
            .find(|&reg| reg != base && Some(reg) != busy)
            .expect("three candidates, two taken at most");
        self.asm.str_pre(spare, ASM_SP, -16);
        // The push moved the stack pointer down by as much.
        let offset = if base == ASM_SP { offset + 16 } else { offset };
        self.address_into(spare, base, offset);
        access(&mut self.asm, spare, 0);
        self.asm.ldr_post(spare, ASM_SP, 16);
    }
}

/// Whether `[xn, #offset]` of an access of `size` bytes is one instruction, by the scaled immediate
/// or the unscaled one.
fn near(offset: i32, size: i32) -> bool {
    (offset >= 0 && offset % size == 0 && offset / size < 4096) || (-256..256).contains(&offset)
}

impl Machine for Arm64 {
    type Reg = Reg;
    type FReg = FReg;
    type Label = Label;

    const CTX: Reg = Reg(19);
    const MEM: Reg = Reg(20);
    const LEN: Reg = Reg(21);
    const KEEP: Reg = Reg(22);
    const RREF: Reg = Reg(28);
    /// The argument registers but the last, which is `T3`, idle between calls.
    const REF_CACHE: &'static [Reg] = &[Reg(1), Reg(2), Reg(3), Reg(4), Reg(5), Reg(6)];
    const T0: Reg = Reg(8);
    const T1: Reg = Reg(16);
    const T2: Reg = Reg(17);
    const T3: Reg = Reg(7);
    const FT0: FReg = FReg(0);
    const FT1: FReg = FReg(1);
    const FT2: FReg = FReg(2);
    const SP: Reg = ASM_SP;
    /// The return address arrives in the link register, so no frame is on the stack.
    const ENTERED_WITH: u32 = 0;
    const SHIM_ARGS: &'static [Reg] = &[Reg(0), Reg(1), Reg(2), Reg(3), Reg(4), Reg(5)];
    const RET: Reg = Reg(0);
    const STACK_REGS: &'static [Reg] =
        &[Reg(9), Reg(10), Reg(11), Reg(12), Reg(13), Reg(14), Reg(15)];
    const STACK_FREGS: &'static [FReg] = &[
        FReg(16),
        FReg(17),
        FReg(18),
        FReg(19),
        FReg(20),
        FReg(21),
        FReg(22),
        FReg(23),
        FReg(24),
        FReg(25),
        FReg(26),
        FReg(27),
        FReg(28),
        FReg(29),
        FReg(30),
        FReg(31),
    ];
    const LOCAL_REGS: &'static [Reg] = &[
        Reg(22),
        Reg(23),
        Reg(24),
        Reg(25),
        Reg(26),
        Reg(27),
        Reg(28),
    ];
    const LOCAL_FREGS: &'static [FReg] = &[
        FReg(8),
        FReg(9),
        FReg(10),
        FReg(11),
        FReg(12),
        FReg(13),
        FReg(14),
        FReg(15),
    ];
    const ARG_REGS: &'static [Reg] = &[Reg(1), Reg(2), Reg(3), Reg(4), Reg(5), Reg(6), Reg(7)];
    const ARG_FREGS: &'static [FReg] = &[
        FReg(0),
        FReg(1),
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
    ];
    const VECTORS: bool = true;
    /// The temporaries already, arm64's instructions take three operands.
    const VECTOR_SCRATCH: [FReg; 3] = [Self::FT0, Self::FT1, Self::FT2];

    fn callee_saved(reg: Reg) -> bool {
        (19..=28).contains(&reg.0)
    }
    fn callee_saved_f(reg: FReg) -> bool {
        (8..=15).contains(&reg.0)
    }

    fn new() -> Self {
        Self {
            asm: Assembler::new(),
        }
    }

    fn label(&mut self) -> Label {
        self.asm.label()
    }
    fn bind(&mut self, label: Label) {
        self.asm.bind(label);
    }
    fn here(&self) -> usize {
        self.asm.here() as usize * 4
    }
    fn offset_of(&self, label: Label) -> Option<usize> {
        self.asm.bound_at(label).map(|at| at as usize * 4)
    }
    fn finish(self) -> Option<Vec<u8>> {
        self.asm.finish()
    }
    fn long_branches(&mut self) {
        self.asm.long_branches();
    }
    fn data128(&mut self, label: Label, bits: u128) {
        self.asm.data128(label, bits);
    }
    fn table_word(&mut self, target: Label, base: Label) {
        self.asm.table_word(target, base);
    }

    fn prologue(&mut self, bytes: u32) {
        // A page at a time, each touched, where the stack grows through a guard page (Windows).
        let mut left = bytes;
        if rockjumper_jit::memory::probes_stack() {
            let page = rockjumper_jit::memory::STACK_PAGE;
            while left >= page {
                self.asm.sub_sp(page);
                self.asm.str(ZR, ASM_SP, 0);
                left -= page;
            }
        }
        if left > 0 {
            self.asm.sub_sp(left);
        }
        // The frame record in one store where the pair reaches it.
        if bytes - 16 < 504 {
            self.asm.stp(FP, LR, ASM_SP, bytes as i32 - 16);
        } else {
            self.asm.str(FP, ASM_SP, bytes as i32 - 16);
            self.asm.str(LR, ASM_SP, bytes as i32 - 8);
        }
        if bytes - 16 < 4096 {
            self.asm.add_imm(FP, ASM_SP, bytes - 16);
        } else {
            self.asm.mov_sp(FP, ASM_SP);
            self.asm.add_offset(FP, FP, u64::from(bytes - 16), Self::T0);
        }
    }
    fn epilogue(&mut self, bytes: u32) {
        if bytes - 16 < 504 {
            self.asm.ldp(FP, LR, ASM_SP, bytes as i32 - 16);
        } else {
            self.asm.ldr(FP, ASM_SP, bytes as i32 - 16);
            self.asm.ldr(LR, ASM_SP, bytes as i32 - 8);
        }
        self.asm.add_sp(bytes);
        self.asm.ret();
    }
    fn way_in_prologue(&mut self, bytes: u32) {
        self.asm.push_frame();
        self.asm.mov_sp(FP, ASM_SP);
        self.asm.sub_sp(bytes + 16);
        self.asm.str(Self::CTX, ASM_SP, bytes as i32);
    }
    fn way_in_epilogue(&mut self, bytes: u32) {
        self.asm.ldr(Self::CTX, ASM_SP, bytes as i32);
        self.asm.add_sp(bytes + 16);
        self.asm.pop_frame();
        self.asm.ret();
    }
    fn sp_into(&mut self, reg: Reg) {
        self.asm.mov_sp(reg, ASM_SP);
    }
    fn sp_offset_into(&mut self, reg: Reg, offset: u32) {
        // By immediates alone, a caller may hold anything in the temporaries.
        self.asm.add_imm(reg, ASM_SP, offset);
    }

    fn b(&mut self, label: Label) {
        self.asm.b(label);
    }
    fn b_cond(&mut self, cond: Cond, label: Label) {
        self.asm.b_cond(arm_cond(cond), label);
    }
    fn cbz(&mut self, reg: Reg, label: Label) {
        self.asm.cbz(reg, label);
    }
    fn cbz_w(&mut self, reg: Reg, label: Label) {
        self.asm.cbz_w(reg, label);
    }
    fn cbnz_w(&mut self, reg: Reg, label: Label) {
        self.asm.cbnz_w(reg, label);
    }
    fn call_label(&mut self, label: Label) {
        self.asm.bl(label);
    }
    fn call_reg(&mut self, reg: Reg) {
        self.asm.blr(reg);
    }
    fn call_address(&mut self, address: usize) {
        self.asm.load64(Self::T1, address as u64);
        self.asm.blr(Self::T1);
    }
    fn address_of(&mut self, reg: Reg, label: Label) {
        self.asm.adr(reg, label);
    }
    fn store_frame_pointer(&mut self, base: Reg, offset: i32) {
        self.asm.str(FP, base, offset);
    }
    fn jump_table(&mut self, index: Reg, table: Label) {
        self.asm.adr(Self::T1, table);
        self.asm.ldrsw_indexed(Self::T2, Self::T1, index);
        self.asm.add(Self::T1, Self::T1, Self::T2);
        self.asm.br(Self::T1);
    }

    fn mov(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov(rd, rn);
    }
    fn mov_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov_w(rd, rn);
    }
    fn add_handle(&mut self, rd: Reg, base: Reg, handle: Reg, shift: u32) {
        self.asm.add_uxtw(rd, base, handle, shift);
    }
    fn zero(&mut self, rd: Reg) {
        self.asm.mov(rd, ZR);
    }
    fn load32(&mut self, rd: Reg, value: u32) {
        self.asm.load32(rd, value);
    }
    fn load64(&mut self, rd: Reg, value: u64) {
        self.asm.load64(rd, value);
    }
    fn ldr(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 8, Assembler::ldr);
    }
    fn ldr_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 4, Assembler::ldr_w);
    }
    fn ldrb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 1, Assembler::ldrb);
    }
    fn ldrsb_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 1, Assembler::ldrsb_w);
    }
    fn ldrsb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 1, Assembler::ldrsb);
    }
    fn ldrh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 2, Assembler::ldrh);
    }
    fn ldrsh_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 2, Assembler::ldrsh_w);
    }
    fn ldrsh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 2, Assembler::ldrsh);
    }
    fn ldrsw(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.load_at(rt, base, offset, 4, Assembler::ldrsw);
    }
    fn str(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access_at(Some(rt), base, offset, 8, |asm, base, offset| {
            asm.str(rt, base, offset);
        });
    }
    fn str_pair(&mut self, first: Reg, second: Reg, base: Reg, offset: i32) {
        if offset % 8 == 0 && (-512..504).contains(&offset) {
            self.asm.stp(first, second, base, offset);
        } else {
            self.asm.str(first, base, offset);
            self.asm.str(second, base, offset + 8);
        }
    }
    fn ldr_pair(&mut self, first: Reg, second: Reg, base: Reg, offset: i32) {
        // `ldp` of one register twice is unpredictable. The frame never asks for it.
        if offset % 8 == 0 && (-512..504).contains(&offset) && first != second {
            self.asm.ldp(first, second, base, offset);
        } else {
            self.asm.ldr(first, base, offset);
            self.asm.ldr(second, base, offset + 8);
        }
    }
    fn str_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access_at(Some(rt), base, offset, 4, |asm, base, offset| {
            asm.str_w(rt, base, offset);
        });
    }
    fn strb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access_at(Some(rt), base, offset, 1, |asm, base, offset| {
            asm.strb(rt, base, offset);
        });
    }
    fn strh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.access_at(Some(rt), base, offset, 2, |asm, base, offset| {
            asm.strh(rt, base, offset);
        });
    }
    fn str_zero(&mut self, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 8, |asm, base, offset| {
            asm.str(ZR, base, offset);
        });
    }
    fn ldr_s(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 4, |asm, base, offset| {
            asm.ldr_s(rt, base, offset);
        });
    }
    fn ldr_d(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 8, |asm, base, offset| {
            asm.ldr_d(rt, base, offset);
        });
    }
    fn ldr_q(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 16, |asm, base, offset| {
            asm.ldr_q(rt, base, offset);
        });
    }
    fn str_s(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 4, |asm, base, offset| {
            asm.str_s(rt, base, offset);
        });
    }
    fn str_d(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 8, |asm, base, offset| {
            asm.str_d(rt, base, offset);
        });
    }
    fn str_q(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.access_at(None, base, offset, 16, |asm, base, offset| {
            asm.str_q(rt, base, offset);
        });
    }
    fn ldr_q_literal(&mut self, rt: FReg, label: Label) {
        self.asm.ldr_q_literal(rt, label);
    }
    fn fmov_s(&mut self, rd: FReg, rn: FReg) {
        self.asm.fmov_s(rd, rn);
    }
    fn fmov_d(&mut self, rd: FReg, rn: FReg) {
        self.asm.fmov_d(rd, rn);
    }
    fn vmov(&mut self, rd: FReg, rn: FReg) {
        self.asm.vmov(rd, rn);
    }
    fn vzero(&mut self, rd: FReg) {
        self.asm.vzero(rd);
    }
    fn fmov_to_s(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_s(rd, rn);
    }
    fn fmov_to_d(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_d(rd, rn);
    }
    fn fmov_from_s(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_s(rd, rn);
    }
    fn fmov_from_d(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_d(rd, rn);
    }

    fn add(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.add(rd, rn, rm);
        } else {
            self.asm.add_w(rd, rn, rm);
        }
    }
    fn sub(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.sub(rd, rn, rm);
        } else {
            self.asm.sub_w(rd, rn, rm);
        }
    }
    fn mul(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.mul(rd, rn, rm);
        } else {
            self.asm.mul_w(rd, rn, rm);
        }
    }
    fn and(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.and(rd, rn, rm);
        } else {
            self.asm.and_w(rd, rn, rm);
        }
    }
    fn or(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.orr(rd, rn, rm);
        } else {
            self.asm.orr_w(rd, rn, rm);
        }
    }
    fn xor(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.eor(rd, rn, rm);
        } else {
            self.asm.eor_w(rd, rn, rm);
        }
    }
    fn shl(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.lsl(rd, rn, rm);
        } else {
            self.asm.lsl_w(rd, rn, rm);
        }
    }
    fn shr_s(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.asr(rd, rn, rm);
        } else {
            self.asm.asr_w(rd, rn, rm);
        }
    }
    fn shr_u(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.lsr(rd, rn, rm);
        } else {
            self.asm.lsr_w(rd, rn, rm);
        }
    }
    fn rotl(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.sub(Self::T0, ZR, rm);
            self.asm.ror(rd, rn, Self::T0);
        } else {
            self.asm.neg_w(Self::T0, rm);
            self.asm.ror_w(rd, rn, Self::T0);
        }
    }
    fn rotr(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        if wide {
            self.asm.ror(rd, rn, rm);
        } else {
            self.asm.ror_w(rd, rn, rm);
        }
    }
    fn fits_arith_imm(_: bool, imm: u64) -> bool {
        imm < 4096
    }
    fn reaches(offset: i32, size: u32) -> bool {
        near(offset, size as i32)
    }
    fn fits_logical_imm(wide: bool, bits: u64) -> bool {
        arm64::logical_immediate(bits, wide).is_some()
    }
    fn add_trap_carry(&mut self, rd: Reg, rn: Reg, rm: Reg, carry: Label) {
        self.asm.adds(rd, rn, rm);
        self.asm.b_cond(arm64::Cond::Hs, carry);
    }
    fn add_imm(&mut self, wide: bool, rd: Reg, rn: Reg, imm: u64) {
        if wide {
            self.asm.add_imm(rd, rn, imm as u32);
        } else {
            self.asm.add_imm_w(rd, rn, imm as u32);
        }
    }
    fn sub_imm(&mut self, wide: bool, rd: Reg, rn: Reg, imm: u64) {
        if wide {
            self.asm.sub_imm(rd, rn, imm as u32);
        } else {
            self.asm.sub_imm_w(rd, rn, imm as u32);
        }
    }
    fn and_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        if wide {
            self.asm.and_imm(rd, rn, bits);
        } else {
            self.asm.and_imm_w(rd, rn, bits as u32);
        }
    }
    fn or_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        if wide {
            self.asm.orr_imm(rd, rn, bits);
        } else {
            self.asm.orr_imm_w(rd, rn, bits as u32);
        }
    }
    fn xor_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        if wide {
            self.asm.eor_imm(rd, rn, bits);
        } else {
            self.asm.eor_imm_w(rd, rn, bits as u32);
        }
    }
    fn shl_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        if wide {
            self.asm.lsl_imm(rd, rn, count & 63);
        } else {
            self.asm.lsl_imm_w(rd, rn, count & 31);
        }
    }
    fn shr_s_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        if wide {
            self.asm.asr_imm(rd, rn, count & 63);
        } else {
            self.asm.asr_imm_w(rd, rn, count & 31);
        }
    }
    fn shr_u_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        if wide {
            self.asm.lsr_imm(rd, rn, count & 63);
        } else {
            self.asm.lsr_imm_w(rd, rn, count & 31);
        }
    }
    fn clz(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if wide {
            self.asm.clz(rd, rn);
        } else {
            self.asm.clz_w(rd, rn);
        }
    }
    // One instruction each where the processor has `FEAT_CSSC` (`rockjumper_jit::features`).
    fn ctz(&mut self, wide: bool, rd: Reg, rn: Reg) {
        match (rockjumper_jit::features::features().cssc, wide) {
            (true, true) => self.asm.ctz(rd, rn),
            (true, false) => self.asm.ctz_w(rd, rn),
            (false, true) => {
                self.asm.rbit(rd, rn);
                self.asm.clz(rd, rd);
            }
            (false, false) => {
                self.asm.rbit_w(rd, rn);
                self.asm.clz_w(rd, rd);
            }
        }
    }
    fn popcnt(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rockjumper_jit::features::features().cssc {
            if wide {
                self.asm.cnt_gp(rd, rn);
            } else {
                self.asm.cnt_gp_w(rd, rn);
            }
            return;
        }
        self.asm.fmov_to_d(Self::FT0, rn);
        self.asm.cnt_8b(Self::FT0, Self::FT0);
        self.asm.addv_8b(Self::FT0, Self::FT0);
        self.asm.fmov_from_s(rd, Self::FT0);
    }
    fn sxtb(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if wide {
            self.asm.sxtb(rd, rn);
        } else {
            self.asm.sxtb_w(rd, rn);
        }
    }
    fn sxth(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if wide {
            self.asm.sxth(rd, rn);
        } else {
            self.asm.sxth_w(rd, rn);
        }
    }
    fn sxtw(&mut self, rd: Reg, rn: Reg) {
        self.asm.sxtw(rd, rn);
    }
    fn cmp(&mut self, wide: bool, rn: Reg, rm: Reg) {
        if wide {
            self.asm.cmp(rn, rm);
        } else {
            self.asm.cmp_w(rn, rm);
        }
    }
    fn cmp_imm(&mut self, wide: bool, rn: Reg, imm: u64) {
        if wide {
            self.asm.cmp_imm(rn, imm as u32);
        } else {
            self.asm.cmp_imm_w(rn, imm as u32);
        }
    }
    fn cset(&mut self, rd: Reg, cond: Cond) {
        self.asm.cset_w(rd, arm_cond(cond));
    }
    fn csel(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        if wide {
            self.asm.csel(rd, rn, rm, arm_cond(cond));
        } else {
            self.asm.csel_w(rd, rn, rm, arm_cond(cond));
        }
    }
    fn divide(
        &mut self,
        wide: bool,
        signed: bool,
        remainder: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        zero: Label,
        overflow: Label,
    ) {
        if wide {
            self.asm.cbz(rm, zero);
        } else {
            self.asm.cbz_w(rm, zero);
        }
        if signed && !remainder {
            // The one pair that has no answer, the most negative value divided by minus one.
            let fine = self.asm.label();
            if wide {
                self.asm.cmn(rm, 1);
            } else {
                self.asm.cmn_w(rm, 1);
            }
            self.asm.b_cond(arm64::Cond::Ne, fine);
            // `T0`, not `T1`, a constant dividend was read into `T1` and is `rn` itself.
            if wide {
                self.asm.load64(Self::T0, 1 << 63);
                self.asm.cmp(rn, Self::T0);
            } else {
                self.asm.load32(Self::T0, 1 << 31);
                self.asm.cmp_w(rn, Self::T0);
            }
            self.asm.b_cond(arm64::Cond::Eq, overflow);
            self.asm.bind(fine);
        }
        match (wide, signed, remainder) {
            (true, true, false) => self.asm.sdiv(rd, rn, rm),
            (true, false, false) => self.asm.udiv(rd, rn, rm),
            (false, true, false) => self.asm.sdiv_w(rd, rn, rm),
            (false, false, false) => self.asm.udiv_w(rd, rn, rm),
            (true, true, true) => {
                self.asm.sdiv(Self::T0, rn, rm);
                self.asm.msub(rd, Self::T0, rm, rn);
            }
            (true, false, true) => {
                self.asm.udiv(Self::T0, rn, rm);
                self.asm.msub(rd, Self::T0, rm, rn);
            }
            (false, true, true) => {
                self.asm.sdiv_w(Self::T0, rn, rm);
                self.asm.msub_w(rd, Self::T0, rm, rn);
            }
            (false, false, true) => {
                self.asm.udiv_w(Self::T0, rn, rm);
                self.asm.msub_w(rd, Self::T0, rm, rn);
            }
        }
    }

    fn fadd(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fadd_s(rd, rn, rm);
        } else {
            self.asm.fadd(rd, rn, rm);
        }
    }
    fn fsub(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fsub_s(rd, rn, rm);
        } else {
            self.asm.fsub(rd, rn, rm);
        }
    }
    fn fmul(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fmul_s(rd, rn, rm);
        } else {
            self.asm.fmul(rd, rn, rm);
        }
    }
    fn fdiv(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fdiv_s(rd, rn, rm);
        } else {
            self.asm.fdiv(rd, rn, rm);
        }
    }
    fn fmin(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fmin_s(rd, rn, rm);
        } else {
            self.asm.fmin(rd, rn, rm);
        }
    }
    fn fmax(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        if single {
            self.asm.fmax_s(rd, rn, rm);
        } else {
            self.asm.fmax(rd, rn, rm);
        }
    }
    fn fsqrt(&mut self, single: bool, rd: FReg, rn: FReg) {
        if single {
            self.asm.fsqrt_s(rd, rn);
        } else {
            self.asm.fsqrt(rd, rn);
        }
    }
    fn fabs(&mut self, single: bool, rd: FReg, rn: FReg) {
        if single {
            self.asm.fabs_s(rd, rn);
        } else {
            self.asm.fabs(rd, rn);
        }
    }
    fn fneg(&mut self, single: bool, rd: FReg, rn: FReg) {
        if single {
            self.asm.fneg_s(rd, rn);
        } else {
            self.asm.fneg(rd, rn);
        }
    }
    fn fround(&mut self, single: bool, round: Round, rd: FReg, rn: FReg) {
        match (single, round) {
            (true, Round::Nearest) => self.asm.frintn_s(rd, rn),
            (true, Round::Down) => self.asm.frintm_s(rd, rn),
            (true, Round::Up) => self.asm.frintp_s(rd, rn),
            (true, Round::Zero) => self.asm.frintz_s(rd, rn),
            (false, Round::Nearest) => self.asm.frintn(rd, rn),
            (false, Round::Down) => self.asm.frintm(rd, rn),
            (false, Round::Up) => self.asm.frintp(rd, rn),
            (false, Round::Zero) => self.asm.frintz(rd, rn),
        }
    }
    fn fcvt_s_d(&mut self, rd: FReg, rn: FReg) {
        self.asm.fcvt_s_d(rd, rn);
    }
    fn fcvt_d_s(&mut self, rd: FReg, rn: FReg) {
        self.asm.fcvt_d_s(rd, rn);
    }
    fn copysign(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg) {
        let sign = if single { 0x8000_0000u64 } else { 1u64 << 63 };
        if single {
            self.asm.fmov_from_s(Self::T1, rn);
        } else {
            self.asm.fmov_from_d(Self::T1, rn);
        }
        if single {
            self.asm.fmov_from_s(Self::T2, rm);
        } else {
            self.asm.fmov_from_d(Self::T2, rm);
        }
        self.asm.and_imm(Self::T2, Self::T2, sign);
        self.asm.and_imm(Self::T1, Self::T1, !sign);
        self.asm.orr(Self::T1, Self::T1, Self::T2);
        if single {
            self.asm.fmov_to_s(rd, Self::T1);
        } else {
            self.asm.fmov_to_d(rd, Self::T1);
        }
    }
    fn int_to_float(&mut self, single: bool, wide: bool, signed: bool, rd: FReg, rn: Reg) {
        match (single, wide, signed) {
            (true, false, true) => self.asm.scvtf_s_w(rd, rn),
            (true, false, false) => self.asm.ucvtf_s_w(rd, rn),
            (true, true, true) => self.asm.scvtf_s_x(rd, rn),
            (true, true, false) => self.asm.ucvtf_s_x(rd, rn),
            (false, false, true) => self.asm.scvtf_w(rd, rn),
            (false, false, false) => self.asm.ucvtf_w(rd, rn),
            (false, true, true) => self.asm.scvtf(rd, rn),
            (false, true, false) => self.asm.ucvtf_d_x(rd, rn),
        }
    }
    fn float_to_int_sat(&mut self, single: bool, wide: bool, signed: bool, rd: Reg, rn: FReg) {
        match (single, wide, signed) {
            (true, false, true) => self.asm.fcvtzs_w_s(rd, rn),
            (true, false, false) => self.asm.fcvtzu_w_s(rd, rn),
            (true, true, true) => self.asm.fcvtzs_x_s(rd, rn),
            (true, true, false) => self.asm.fcvtzu_x_s(rd, rn),
            (false, false, true) => self.asm.fcvtzs_w(rd, rn),
            (false, false, false) => self.asm.fcvtzu_w(rd, rn),
            (false, true, true) => self.asm.fcvtzs_x(rd, rn),
            (false, true, false) => self.asm.fcvtzu_x(rd, rn),
        }
    }
    fn float_to_int_trapping(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Reg,
        rn: FReg,
        invalid: Label,
        overflow: Label,
    ) {
        // A NaN converts to nothing. The range is tested on the truncated value, where both ends
        // are powers of two that either float type holds exactly.
        self.compare(single, rn, rn);
        self.asm.b_cond(arm64::Cond::Vs, invalid);
        if single {
            self.asm.frintz_s(Self::FT1, rn);
        } else {
            self.asm.frintz(Self::FT1, rn);
        }
        let magnitude: f64 = match (wide, signed) {
            (false, true) => (1u64 << 31) as f64,
            (false, false) => (1u64 << 32) as f64,
            (true, true) => (1u64 << 63) as f64,
            (true, false) => (1u128 << 64) as f64,
        };
        let bits = |number: f64| -> u64 {
            // A power of two, which either type holds exactly.
            if single {
                u64::from((number as f32).to_bits())
            } else {
                number.to_bits()
            }
        };
        if signed {
            self.asm.load64(Self::T1, bits(-magnitude));
            if single {
                self.asm.fmov_to_s(Self::FT2, Self::T1);
            } else {
                self.asm.fmov_to_d(Self::FT2, Self::T1);
            }
            self.compare(single, Self::FT1, Self::FT2);
        } else if single {
            self.asm.fcmp_s_zero(Self::FT1);
        } else {
            self.asm.fcmp_zero(Self::FT1);
        }
        self.asm.b_cond(arm64::Cond::Mi, overflow);
        self.asm.load64(Self::T1, bits(magnitude));
        if single {
            self.asm.fmov_to_s(Self::FT2, Self::T1);
        } else {
            self.asm.fmov_to_d(Self::FT2, Self::T1);
        }
        self.compare(single, Self::FT1, Self::FT2);
        self.asm.b_cond(arm64::Cond::Ge, overflow);
        self.float_to_int_sat(single, wide, signed, rd, Self::FT1);
    }
    fn fcmp_set(&mut self, single: bool, rd: Reg, rn: FReg, rm: FReg, cond: FCond) {
        self.compare(single, rn, rm);
        self.asm.cset_w(rd, fcond(cond));
    }
    fn fcmp(&mut self, single: bool, rn: FReg, rm: FReg, _: FCond) {
        self.compare(single, rn, rm);
    }
    fn b_fcond(&mut self, cond: FCond, negate: bool, label: Label) {
        let cond = fcond(cond);
        self.asm
            .b_cond(if negate { cond.invert() } else { cond }, label);
    }
    fn fcsel(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg, cond: Cond) {
        if single {
            self.asm.fcsel_s(rd, rn, rm, arm_cond(cond));
        } else {
            self.asm.fcsel(rd, rn, rm, arm_cond(cond));
        }
    }
    fn vcsel(&mut self, rd: FReg, rn: FReg, rm: FReg, cond: Cond) {
        let other = self.asm.label();
        let done = self.asm.label();
        self.asm.b_cond(arm_cond(cond).invert(), other);
        self.asm.vmov(rd, rn);
        self.asm.b(done);
        self.asm.bind(other);
        self.asm.vmov(rd, rm);
        self.asm.bind(done);
    }

    fn v_bin(&mut self, op: VBin, size: u32, rd: FReg, rn: FReg, rm: FReg) {
        rockjumper_jit::vector_arm64::bin(
            &mut self.asm,
            op,
            size,
            rd,
            rn,
            rm,
            Self::FT1,
            Self::FT2,
        );
    }
    fn v_un(&mut self, op: VUn, size: u32, rd: FReg, rn: FReg) {
        rockjumper_jit::vector_arm64::un(&mut self.asm, op, size, rd, rn, Self::FT2);
    }
    fn v_shift(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: FReg,
        rn: FReg,
        count: Reg,
    ) {
        self.asm
            .and_imm(Self::T1, count, u64::from((8u32 << size) - 1));
        if right {
            self.asm.neg_w(Self::T1, Self::T1);
        }
        self.asm.vdup_general(size, Self::FT1, Self::T1);
        if arithmetic {
            self.asm.vsshl(size, rd, rn, Self::FT1);
        } else {
            self.asm.vushl(size, rd, rn, Self::FT1);
        }
    }
    fn v_shift_by(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: FReg,
        rn: FReg,
        count: u32,
    ) {
        match (count, right) {
            // A shift by zero is no instruction's, the right shifts' immediates start at one.
            (0, _) => self.asm.vmov(rd, rn),
            (_, false) => self.asm.vshl_imm(size, rd, rn, count),
            (_, true) if arithmetic => self.asm.vsshr_imm(size, rd, rn, count),
            (_, true) => self.asm.vushr_imm(size, rd, rn, count),
        }
    }
    fn v_splat(&mut self, size: u32, rd: FReg, rn: Reg) {
        self.asm.vdup_general(size, rd, rn);
    }
    fn v_splat_f(&mut self, single: bool, rd: FReg, rn: FReg) {
        self.asm.vdup_lane(if single { 2 } else { 3 }, rd, rn, 0);
    }
    fn v_extract(&mut self, size: u32, signed: bool, rd: Reg, rn: FReg, lane: u32) {
        if signed {
            self.asm.vsmov(size, rd, rn, lane);
        } else {
            self.asm.vumov(size, rd, rn, lane);
        }
    }
    fn v_extract_f(&mut self, single: bool, rd: FReg, rn: FReg, lane: u32) {
        self.asm
            .vdup_scalar(if single { 2 } else { 3 }, rd, rn, lane);
    }
    fn v_replace(&mut self, size: u32, rd: FReg, rn: FReg, lane: u32, value: Reg) {
        self.asm.vmov(rd, rn);
        self.asm.vins_general(size, rd, lane, value);
    }
    fn v_replace_f(&mut self, single: bool, rd: FReg, rn: FReg, lane: u32, value: FReg) {
        self.asm.vmov(rd, rn);
        self.asm
            .vins_lane(if single { 2 } else { 3 }, rd, lane, value, 0);
    }
    fn v_shuffle(&mut self, rd: FReg, rn: FReg, rm: FReg, mask: Label) {
        // `tbl` wants its two tables in consecutive registers.
        self.asm.vmov(Self::FT0, rn);
        self.asm.vmov(Self::FT1, rm);
        self.asm.ldr_q_literal(Self::FT2, mask);
        self.asm.vtbl2(rd, Self::FT0, Self::FT2);
    }
    fn v_bitselect(&mut self, rd: FReg, rn: FReg, rm: FReg, mask: FReg) {
        self.asm.vmov(Self::FT2, mask);
        self.asm.vbsl(Self::FT2, rn, rm);
        self.asm.vmov(rd, Self::FT2);
    }
    fn v_any_true(&mut self, rd: Reg, rn: FReg) {
        self.asm.vumaxv(2, Self::FT1, rn);
        self.asm.fmov_from_s(rd, Self::FT1);
        self.asm.cmp_imm_w(rd, 0);
        self.asm.cset_w(rd, arm64::Cond::Ne);
    }
    fn v_all_true(&mut self, size: u32, rd: Reg, rn: FReg) {
        if size == 3 {
            self.asm.vcmeq_zero(3, Self::FT1, rn);
            self.asm.vaddp_scalar(Self::FT1, Self::FT1);
            self.asm.fmov_from_d(rd, Self::FT1);
            self.asm.cmp_imm(rd, 0);
            self.asm.cset_w(rd, arm64::Cond::Eq);
        } else {
            self.asm.vuminv(size, Self::FT1, rn);
            self.asm.fmov_from_s(rd, Self::FT1);
            self.asm.cmp_imm_w(rd, 0);
            self.asm.cset_w(rd, arm64::Cond::Ne);
        }
    }
    fn v_bitmask(&mut self, size: u32, rd: Reg, rn: FReg, powers: Label) {
        self.asm.vsshr_imm(size, Self::FT1, rn, (8 << size) - 1);
        self.asm.ldr_q_literal(Self::FT2, powers);
        self.asm.vand(Self::FT1, Self::FT1, Self::FT2);
        match size {
            0 => {
                self.asm.vaddp(0, Self::FT1, Self::FT1, Self::FT1);
                self.asm.vaddp(0, Self::FT1, Self::FT1, Self::FT1);
                self.asm.vaddp(0, Self::FT1, Self::FT1, Self::FT1);
                self.asm.vumov(1, rd, Self::FT1, 0);
            }
            1 | 2 => {
                self.asm.vaddv(size, Self::FT1, Self::FT1);
                self.asm.fmov_from_s(rd, Self::FT1);
            }
            _ => {
                self.asm.vaddp_scalar(Self::FT1, Self::FT1);
                self.asm.fmov_from_d(rd, Self::FT1);
            }
        }
    }
    fn v_mul64(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.vumov(3, Self::T0, rn, 0);
        self.asm.vumov(3, Self::T1, rm, 0);
        self.asm.mul(Self::T0, Self::T0, Self::T1);
        self.asm.vumov(3, Self::T2, rn, 1);
        self.asm.vumov(3, Self::T1, rm, 1);
        self.asm.mul(Self::T2, Self::T2, Self::T1);
        self.asm.fmov_to_d(rd, Self::T0);
        self.asm.vins_general(3, rd, 1, Self::T2);
    }

    // As C++ maps sequential consistency onto version 8.0, `ldar`, `stlr`, and an exclusive pair
    // around the change, tried again until no other core wrote between the two.
    fn atomic_load(&mut self, bytes: u32, rd: Reg) {
        self.asm.ldar(bytes, rd, Self::T0);
    }
    fn atomic_store(&mut self, bytes: u32) {
        self.asm.stlr(bytes, Self::T2, Self::T0);
    }
    fn atomic_rmw(&mut self, op: Rmw, bytes: u32) {
        let (old, new, status, at, operand) = (Self::T2, Self::T1, Self::RET, Self::T0, Self::T3);
        let again = self.label();
        self.bind(again);
        self.asm.ldaxr(bytes, old, at);
        // The whole register is worked on. The store writes back only the access's bytes.
        let stored = match op {
            Rmw::Add => {
                self.add(true, new, old, operand);
                new
            }
            Rmw::Sub => {
                self.sub(true, new, old, operand);
                new
            }
            Rmw::And => {
                self.and(true, new, old, operand);
                new
            }
            Rmw::Or => {
                self.or(true, new, old, operand);
                new
            }
            Rmw::Xor => {
                self.xor(true, new, old, operand);
                new
            }
            Rmw::Exchange => operand,
        };
        self.asm.stlxr(bytes, status, stored, at);
        self.cbnz_w(status, again);
    }
    fn atomic_cmpxchg(&mut self, bytes: u32) {
        let (old, expected, status, at, replacement) =
            (Self::T2, Self::T1, Self::RET, Self::T0, Self::T3);
        // Compared as the bytes it would have been stored as, the loaded value is zero-extended.
        if bytes < 8 {
            self.and_imm(true, expected, old, (1u64 << (bytes * 8)) - 1);
        } else {
            self.mov(expected, old);
        }
        let (again, done) = (self.label(), self.label());
        self.bind(again);
        self.asm.ldaxr(bytes, old, at);
        self.cmp(true, old, expected);
        self.b_cond(Cond::Ne, done);
        self.asm.stlxr(bytes, status, replacement, at);
        self.cbnz_w(status, again);
        self.bind(done);
    }
    fn fence(&mut self) {
        self.asm.dmb_ish();
    }

    fn wide_add(&mut self, subtract: bool) {
        if subtract {
            self.asm.subs(Self::T0, Self::T0, Self::T2);
            self.asm.sbc(Self::T1, Self::T1, Self::T3);
        } else {
            self.asm.adds(Self::T0, Self::T0, Self::T2);
            self.asm.adc(Self::T1, Self::T1, Self::T3);
        }
    }
    fn wide_mul(&mut self, signed: bool) {
        // The high half first, the low one overwrites an operand.
        if signed {
            self.asm.smulh(Self::T1, Self::T0, Self::T2);
        } else {
            self.asm.umulh(Self::T1, Self::T0, Self::T2);
        }
        self.asm.mul(Self::T0, Self::T0, Self::T2);
    }
}

#[cfg(test)]
mod tests {
    use super::{ASM_SP, Arm64, FReg, Machine, Reg};

    /// The instruction words `emit` makes.
    fn words(emit: impl FnOnce(&mut Arm64)) -> Vec<u32> {
        let mut machine = Arm64::new();
        emit(&mut machine);
        let bytes = machine.finish().expect("encodable");
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&word| u32::from_le_bytes(word))
            .collect()
    }

    /// The temporaries, which the assembler takes for an offset past both immediates.
    const TEMPORARIES: [u32; 3] = [8, 16, 17];

    #[test]
    fn a_load_past_the_immediates_makes_its_address_in_the_register_it_loads() {
        let made = words(|machine| machine.ldr(Reg(9), ASM_SP, 40_000));
        assert!(
            made.iter().all(|word| !TEMPORARIES.contains(&(word & 31))),
            "{made:x?} writes a temporary"
        );
        assert_eq!(made.last().map(|word| word & 31), Some(9), "{made:x?}");
    }

    #[test]
    fn a_store_past_the_immediates_keeps_the_register_it_takes() {
        for made in [
            words(|machine| machine.str(Reg(9), ASM_SP, 40_000)),
            words(|machine| machine.str_q(FReg(3), ASM_SP, 70_000)),
            words(|machine| machine.str_w(Reg(16), Reg(10), -4_000)),
        ] {
            // The one register it takes is pushed first and popped last.
            let (first, last) = (made[0], made[made.len() - 1]);
            assert_eq!(first & 0xffe0_0c00, 0xf800_0c00, "{made:x?} pushes first");
            assert_eq!(last & 0xffe0_0c00, 0xf840_0400, "{made:x?} pops last");
            assert_eq!(first & 31, last & 31, "{made:x?} pops what it pushed");
            // What lies between makes the address, the store last reads its register.
            for &word in &made[1..made.len() - 2] {
                let written = word & 31;
                assert!(
                    written == first & 31 || !TEMPORARIES.contains(&written),
                    "{made:x?} writes another temporary"
                );
            }
        }
    }
}
