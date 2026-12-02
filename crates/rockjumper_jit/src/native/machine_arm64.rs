// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The arm64 [`Machine`] of the JavaScript tier, one assembler instruction each.

use super::arm64::{self, Assembler, SP, ZR};
use super::machine::{Cond, FReg, Label, Machine, Reg};

pub(crate) struct Arm64 {
    asm: Assembler,
    /// Whether `fjcvtzs` may be emitted, the processor's answer.
    ///
    /// A test overrides it to reach the path a processor without it takes.
    jscvt: bool,
    /// Whether `ctz` may be emitted (`FEAT_CSSC`), likewise.
    cssc: bool,
    sha3: bool,
    /// [`Machine::far_bit_branches`].
    far: bool,
}

fn r(reg: Reg) -> arm64::Reg {
    arm64::Reg(reg.0)
}

fn f(reg: FReg) -> arm64::FReg {
    arm64::FReg(reg.0)
}

fn l(label: Label) -> arm64::Label {
    arm64::Label::from_raw(label.0)
}

fn arm_cond(c: Cond) -> arm64::Cond {
    match c {
        Cond::Eq | Cond::FEq => arm64::Cond::Eq,
        Cond::Ne | Cond::FNe => arm64::Cond::Ne,
        Cond::Hs => arm64::Cond::Hs,
        Cond::Lo => arm64::Cond::Lo,
        Cond::Hi | Cond::FNotLe => arm64::Cond::Hi,
        Cond::Ls | Cond::FLe => arm64::Cond::Ls,
        Cond::Ge | Cond::FGe => arm64::Cond::Ge,
        Cond::Lt | Cond::FNotGe => arm64::Cond::Lt,
        Cond::Gt | Cond::FGt => arm64::Cond::Gt,
        Cond::Le | Cond::FNotGt => arm64::Cond::Le,
        Cond::Mi | Cond::FLt => arm64::Cond::Mi,
        Cond::Pl | Cond::FNotLt => arm64::Cond::Pl,
        Cond::Vs | Cond::Unordered => arm64::Cond::Vs,
        Cond::Vc | Cond::Ordered => arm64::Cond::Vc,
    }
}

/// Whether a pair load may be one instruction, safe from aliasing.
///
/// It may not write its address register or one register twice, which arm64 calls UNPREDICTABLE.
/// Guarded here, since a caller cannot know the stub's register.
const fn loadable(rt: Reg, rt2: Reg, base: Reg) -> bool {
    rt.0 != rt2.0 && rt.0 != base.0 && rt2.0 != base.0
}

/// The same for a doubleword pair, scaled by eight.
const fn wide_fit(offset: i32) -> bool {
    offset % 8 == 0 && offset >= -512 && offset <= 504
}

impl Machine for Arm64 {
    /// `x16`, `x17`, `x8`, and the argument registers `x5` to `x7` between calls.
    const T0: Reg = Reg(16);
    const T1: Reg = Reg(17);
    const T2: Reg = Reg(8);
    const T3: Reg = Reg(7);
    const T4: Reg = Reg(6);
    const T5: Reg = Reg(5);
    const FT0: FReg = FReg(30);
    const FT1: FReg = FReg(31);
    const SP: Reg = Reg(31);
    const ARG: &'static [Reg] = &[
        Reg(0),
        Reg(1),
        Reg(2),
        Reg(3),
        Reg(4),
        Reg(5),
        Reg(6),
        Reg(7),
    ];
    const RET: Reg = Reg(0);
    const FARG: &'static [FReg] = &[
        FReg(0),
        FReg(1),
        FReg(2),
        FReg(3),
        FReg(4),
        FReg(5),
        FReg(6),
        FReg(7),
    ];
    const FRET: FReg = FReg(0);

    fn new() -> Self {
        let features = crate::native::features::features();
        Self {
            asm: Assembler::new(),
            jscvt: features.jscvt,
            cssc: features.cssc,
            sha3: features.sha3,
            far: false,
        }
    }
    fn far_bit_branches(&mut self) {
        self.far = true;
    }
    fn at(&self) -> u32 {
        self.asm.here() * 4
    }
    fn label(&mut self) -> Label {
        Label(self.asm.label().raw())
    }
    fn bind(&mut self, label: Label) {
        self.asm.bind(l(label));
    }
    fn finish(self) -> Option<Vec<u8>> {
        self.asm.finish()
    }
    fn offset_of(&self, label: Label) -> Option<u32> {
        self.asm.bound_at(l(label)).map(|word| word * 4)
    }
    fn patch_site(&mut self) -> u32 {
        let at = self.asm.here() * 4;
        self.asm.nop();
        at
    }
    fn jump_bytes(from: u32, to: u32) -> Option<(u64, u8)> {
        let words = (i64::from(to) - i64::from(from)) / 4;
        // `b`'s imm26 reaches ±2^25 words (±128 MiB). Past it the mask would truncate the offset to
        // a wrong target, so the body is refused instead (as `Assembler::finish` refuses a `b`).
        if !(-(1 << 25)..(1 << 25)).contains(&words) {
            return None;
        }
        Some((u64::from(0x1400_0000 | (words as u32 & 0x03ff_ffff)), 4))
    }
    fn align(&mut self, bytes: u32) {
        while !(self.asm.here() * 4).is_multiple_of(bytes) {
            self.asm.nop();
        }
    }

    fn mov_from_sp(&mut self, rd: Reg) {
        self.asm.mov_sp(r(rd), SP);
    }

    const FP: Reg = Reg(29);
    fn push_frame_record(&mut self) {
        self.asm.stp_pre(arm64::Reg(29), arm64::Reg(30), SP, -16);
        self.asm.mov_sp(arm64::Reg(29), SP);
    }
    fn pop_frame_record(&mut self) {
        self.asm.mov_sp(SP, arm64::Reg(29));
        self.asm.ldp_post(arm64::Reg(29), arm64::Reg(30), SP, 16);
    }
    fn cmp_sp(&mut self, rn: Reg) {
        self.asm.cmp_sp(r(rn));
    }
    fn mov_to_sp(&mut self, rn: Reg) {
        self.asm.mov_sp(SP, r(rn));
    }
    fn sub_sp(&mut self, bytes: u32) {
        self.asm.sub_imm(SP, SP, bytes);
    }
    fn add_sp(&mut self, bytes: u32) {
        self.asm.add_imm(SP, SP, bytes);
    }
    fn touch(&mut self, base: Reg) {
        self.asm.str(ZR, r(base), 0);
    }

    fn b(&mut self, label: Label) {
        self.asm.b(l(label));
    }
    fn address_of(&mut self, rd: Reg, label: Label) {
        self.asm.adr(r(rd), l(label));
    }
    fn b_cond(&mut self, cond: Cond, label: Label) {
        self.asm.b_cond(arm_cond(cond), l(label));
    }
    fn blr(&mut self, reg: Reg) {
        self.asm.blr(r(reg));
    }
    fn br(&mut self, reg: Reg) {
        self.asm.br(r(reg));
    }
    fn bl(&mut self, label: Label) {
        self.asm.bl(l(label));
    }
    /// `adr`, `ldrsw` of the entry, `add`, `br`, one taken branch.
    fn jump_through(&mut self, index: Reg, scratch: Reg, table: Label) {
        self.asm.adr(r(scratch), l(table));
        self.asm.ldrsw_indexed(r(index), r(scratch), r(index));
        self.asm.add(r(scratch), r(scratch), r(index));
        self.asm.br(r(scratch));
    }
    fn jump_table(&mut self, table: Label, targets: &[Label]) {
        self.asm.bind(l(table));
        for &target in targets {
            self.asm.table_word(l(target), l(table));
        }
    }
    fn cbz_w(&mut self, reg: Reg, label: Label) {
        self.asm.cbz_w(r(reg), l(label));
    }
    fn cbnz_w(&mut self, reg: Reg, label: Label) {
        self.asm.cbnz_w(r(reg), l(label));
    }
    fn cbnz(&mut self, reg: Reg, label: Label) {
        self.asm.cbnz(r(reg), l(label));
    }
    // A test-bit branch reaches 32 KiB, so a body remade for far exits
    // ([`Machine::far_bit_branches`]) writes a forward one as a test and a conditional branch.
    fn tbz(&mut self, reg: Reg, bit: u32, label: Label) {
        if !self.far || self.asm.bit_branch_reaches(l(label)) {
            self.asm.tbz(r(reg), bit, l(label));
        } else {
            self.asm
                .tst_imm(r(reg), 1 << bit)
                .expect("one bit is a mask");
            self.asm.b_cond(arm64::Cond::Eq, l(label));
        }
    }
    fn tbnz(&mut self, reg: Reg, bit: u32, label: Label) {
        if !self.far || self.asm.bit_branch_reaches(l(label)) {
            self.asm.tbnz(r(reg), bit, l(label));
        } else {
            self.asm
                .tst_imm(r(reg), 1 << bit)
                .expect("one bit is a mask");
            self.asm.b_cond(arm64::Cond::Ne, l(label));
        }
    }
    fn ret(&mut self) {
        self.asm.ret();
    }

    fn mov(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov(r(rd), r(rn));
    }
    fn mov_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov_w(r(rd), r(rn));
    }
    fn movz(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.asm.movz(r(rd), imm, shift);
    }
    fn movz_w(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.asm.movz_w(r(rd), imm, shift);
    }
    fn load32(&mut self, rd: Reg, value: u32) {
        self.asm.load32(r(rd), value);
    }
    fn load64(&mut self, rd: Reg, value: u64) {
        self.asm.load64(r(rd), value);
    }
    unsafe fn use_constants(&mut self, constants: *const crate::abi::Constants, world: Reg) {
        // SAFETY: the caller's promise, passed on.
        unsafe { self.asm.use_constants(constants, r(world)) }
    }
    fn zero(&mut self, rd: Reg) {
        self.asm.mov(r(rd), ZR);
    }
    fn ldr(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldr(r(rt), r(base), offset);
    }
    fn ldr_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldr_w(r(rt), r(base), offset);
    }
    fn ldrb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrb(r(rt), r(base), offset);
    }
    fn ldrh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrh(r(rt), r(base), offset);
    }
    fn prefetch(&mut self, base: Reg, offset: i32) {
        self.asm.prfm(r(base), offset);
    }
    fn strb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.strb(r(rt), r(base), offset);
    }
    fn strh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.strh(r(rt), r(base), offset);
    }
    fn str(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.str(r(rt), r(base), offset);
    }
    fn str_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.str_w(r(rt), r(base), offset);
    }
    fn set_top16(&mut self, rd: Reg, imm: u16) {
        self.asm.movk(r(rd), imm, 48);
    }
    fn store_zero(&mut self, width: u8, base: Reg, offset: i32) {
        match width {
            1 => self.asm.strb(ZR, r(base), offset),
            2 => self.asm.strh(ZR, r(base), offset),
            4 => self.asm.str_w(ZR, r(base), offset),
            _ => self.asm.str(ZR, r(base), offset),
        }
    }
    fn ldp_wide(&mut self, rt: Reg, rt2: Reg, base: Reg, offset: i32) {
        if wide_fit(offset) && loadable(rt, rt2, base) {
            self.asm.ldp(r(rt), r(rt2), r(base), offset);
        } else {
            self.ldr(rt, base, offset);
            self.ldr(rt2, base, offset + 8);
        }
    }
    fn stp_wide(&mut self, rt: Reg, rt2: Reg, base: Reg, offset: i32) {
        if wide_fit(offset) {
            self.asm.stp(r(rt), r(rt2), r(base), offset);
        } else {
            self.str(rt, base, offset);
            self.str(rt2, base, offset + 8);
        }
    }
    fn ldp_d_wide(&mut self, rt: FReg, rt2: FReg, base: Reg, offset: i32) {
        if wide_fit(offset) {
            self.asm.ldp_d(f(rt), f(rt2), r(base), offset);
        } else {
            self.ldr_d(rt, base, offset);
            self.ldr_d(rt2, base, offset + 8);
        }
    }
    fn stp_d_wide(&mut self, rt: FReg, rt2: FReg, base: Reg, offset: i32) {
        if wide_fit(offset) {
            self.asm.stp_d(f(rt), f(rt2), r(base), offset);
        } else {
            self.str_d(rt, base, offset);
            self.str_d(rt2, base, offset + 8);
        }
    }
    fn ldr_d(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.ldr_d(f(rt), r(base), offset);
    }
    fn str_d(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.str_d(f(rt), r(base), offset);
    }
    fn ldr_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldr_indexed(r(rt), r(base), r(index));
    }
    fn str_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.str_indexed(r(rt), r(base), r(index));
    }
    fn ldr_element(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldr_uxtw(r(rt), r(base), r(index));
    }
    fn str_element(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.str_uxtw(r(rt), r(base), r(index));
    }
    fn ldrb_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldrb_uxtw(r(rt), r(base), r(index));
    }
    fn ldrsb_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldrsb_uxtw(r(rt), r(base), r(index));
    }
    fn strb_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.strb_uxtw(r(rt), r(base), r(index));
    }
    fn ldrh_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldrh_uxtw(r(rt), r(base), r(index));
    }
    fn ldrsh_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldrsh_uxtw(r(rt), r(base), r(index));
    }
    fn strh_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.strh_uxtw(r(rt), r(base), r(index));
    }
    fn ldr_w_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldr_w_uxtw(r(rt), r(base), r(index));
    }
    fn str_w_word(&mut self, rt: Reg, base: Reg, index: Reg, _: Reg) {
        self.asm.str_w_uxtw(r(rt), r(base), r(index));
    }
    fn ldr_s_word(&mut self, rt: FReg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldr_s_uxtw(f(rt), r(base), r(index));
    }
    fn str_s_word(&mut self, rt: FReg, base: Reg, index: Reg, _: Reg) {
        self.asm.str_s_uxtw(f(rt), r(base), r(index));
    }
    fn ldr_d_word(&mut self, rt: FReg, base: Reg, index: Reg, _: Reg) {
        self.asm.ldr_d_uxtw(f(rt), r(base), r(index));
    }
    fn str_d_word(&mut self, rt: FReg, base: Reg, index: Reg, _: Reg) {
        self.asm.str_d_uxtw(f(rt), r(base), r(index));
    }
    fn ldr_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldr_w_indexed(r(rt), r(base), r(index));
    }
    fn ldr_w_granule(&mut self, rt: Reg, base: Reg, index: Reg) {
        // A word's register offset scales by four at most, the address first, into the destination.
        self.asm.add_shifted(r(rt), r(base), r(index), 3);
        self.asm.ldr_w(r(rt), r(rt), 0);
    }
    fn ldr_w_handle(&mut self, rt: Reg, base: Reg, handle: Reg, _: Reg) {
        // The address with the handle's low word extended in it, no move of the handle first.
        self.asm.add_uxtw(r(rt), r(base), r(handle), 3);
        self.asm.ldr_w(r(rt), r(rt), 0);
    }
    fn str_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.str_w_indexed(r(rt), r(base), r(index));
    }
    fn ldrh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrh_indexed(r(rt), r(base), r(index));
    }
    fn ldrsh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrsh_indexed(r(rt), r(base), r(index));
    }
    fn strh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.strh_indexed(r(rt), r(base), r(index));
    }
    fn ldrb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrb_indexed(r(rt), r(base), r(index));
    }
    fn ldrsb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrsb_indexed(r(rt), r(base), r(index));
    }
    fn strb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.strb_indexed(r(rt), r(base), r(index));
    }
    fn ldr_d_indexed(&mut self, rt: FReg, base: Reg, index: Reg) {
        self.asm.ldr_d_indexed(f(rt), r(base), r(index));
    }
    fn str_d_indexed(&mut self, rt: FReg, base: Reg, index: Reg) {
        self.asm.str_d_indexed(f(rt), r(base), r(index));
    }
    fn ldr_s_indexed(&mut self, rt: FReg, base: Reg, index: Reg) {
        self.asm.ldr_s_indexed(f(rt), r(base), r(index));
    }
    fn ldr_s(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.ldr_s(f(rt), r(base), offset);
    }
    fn str_s(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.str_s(f(rt), r(base), offset);
    }
    fn ldr_q(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.ldr_q(f(rt), r(base), offset);
    }
    fn str_q(&mut self, rt: FReg, base: Reg, offset: i32) {
        self.asm.str_q(f(rt), r(base), offset);
    }
    fn vmov(&mut self, rd: FReg, rn: FReg) {
        self.asm.vmov(f(rd), f(rn));
    }
    fn wasm_vector(
        &mut self,
        op: crate::opt::graph::WasmVector,
        d: FReg,
        n: FReg,
        m: FReg,
        count: Reg,
        t1: FReg,
        t2: FReg,
    ) -> bool {
        use crate::opt::graph::WasmVector::{
            AllTrue, AnyTrue, Bin, BitSelect, Bitmask, Extract, FloatExtract, FloatSplat, Replace,
            RotateRight, Shift, ShiftBy, Shuffle, Splat, Un,
        };
        let (d, n, m, t1, t2) = (f(d), f(n), f(m), f(t1), f(t2));
        match op {
            Bin(op, size) => {
                crate::vector_arm64::bin(&mut self.asm, op, u32::from(size), d, n, m, t1, t2);
            }
            Un(op, size) => crate::vector_arm64::un(&mut self.asm, op, u32::from(size), d, n, t2),
            // `xar` where the machine has it. Otherwise the exclusive or, then the left shift and
            // the right one added to it, in a register the input is not in.
            RotateRight { count, xor } => {
                let count = u32::from(count);
                if xor && self.sha3 {
                    self.asm.vxar(d, n, m, count);
                } else {
                    let from = if xor {
                        self.asm.veor(t1, n, m);
                        t1
                    } else {
                        n
                    };
                    let into = if d == from { t2 } else { d };
                    self.asm.vshl_imm(3, into, from, 64 - count);
                    self.asm.vusra_imm(3, into, from, count);
                    self.asm.vmov(d, into);
                }
            }
            ShiftBy {
                size,
                arithmetic,
                right,
                count,
            } => {
                let (size, count) = (u32::from(size), u32::from(count));
                match (count, right) {
                    // A shift by zero is no instruction's, the right shifts' immediates start at
                    // one.
                    (0, _) => self.asm.vmov(d, n),
                    (_, false) => self.asm.vshl_imm(size, d, n, count),
                    (_, true) if arithmetic => self.asm.vsshr_imm(size, d, n, count),
                    (_, true) => self.asm.vushr_imm(size, d, n, count),
                }
            }
            // The count modulo the lane's width, negated for a right shift, in every lane.
            Shift {
                size,
                arithmetic,
                right,
            } => {
                let size = u32::from(size);
                let scratch = arm64::Reg(17);
                if self
                    .asm
                    .and_imm(scratch, r(count), u64::from((8u32 << size) - 1))
                    .is_none()
                {
                    return false;
                }
                if right {
                    self.asm.neg_w(scratch, scratch);
                }
                self.asm.vdup_general(size, t1, scratch);
                if arithmetic {
                    self.asm.vsshl(size, d, n, t1);
                } else {
                    self.asm.vushl(size, d, n, t1);
                }
            }
            // `t1` holds the mask, `bsl` keeps `n`'s bits where it is one, `m`'s elsewhere.
            BitSelect => {
                self.asm.vbsl(t1, n, m);
                self.asm.vmov(d, t1);
            }
            Splat(_)
            | Extract { .. }
            | Shuffle(_)
            | FloatSplat(_)
            | FloatExtract { .. }
            | Replace { .. }
            | AnyTrue
            | AllTrue(_)
            | Bitmask(_) => return false,
        }
        true
    }
    fn wasm_vector_integer(
        &mut self,
        op: crate::opt::graph::WasmVector,
        d: Reg,
        n: FReg,
        t1: FReg,
        t2: FReg,
    ) -> bool {
        use crate::opt::graph::WasmVector::{AllTrue, AnyTrue, Bitmask};
        let (d, n, t1, t2) = (r(d), f(n), f(t1), f(t2));
        match op {
            AnyTrue => {
                self.asm.vumaxv(2, t1, n);
                self.asm.fmov_from_s(d, t1);
                self.asm.cmp_imm_w(d, 0);
                self.asm.cset_w(d, arm64::Cond::Ne);
            }
            // No `uminv` of two lanes, a lane is zero where it equals zero, and none is.
            AllTrue(3) => {
                self.asm.vcmeq_zero(3, t1, n);
                self.asm.vaddp_scalar(t1, t1);
                self.asm.fmov_from_d(d, t1);
                self.asm.cmp_imm(d, 0);
                self.asm.cset_w(d, arm64::Cond::Eq);
            }
            AllTrue(size) => {
                self.asm.vuminv(u32::from(size), t1, n);
                self.asm.fmov_from_s(d, t1);
                self.asm.cmp_imm_w(d, 0);
                self.asm.cset_w(d, arm64::Cond::Ne);
            }
            // Each lane all ones where its sign is, kept to its bit, and the bits added.
            Bitmask(size) => {
                let size = u32::from(size);
                self.asm.vsshr_imm(size, t1, n, (8 << size) - 1);
                self.asm.vand(t1, t1, t2);
                match size {
                    0 => {
                        self.asm.vaddp(0, t1, t1, t1);
                        self.asm.vaddp(0, t1, t1, t1);
                        self.asm.vaddp(0, t1, t1, t1);
                        self.asm.vumov(1, d, t1, 0);
                    }
                    1 | 2 => {
                        self.asm.vaddv(size, t1, t1);
                        self.asm.fmov_from_s(d, t1);
                    }
                    _ => {
                        self.asm.vaddp_scalar(t1, t1);
                        self.asm.fmov_from_d(d, t1);
                    }
                }
            }
            _ => return false,
        }
        true
    }
    fn wasm_splat(&mut self, size: u32, d: FReg, n: Reg) -> bool {
        self.asm.vdup_general(size, f(d), r(n));
        true
    }
    fn wasm_extract(&mut self, size: u32, signed: bool, d: Reg, n: FReg, lane: u32) -> bool {
        if signed {
            self.asm.vsmov(size, r(d), f(n), lane);
        } else {
            self.asm.vumov(size, r(d), f(n), lane);
        }
        true
    }
    fn wasm_splat_lane(&mut self, size: u32, d: FReg, n: FReg) -> bool {
        self.asm.vdup_lane(size, f(d), f(n), 0);
        true
    }
    fn wasm_extract_float(&mut self, size: u32, d: FReg, n: FReg, lane: u32) -> bool {
        self.asm.vdup_scalar(size, f(d), f(n), lane);
        true
    }
    fn wasm_replace(
        &mut self,
        size: u32,
        d: FReg,
        lane: u32,
        value: Reg,
        from: FReg,
        float: bool,
    ) -> bool {
        if float {
            self.asm.vins_lane(size, f(d), lane, f(from), 0);
        } else {
            self.asm.vins_general(size, f(d), lane, r(value));
        }
        true
    }
    fn wasm_table(&mut self, d: FReg, table: FReg, mask: FReg, two: bool) -> bool {
        if two {
            self.asm.vtbl2(f(d), f(table), f(mask));
        } else {
            self.asm.vtbl1(f(d), f(table), f(mask));
        }
        true
    }
    fn wasm_shuffle(&mut self, d: FReg, a: FReg, b: FReg, lanes: [u8; 16]) -> bool {
        let Some(shuffle) = candidates()
            .into_iter()
            .find(|candidate| candidate.bytes() == lanes)
        else {
            return false;
        };
        self.shuffle(shuffle, d, a, b);
        true
    }
    fn wasm_vector_literal(&mut self, rd: FReg, label: Label) -> bool {
        self.asm.ldr_q_literal(f(rd), l(label));
        true
    }
    fn wasm_vector_data(&mut self, label: Label, bits: u128) -> bool {
        self.asm.data128(l(label), bits);
        true
    }
    fn str_s_indexed(&mut self, rt: FReg, base: Reg, index: Reg) {
        self.asm.str_s_indexed(f(rt), r(base), r(index));
    }
    fn branch_if_bit(&mut self, bits: Reg, index: Reg, set: Label) {
        self.asm.lsr_imm_w(r(Self::T3), r(index), 6);
        self.asm.ldr_indexed(r(Self::T2), r(bits), r(Self::T3));
        // `lsrv` takes the shift modulo sixty-four, the bit's place in its word.
        self.asm.lsr(r(Self::T2), r(Self::T2), r(index));
        self.tbnz(Self::T2, 0, set);
    }

    fn set_bit(&mut self, bits: Reg, index: Reg) {
        self.asm.lsr_imm_w(r(Self::T3), r(index), 6);
        self.asm.add_shifted(r(bits), r(bits), r(Self::T3), 3);
        self.asm.ldr(r(Self::T3), r(bits), 0);
        self.asm.movz(r(Self::T2), 1, 0);
        self.asm.lsl(r(Self::T2), r(Self::T2), r(index));
        self.asm.orr(r(Self::T3), r(Self::T3), r(Self::T2));
        self.asm.str(r(Self::T3), r(bits), 0);
    }

    fn add(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.add(r(rd), r(rn), r(rm));
    }
    fn add_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.add_w(r(rd), r(rn), r(rm));
    }
    fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.sub(r(rd), r(rn), r(rm));
    }
    fn sub_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.sub_w(r(rd), r(rn), r(rm));
    }
    fn add_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.add_imm(r(rd), r(rn), imm);
    }
    fn add_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.add_imm_w(r(rd), r(rn), imm);
    }
    fn sub_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.sub_imm(r(rd), r(rn), imm);
    }
    fn sub_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.sub_imm_w(r(rd), r(rn), imm);
    }
    fn adds_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.adds_w(r(rd), r(rn), r(rm));
    }
    fn subs_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.subs_w(r(rd), r(rn), r(rm));
    }
    fn subs_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.subs_imm(r(rd), r(rn), imm);
    }
    fn adds_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.adds_imm_w(r(rd), r(rn), imm);
    }
    fn subs_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.asm.subs_imm_w(r(rd), r(rn), imm);
    }
    /// `lsr` of the upper word, then `cmn` with the constant bringing `upper` to zero.
    ///
    /// Every tag with a word payload is in the space's top 256, so the constant fits.
    fn cmp_upper_word(&mut self, scratch: Reg, value: Reg, upper: u32) {
        let negated = upper.wrapping_neg();
        assert!(
            negated & 0xfff == 0 && negated >> 12 < 4096,
            "a tag whose upper word has no `cmn` form"
        );
        self.asm.lsr_imm(r(scratch), r(value), 32);
        self.asm.adds_imm_w(ZR, r(scratch), negated);
    }
    fn add_shifted(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        self.asm.add_shifted(r(rd), r(rn), r(rm), shift);
    }
    fn add_uxtw(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        self.asm.add_uxtw(r(rd), r(rn), r(rm), shift);
    }
    fn and_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.and_w(r(rd), r(rn), r(rm));
    }
    fn and_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        self.asm.and_imm(r(rd), r(rn), mask)
    }
    fn orr_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        self.asm.orr_imm(r(rd), r(rn), mask)
    }
    fn orr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.orr(r(rd), r(rn), r(rm));
    }
    fn orr_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.orr_w(r(rd), r(rn), r(rm));
    }
    fn eor_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.eor_w(r(rd), r(rn), r(rm));
    }
    fn eor(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.eor(r(rd), r(rn), r(rm));
    }
    fn lsl_w(&mut self, rd: Reg, rn: Reg, rm: Reg, _: Reg) {
        self.asm.lsl_w(r(rd), r(rn), r(rm));
    }
    fn lsr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, _: Reg) {
        self.asm.lsr_w(r(rd), r(rn), r(rm));
    }
    fn lsr(&mut self, rd: Reg, rn: Reg, rm: Reg, _: Reg) {
        self.asm.lsr(r(rd), r(rn), r(rm));
    }
    fn asr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, _: Reg) {
        self.asm.asr_w(r(rd), r(rn), r(rm));
    }
    fn lsl_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.lsl_imm(r(rd), r(rn), shift);
    }
    fn lsl_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.lsl_imm_w(r(rd), r(rn), shift);
    }
    fn lsr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.lsr_imm_w(r(rd), r(rn), shift);
    }
    fn asr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.asr_imm_w(r(rd), r(rn), shift);
    }
    fn and_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.asm.and_imm_w(r(rd), r(rn), mask)
    }
    fn orr_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.asm.orr_imm_w(r(rd), r(rn), mask)
    }
    fn eor_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.asm.eor_imm_w(r(rd), r(rn), mask)
    }
    fn lsr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.lsr_imm(r(rd), r(rn), shift);
    }
    fn asr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.asm.asr_imm(r(rd), r(rn), shift);
    }
    fn mul(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.mul(r(rd), r(rn), r(rm));
    }
    fn mul_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.asm.mul_w(r(rd), r(rn), r(rm));
    }
    fn umaddl(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        self.asm.umaddl(r(rd), r(rn), r(rm), r(ra));
    }
    fn smull_check(&mut self, rd: Reg, rn: Reg, rm: Reg, _: Reg) {
        self.asm.smull(r(rd), r(rn), r(rm));
        self.asm.cmp_sxtw(r(rd), r(rd));
    }
    fn rem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        // `sdiv` of the smallest integer by minus one wraps to itself, and the multiply-subtract
        // then answers zero, which is the right remainder.
        self.asm.sdiv_w(r(scratch), r(rn), r(rm));
        self.asm.msub_w(r(rd), r(scratch), r(rm), r(rn));
    }
    fn urem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.asm.udiv_w(r(scratch), r(rn), r(rm));
        self.asm.msub_w(r(rd), r(scratch), r(rm), r(rn));
    }
    fn rem_w_by(&mut self, rd: Reg, rn: Reg, divisor: u32, t1: Reg, t2: Reg) {
        // A division still, as `sdiv` is quick and pipelined on these cores, beating the reciprocal
        // multiply ([`super::machine::signed_magic`]).
        self.asm.load32(r(t1), divisor);
        self.rem_w(rd, rn, t1, t2);
    }
    fn wasm_indexes(offset: u32) -> bool {
        offset == 0
    }
    fn wasm_int_shifted(
        &mut self,
        op: crate::opt::graph::WasmInt,
        wide: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        shift: crate::opt::graph::WasmInt,
        amount: u32,
    ) -> bool {
        use crate::opt::graph::WasmInt::{Add, And, Or, Shl, ShrS, ShrU, Sub, Xor};
        let base = match op {
            Add => 0x0b00_0000,
            Sub => 0x4b00_0000,
            And => 0x0a00_0000,
            Or => 0x2a00_0000,
            Xor => 0x4a00_0000,
            _ => return false,
        };
        let kind = match shift {
            Shl => 0,
            ShrU => 1,
            ShrS => 2,
            _ => return false,
        };
        let width = if wide { 63 } else { 31 };
        self.asm.alu_shifted(
            base | u32::from(wide) << 31,
            r(rd),
            r(rn),
            r(rm),
            kind,
            amount & width,
        );
        true
    }
    fn wasm_int_shortcut(
        &mut self,
        op: crate::opt::graph::WasmInt,
        wide: bool,
        rd: Reg,
        rn: Reg,
        k: u64,
    ) -> bool {
        use crate::opt::graph::WasmInt::{Mul, Xor};
        let (k, wide_bit) = if wide {
            (k, 1u32 << 31)
        } else {
            (k & 0xffff_ffff, 0)
        };
        let ones = if wide { u64::MAX } else { 0xffff_ffff };
        match op {
            Xor if k == ones => {
                if wide {
                    self.asm.mvn(r(rd), r(rn));
                } else {
                    self.asm.mvn_w(r(rd), r(rn));
                }
            }
            Mul if k > 1 && k.is_power_of_two() => {
                let shift = k.trailing_zeros();
                if wide {
                    self.asm.lsl_imm(r(rd), r(rn), shift);
                } else {
                    self.asm.lsl_imm_w(r(rd), r(rn), shift);
                }
            }
            // `x * (2^n + 1)` is `x + (x << n)`, one instruction.
            Mul if k > 2 && (k - 1).is_power_of_two() => self.asm.alu_shifted(
                0x0b00_0000 | wide_bit,
                r(rd),
                r(rn),
                r(rn),
                0,
                (k - 1).trailing_zeros(),
            ),
            _ => return false,
        }
        true
    }
    fn wasm_indexed(
        &mut self,
        access: crate::opt::graph::WasmAccess,
        store: bool,
        float: bool,
        rt: u8,
        base: Reg,
        (index, _): (Reg, bool),
        offset: u32,
    ) -> bool {
        use crate::opt::graph::WasmAccess::{
            Byte, Double, Half, Length, Long, SignedByte, SignedByteLong, SignedHalf,
            SignedHalfLong, SignedWordLong, Single, Vector, VectorLow32, VectorLow64, Word,
        };
        if offset != 0 {
            return false;
        }
        // The load's word. The store's is the same with bit 22 clear.
        let load = match (access, float) {
            (Byte | SignedByte | SignedByteLong, false) => 0x3860_0800,
            (Half | SignedHalf | SignedHalfLong, false) => 0x7860_0800,
            (Word | Length | SignedWordLong, false) => 0xb860_0800,
            (Long, false) => 0xf860_0800,
            (Single | VectorLow32, true) => 0xbc60_0800,
            (Double | VectorLow64, true) => 0xfc60_0800,
            (Vector, true) => 0x3ce0_0800,
            _ => return false,
        };
        // A store of the low lanes has no form, only loads take them.
        if store && matches!(access, VectorLow32 | VectorLow64) {
            return false;
        }
        self.asm.memory_uxtw(
            if store { load & !(1 << 22) } else { load },
            rt,
            r(base),
            r(index),
        );
        true
    }
    const WASM_INT_WRITES_EARLY: bool = true;
    /// Sixty-four, the alignment that kept bodies' timings independent of their placement order.
    const LOOP_ALIGN: u32 = 64;
    fn wasm_int(
        &mut self,
        op: crate::opt::graph::WasmInt,
        wide: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
    ) -> bool {
        use crate::opt::graph::WasmInt::{
            Add, And, Clz, Ctz, DivS, DivU, Extend8S, Extend16S, Extend32S, ExtendS, ExtendU, Mul,
            Or, Popcnt, RemS, RemU, Rotl, Rotr, Shl, ShrS, ShrU, Sub, Wrap, Xor,
        };
        let (rd, rn, rm) = (r(rd), r(rn), r(rm));
        let a = &mut self.asm;
        match op {
            Add => {
                if wide {
                    a.add(rd, rn, rm);
                } else {
                    a.add_w(rd, rn, rm);
                }
            }
            Sub => {
                if wide {
                    a.sub(rd, rn, rm);
                } else {
                    a.sub_w(rd, rn, rm);
                }
            }
            Mul => {
                if wide {
                    a.mul(rd, rn, rm);
                } else {
                    a.mul_w(rd, rn, rm);
                }
            }
            And => {
                if wide {
                    a.and(rd, rn, rm);
                } else {
                    a.and_w(rd, rn, rm);
                }
            }
            Or => {
                if wide {
                    a.orr(rd, rn, rm);
                } else {
                    a.orr_w(rd, rn, rm);
                }
            }
            Xor => {
                if wide {
                    a.eor(rd, rn, rm);
                } else {
                    a.eor_w(rd, rn, rm);
                }
            }
            // The machine takes the count modulo the width, as WebAssembly does.
            Shl => {
                if wide {
                    a.lsl(rd, rn, rm);
                } else {
                    a.lsl_w(rd, rn, rm);
                }
            }
            ShrS => {
                if wide {
                    a.asr(rd, rn, rm);
                } else {
                    a.asr_w(rd, rn, rm);
                }
            }
            ShrU => {
                if wide {
                    a.lsr(rd, rn, rm);
                } else {
                    a.lsr_w(rd, rn, rm);
                }
            }
            DivS => {
                if wide {
                    a.sdiv(rd, rn, rm);
                } else {
                    a.sdiv_w(rd, rn, rm);
                }
            }
            DivU => {
                if wide {
                    a.udiv(rd, rn, rm);
                } else {
                    a.udiv_w(rd, rn, rm);
                }
            }
            // The smallest over minus one, the quotient wraps to itself and the remainder is
            // zero.
            RemS | RemU => match (op == RemS, wide) {
                (true, true) => {
                    a.sdiv(rd, rn, rm);
                    a.msub(rd, rd, rm, rn);
                }
                (false, true) => {
                    a.udiv(rd, rn, rm);
                    a.msub(rd, rd, rm, rn);
                }
                (true, false) => {
                    a.sdiv_w(rd, rn, rm);
                    a.msub_w(rd, rd, rm, rn);
                }
                (false, false) => {
                    a.udiv_w(rd, rn, rm);
                    a.msub_w(rd, rd, rm, rn);
                }
            },
            Clz => {
                if wide {
                    a.clz(rd, rn);
                } else {
                    a.clz_w(rd, rn);
                }
            }
            Ctz => match (self.cssc, wide) {
                (true, true) => a.ctz(rd, rn),
                (true, false) => a.ctz_w(rd, rn),
                (false, true) => {
                    a.rbit(rd, rn);
                    a.clz(rd, rd);
                }
                (false, false) => {
                    a.rbit_w(rd, rn);
                    a.clz_w(rd, rd);
                }
            },
            // Without `cnt` on a general register, the bytes' counts in a vector summed. The narrow
            // form's `fmov` clears the upper half, which an `i32`'s register may not have.
            Popcnt => match (self.cssc, wide) {
                (true, true) => a.cnt_gp(rd, rn),
                (true, false) => a.cnt_gp_w(rd, rn),
                (false, _) => {
                    if wide {
                        a.fmov_to_d(f(Self::FT0), rn);
                    } else {
                        a.fmov_to_s(f(Self::FT0), rn);
                    }
                    a.cnt_8b(f(Self::FT0), f(Self::FT0));
                    a.addv_8b(f(Self::FT0), f(Self::FT0));
                    a.fmov_from_s(rd, f(Self::FT0));
                }
            },
            Rotr => {
                if wide {
                    a.ror(rd, rn, rm);
                } else {
                    a.ror_w(rd, rn, rm);
                }
            }
            // Left by `n` is right by `-n`.
            Rotl => {
                if wide {
                    a.sub(rd, ZR, rm);
                    a.ror(rd, rn, rd);
                } else {
                    a.neg_w(rd, rm);
                    a.ror_w(rd, rn, rd);
                }
            }
            Wrap | ExtendU => a.mov_w(rd, rn),
            ExtendS | Extend32S => a.sxtw(rd, rn),
            Extend8S => {
                if wide {
                    a.sxtb(rd, rn);
                } else {
                    a.sxtb_w(rd, rn);
                }
            }
            Extend16S => {
                if wide {
                    a.sxth(rd, rn);
                } else {
                    a.sxth_w(rd, rn);
                }
            }
        }
        true
    }
    fn wasm_convert(&mut self, op: crate::opt::graph::WasmConvert, int: Reg, float: FReg) -> bool {
        use crate::opt::graph::WasmConvert::{
            F32FromF64, F32FromI32Bits, F32FromI32S, F32FromI32U, F32FromI64S, F32FromI64U,
            F64FromF32, F64FromI64Bits, F64FromI64S, F64FromI64U, I32FromF32Bits, I64FromF64Bits,
            Truncate,
        };
        match op {
            F64FromI64S => self.asm.scvtf(f(float), r(int)),
            F64FromI64U => self.asm.ucvtf_d_x(f(float), r(int)),
            I64FromF64Bits => self.asm.fmov_from_d(r(int), f(float)),
            F64FromI64Bits => self.asm.fmov_to_d(f(float), r(int)),
            F32FromI32S => self.asm.scvtf_s_w(f(float), r(int)),
            F32FromI32U => self.asm.ucvtf_s_w(f(float), r(int)),
            F32FromI64S => self.asm.scvtf_s_x(f(float), r(int)),
            F32FromI64U => self.asm.ucvtf_s_x(f(float), r(int)),
            I32FromF32Bits => self.asm.fmov_from_s(r(int), f(float)),
            F32FromI32Bits => self.asm.fmov_to_s(f(float), r(int)),
            // The machine's conversion saturates, and makes a NaN zero, `trunc_sat` exactly.
            Truncate {
                signed,
                wide,
                single,
            } => match (signed, wide, single) {
                (true, false, false) => self.asm.fcvtzs_w(r(int), f(float)),
                (true, true, false) => self.asm.fcvtzs_x(r(int), f(float)),
                (false, false, false) => self.asm.fcvtzu_w(r(int), f(float)),
                (false, true, false) => self.asm.fcvtzu_x(r(int), f(float)),
                (true, false, true) => self.asm.fcvtzs_w_s(r(int), f(float)),
                (true, true, true) => self.asm.fcvtzs_x_s(r(int), f(float)),
                (false, false, true) => self.asm.fcvtzu_w_s(r(int), f(float)),
                (false, true, true) => self.asm.fcvtzu_x_s(r(int), f(float)),
            },
            // Between the two floats, the lowering's own.
            F32FromF64 | F64FromF32 => return false,
        }
        true
    }
    fn wasm_float(
        &mut self,
        op: crate::opt::graph::WasmFloat,
        single: bool,
        rd: FReg,
        rn: FReg,
        rm: FReg,
    ) -> bool {
        use crate::opt::graph::WasmFloat::{
            Abs, Add, Ceil, Copysign, Div, Floor, Max, Min, Mul, Nearest, Neg, Sqrt, Sub, Trunc,
        };
        let (d, n, m) = (f(rd), f(rn), f(rm));
        let a = &mut self.asm;
        match op {
            Add => {
                if single {
                    a.fadd_s(d, n, m);
                } else {
                    a.fadd(d, n, m);
                }
            }
            Sub => {
                if single {
                    a.fsub_s(d, n, m);
                } else {
                    a.fsub(d, n, m);
                }
            }
            Mul => {
                if single {
                    a.fmul_s(d, n, m);
                } else {
                    a.fmul(d, n, m);
                }
            }
            Div => {
                if single {
                    a.fdiv_s(d, n, m);
                } else {
                    a.fdiv(d, n, m);
                }
            }
            // The machine's, a NaN for a NaN, and -0 below +0, as WebAssembly's.
            Min => {
                if single {
                    a.fmin_s(d, n, m);
                } else {
                    a.fmin(d, n, m);
                }
            }
            Max => {
                if single {
                    a.fmax_s(d, n, m);
                } else {
                    a.fmax(d, n, m);
                }
            }
            Neg => {
                if single {
                    a.fneg_s(d, n);
                } else {
                    a.fneg(d, n);
                }
            }
            Abs => {
                if single {
                    a.fabs_s(d, n);
                } else {
                    a.fabs(d, n);
                }
            }
            Sqrt => {
                if single {
                    a.fsqrt_s(d, n);
                } else {
                    a.fsqrt(d, n);
                }
            }
            Ceil => {
                if single {
                    a.frintp_s(d, n);
                } else {
                    a.frintp(d, n);
                }
            }
            Floor => {
                if single {
                    a.frintm_s(d, n);
                } else {
                    a.frintm(d, n);
                }
            }
            Trunc => {
                if single {
                    a.frintz_s(d, n);
                } else {
                    a.frintz(d, n);
                }
            }
            Nearest => {
                if single {
                    a.frintn_s(d, n);
                } else {
                    a.frintn(d, n);
                }
            }
            // Through the integer scratch registers, the magnitude's bits and the sign's.
            Copysign => {
                let (x, y) = (arm64::Reg(16), arm64::Reg(17));
                if single {
                    a.fmov_from_s(x, n);
                    a.fmov_from_s(y, m);
                    if a.and_imm_w(x, x, 0x7fff_ffff).is_none()
                        || a.and_imm_w(y, y, 0x8000_0000).is_none()
                    {
                        return false;
                    }
                    a.orr_w(x, x, y);
                    a.fmov_to_s(d, x);
                } else {
                    a.fmov_from_d(x, n);
                    a.fmov_from_d(y, m);
                    if a.and_imm(x, x, 0x7fff_ffff_ffff_ffff).is_none()
                        || a.and_imm(y, y, 0x8000_0000_0000_0000).is_none()
                    {
                        return false;
                    }
                    a.orr(x, x, y);
                    a.fmov_to_d(d, x);
                }
            }
        }
        true
    }
    fn wasm_fcmp(&mut self, single: bool, rn: FReg, rm: FReg) -> bool {
        if single {
            self.asm.fcmp_s(f(rn), f(rm));
        } else {
            self.asm.fcmp(f(rn), f(rm));
        }
        true
    }
    const FCMP_NOUGHT: bool = true;
    fn wasm_fcmp_zero(&mut self, single: bool, rn: FReg) -> bool {
        if single {
            self.asm.fcmp_s_zero(f(rn));
        } else {
            self.asm.fcmp_zero(f(rn));
        }
        true
    }
    fn cmp(&mut self, rn: Reg, rm: Reg) {
        self.asm.cmp(r(rn), r(rm));
    }
    fn cmp_w(&mut self, rn: Reg, rm: Reg) {
        self.asm.cmp_w(r(rn), r(rm));
    }
    fn cmp_imm(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm(r(rn), imm);
    }
    fn cmn_imm(&mut self, rn: Reg, imm: u32) {
        self.asm.cmn(r(rn), imm);
    }
    fn cmp_imm_w(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm_w(r(rn), imm);
    }
    fn cmn_imm_w(&mut self, rn: Reg, imm: u32) {
        self.asm.cmn_w(r(rn), imm);
    }
    fn compare_immediate(imm: u32) -> bool {
        imm < 1 << 12 || (imm & 0xfff == 0 && imm < 1 << 24)
    }
    fn tst_imm_w(&mut self, rn: Reg, mask: u32) -> Option<()> {
        self.asm.tst_imm(r(rn), u64::from(mask))
    }
    fn cmp_zero_w(&mut self, rn: Reg) {
        self.asm.cmp_w(r(rn), ZR);
    }
    fn cmp_w_unless_equal(&mut self, rn: Reg, rm: Reg, _scratch: Reg) {
        self.asm.ccmp_w(r(rn), r(rm), 0b0100, arm_cond(Cond::Ne));
    }
    fn csel(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        self.asm.csel(r(rd), r(rn), r(rm), arm_cond(cond));
    }
    fn cset_w(&mut self, rd: Reg, cond: Cond) {
        self.asm.cset_w(r(rd), arm_cond(cond));
    }
    fn rev(&mut self, rd: Reg, rn: Reg) {
        self.asm.rev(r(rd), r(rn));
    }
    fn rev_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.rev_w(r(rd), r(rn));
    }
    fn sxtb_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.sxtb_w(r(rd), r(rn));
    }
    fn sxth_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.sxth_w(r(rd), r(rn));
    }

    fn fadd(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fadd(f(rd), f(rn), f(rm));
    }
    fn fsub(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fsub(f(rd), f(rn), f(rm));
    }
    fn fmul(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fmul(f(rd), f(rn), f(rm));
    }
    fn fdiv(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fdiv(f(rd), f(rn), f(rm));
    }
    fn fmin(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fmin(f(rd), f(rn), f(rm));
    }
    fn fmax(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.asm.fmax(f(rd), f(rn), f(rm));
    }
    fn fabs(&mut self, rd: FReg, rn: FReg) {
        self.asm.fabs(f(rd), f(rn));
    }
    fn fsqrt(&mut self, rd: FReg, rn: FReg) {
        self.asm.fsqrt(f(rd), f(rn));
    }
    fn frintm(&mut self, rd: FReg, rn: FReg) {
        self.asm.frintm(f(rd), f(rn));
    }
    fn frintp(&mut self, rd: FReg, rn: FReg) {
        self.asm.frintp(f(rd), f(rn));
    }
    fn frintz(&mut self, rd: FReg, rn: FReg) {
        self.asm.frintz(f(rd), f(rn));
    }
    fn fcvt_s_d(&mut self, rd: FReg, rn: FReg) {
        self.asm.fcvt_s_d(f(rd), f(rn));
    }
    fn fcvt_d_s(&mut self, rd: FReg, rn: FReg) {
        self.asm.fcvt_d_s(f(rd), f(rn));
    }
    fn fcvtzs_w(&mut self, rd: Reg, rn: FReg) {
        self.asm.fcvtzs_w(r(rd), f(rn));
    }
    const MAKES_CANONICAL_NAN: bool = true;
    fn fcvtzs_x(&mut self, rd: Reg, rn: FReg) {
        self.asm.fcvtzs_x(r(rd), f(rn));
    }
    fn scvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.asm.scvtf_w(f(rd), r(rn));
    }
    fn scvtf_x(&mut self, rd: FReg, rn: Reg) {
        self.asm.scvtf(f(rd), r(rn));
    }
    fn ucvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.asm.ucvtf_w(f(rd), r(rn));
    }
    fn fcmp(&mut self, rn: FReg, rm: FReg) {
        self.asm.fcmp(f(rn), f(rm));
    }
    fn fcmp_zero(&mut self, rn: FReg) {
        self.asm.fcmp_zero(f(rn));
    }
    fn fmov_d(&mut self, rd: FReg, rn: FReg) {
        self.asm.fmov_d(f(rd), f(rn));
    }
    fn fmov_to_d(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_d(f(rd), r(rn));
    }
    fn double_constant(&mut self, rd: FReg, bits: u64, scratch: Reg) {
        match arm64::fmov_immediate(bits) {
            Some(imm8) => self.asm.fmov_d_immediate(f(rd), imm8),
            // Zero is the zero register's bits.
            None if bits == 0 => self.asm.fmov_to_d(f(rd), ZR),
            None if self.asm.ldr_float_literal(f(rd), bits, true) => {}
            None => {
                self.asm.load64(r(scratch), bits);
                self.asm.fmov_to_d(f(rd), r(scratch));
            }
        }
    }
    fn single_constant(&mut self, rd: FReg, bits: u32, scratch: Reg) {
        // A single of few bits is the double of the same value's.
        match arm64::fmov_immediate(f64::from(f32::from_bits(bits)).to_bits()) {
            Some(imm8) => self.asm.fmov_s_immediate(f(rd), imm8),
            None if bits == 0 => self.asm.fmov_to_s(f(rd), ZR),
            None if self.asm.ldr_float_literal(f(rd), u64::from(bits), false) => {}
            None => {
                self.asm.load32(r(scratch), bits);
                self.asm.fmov_to_s(f(rd), r(scratch));
            }
        }
    }
    fn fmov_to_s(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_s(f(rd), r(rn));
    }
    fn fmov_from_s(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_s(r(rd), f(rn));
    }
    fn fmov_to_x(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_to_x(r(rd), f(rn));
    }
    fn fmov_from_d(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_d(r(rd), f(rn));
    }
    fn fjcvtzs(&mut self, rd: Reg, rn: FReg) -> Option<()> {
        if !self.jscvt {
            return None;
        }
        self.asm.fjcvtzs(r(rd), f(rn));
        Some(())
    }
}

/// One instruction for a shuffle, and of which source (`true` the second).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shuffle {
    Move {
        second: bool,
    },
    /// `uzp1`/`trn1`/`zip1`/`uzp2`/`trn2`/`zip2` (`which`, the `opc`) of lanes of `size`.
    Permute {
        which: u32,
        size: u32,
        first: bool,
        second: bool,
    },
    Extract {
        first: bool,
        second: bool,
        at: u32,
    },
    Splat {
        size: u32,
        lane: u32,
        second: bool,
    },
    Reverse {
        container: u32,
        size: u32,
        second: bool,
    },
}

impl Shuffle {
    /// Its bytes, 0 to 15 of one source and 16 to 31 of the other.
    fn bytes(self) -> [u8; 16] {
        let base = |second: bool| if second { 16u8 } else { 0 };
        let mut out = [0u8; 16];
        match self {
            Self::Move { second } => {
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = base(second) + i as u8;
                }
            }
            Self::Permute {
                which,
                size,
                first,
                second,
            } => {
                let width = 1usize << size;
                let count = 16 / width;
                let (x, y) = (base(first), base(second));
                for element in 0..count {
                    let (from, at) = match which {
                        // uzp1, uzp2, the even (odd) elements of x, then of y.
                        1 | 5 => {
                            let odd = usize::from(which == 5);
                            if element < count / 2 {
                                (x, 2 * element + odd)
                            } else {
                                (y, 2 * (element - count / 2) + odd)
                            }
                        }
                        // trn1, trn2, x's even (odd) elements in the even places, y's in the odd.
                        2 | 6 => {
                            let odd = usize::from(which == 6);
                            if element % 2 == 0 {
                                (x, element + odd)
                            } else {
                                (y, element - 1 + odd)
                            }
                        }
                        // zip1, zip2, the low (high) halves interleaved.
                        _ => {
                            let half = if which == 7 { count / 2 } else { 0 };
                            (if element % 2 == 0 { x } else { y }, half + element / 2)
                        }
                    };
                    for byte in 0..width {
                        out[element * width + byte] = from + (at * width + byte) as u8;
                    }
                }
            }
            Self::Extract { first, second, at } => {
                for (i, byte) in out.iter_mut().enumerate() {
                    let index = at as usize + i;
                    *byte = if index < 16 {
                        base(first) + index as u8
                    } else {
                        base(second) + (index - 16) as u8
                    };
                }
            }
            Self::Splat { size, lane, second } => {
                let width = 1usize << size;
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = base(second) + (lane as usize * width + i % width) as u8;
                }
            }
            Self::Reverse {
                container,
                size,
                second,
            } => {
                let (width, container) = (1usize << size, container as usize);
                for (i, byte) in out.iter_mut().enumerate() {
                    let (chunk, within) = (i / container, i % container);
                    let (element, part) = (within / width, within % width);
                    *byte = base(second)
                        + (chunk * container + (container / width - 1 - element) * width + part)
                            as u8;
                }
            }
        }
        out
    }
}

impl Arm64 {
    fn shuffle(&mut self, shuffle: Shuffle, d: FReg, a: FReg, b: FReg) {
        let source = |second: bool| if second { f(b) } else { f(a) };
        match shuffle {
            Shuffle::Move { second } => self.asm.vmov(f(d), source(second)),
            Shuffle::Permute {
                which,
                size,
                first,
                second,
            } => self
                .asm
                .vpermute(which, size, f(d), source(first), source(second)),
            Shuffle::Extract { first, second, at } => {
                self.asm.vext(f(d), source(first), source(second), at);
            }
            Shuffle::Splat { size, lane, second } => {
                self.asm.vdup_lane(size, f(d), source(second), lane);
            }
            Shuffle::Reverse {
                container,
                size,
                second,
            } => self.asm.vrev(container, size, f(d), source(second)),
        }
    }
}

/// Every one-instruction shuffle, in trial order.
///
/// A copy, a lane's splat, a reversal, then the permutes and either order's byte-wise extract.
fn candidates() -> Vec<Shuffle> {
    let mut candidates = Vec::new();
    for second in [false, true] {
        candidates.push(Shuffle::Move { second });
        for size in 0..4 {
            for lane in 0..16 >> size {
                candidates.push(Shuffle::Splat { size, lane, second });
            }
        }
        for (container, sizes) in [(8u32, 0..3u32), (4, 0..2), (2, 0..1)] {
            for size in sizes {
                candidates.push(Shuffle::Reverse {
                    container,
                    size,
                    second,
                });
            }
        }
    }
    for (first, second) in [(false, false), (true, true), (false, true), (true, false)] {
        for which in [1, 2, 3, 5, 6, 7] {
            for size in 0..4 {
                candidates.push(Shuffle::Permute {
                    which,
                    size,
                    first,
                    second,
                });
            }
        }
        for at in 1..16 {
            candidates.push(Shuffle::Extract { first, second, at });
        }
    }
    candidates
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;
    use crate::native::Executable;

    /// `ToInt32` as the specification writes it, truncate, then modulo 2^32, exact in doubles.
    fn reference(value: f64) -> i32 {
        if !value.is_finite() {
            return 0;
        }
        value.trunc().rem_euclid(4_294_967_296.0) as u64 as u32 as i32
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn every_shuffle_instruction_makes_the_bytes_it_is_matched_by() {
        let first: [u8; 16] = std::array::from_fn(|i| i as u8);
        let second: [u8; 16] = std::array::from_fn(|i| 16 + i as u8);
        for shuffle in candidates() {
            let mut asm = Arm64 {
                asm: Assembler::new(),
                jscvt: false,
                cssc: false,
                sha3: false,
                far: false,
            };
            asm.ldr_q(FReg(0), Reg(0), 0);
            asm.ldr_q(FReg(1), Reg(1), 0);
            asm.shuffle(shuffle, FReg(2), FReg(0), FReg(1));
            asm.str_q(FReg(2), Reg(2), 0);
            asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            // SAFETY: code this test just made, reading sixteen bytes at x0 and x1 and writing
            // sixteen at x2.
            let run: crate::jit_fn!(fn(*const u8, *const u8, *mut u8)) =
                unsafe { std::mem::transmute(code.entry()) };
            let mut out = [0u8; 16];
            run(first.as_ptr(), second.as_ptr(), out.as_mut_ptr());
            assert_eq!(out, shuffle.bytes(), "{shuffle:?}");
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_rotation_is_xar_and_without_it_the_same_answer() {
        let first: [u64; 2] = [0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210];
        let second: [u64; 2] = [0x0f0f_00ff_1234_8000, 0x8000_0000_0000_0001];
        for sha3 in [false, crate::native::features::features().sha3] {
            for xor in [false, true] {
                for count in [1u8, 16, 24, 32, 63] {
                    for into in [2u8, 0] {
                        let mut asm = Arm64 {
                            asm: Assembler::new(),
                            jscvt: false,
                            cssc: false,
                            sha3,
                            far: false,
                        };
                        asm.ldr_q(FReg(0), Reg(0), 0);
                        asm.ldr_q(FReg(1), Reg(1), 0);
                        let op = crate::opt::graph::WasmVector::RotateRight { count, xor };
                        assert!(asm.wasm_vector(
                            op,
                            FReg(into),
                            FReg(0),
                            FReg(1),
                            Reg(9),
                            FReg(3),
                            FReg(4)
                        ));
                        asm.str_q(FReg(into), Reg(2), 0);
                        asm.ret();
                        let code = Executable::new(&asm.finish().unwrap()).unwrap();
                        // SAFETY: code this test just made, reading sixteen bytes at x0 and x1 and
                        // writing sixteen at x2.
                        let run: crate::jit_fn!(fn(*const u64, *const u64, *mut u64)) =
                            unsafe { std::mem::transmute(code.entry()) };
                        let mut out = [0u64; 2];
                        run(first.as_ptr(), second.as_ptr(), out.as_mut_ptr());
                        let want = std::array::from_fn::<u64, 2, _>(|lane| {
                            (if xor {
                                first[lane] ^ second[lane]
                            } else {
                                first[lane]
                            })
                            .rotate_right(u32::from(count))
                        });
                        assert_eq!(
                            out, want,
                            "count {count}, xor {xor}, xar {sha3}, into v{into}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_pair_of_doubles_is_stored_and_loaded_each_in_its_place() {
        for offset in [16, 4096] {
            let mut asm = Arm64 {
                asm: Assembler::new(),
                jscvt: false,
                cssc: false,
                sha3: false,
                far: false,
            };
            let before = asm.at();
            asm.stp_d_wide(FReg(0), FReg(1), Arm64::RET, offset);
            assert_eq!(
                asm.at() - before,
                if offset == 16 { 4 } else { 8 },
                "a pair near the base is one instruction"
            );
            asm.ldp_d_wide(FReg(2), FReg(3), Arm64::RET, offset);
            // What was first comes back less what was second, twice over, the order shows.
            asm.fsub(FReg(0), FReg(2), FReg(3));
            asm.fadd(FReg(0), FReg(0), FReg(2));
            asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            let mut room = vec![0.0_f64; 600];
            // SAFETY: code this test just made, taking the room's address and two doubles.
            let through: crate::jit_fn!(fn(*mut f64, f64, f64) -> f64) =
                unsafe { std::mem::transmute(code.entry()) };
            assert_eq!(
                through(room.as_mut_ptr(), 7.5, 2.25),
                7.5 - 2.25 + 7.5,
                "at {offset}"
            );
            assert_eq!(
                (room[offset as usize / 8], room[offset as usize / 8 + 1]),
                (7.5, 2.25),
                "at {offset}"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_header_word_is_read_by_the_low_word_of_a_tagged_handle() {
        let words: [u64; 4] = [
            0x1111_1111_0000_0007,
            0x2222_2222_0000_0008,
            0x3333_3333_0000_0009,
            0x4444_4444_0000_000a,
        ];
        for into in [Arm64::RET, Reg(1), Reg(2)] {
            let mut asm = Arm64 {
                asm: Assembler::new(),
                jscvt: false,
                cssc: false,
                sha3: false,
                far: false,
            };
            asm.mov(Reg(2), Arm64::RET);
            asm.ldr_w_handle(into, Reg(2), Reg(1), Arm64::T3);
            asm.mov(Arm64::RET, into);
            asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            // SAFETY: code this test just made, taking a table's address and a tagged handle.
            let read: crate::jit_fn!(fn(*const u64, u64) -> u64) =
                unsafe { std::mem::transmute(code.entry()) };
            for (at, &word) in words.iter().enumerate() {
                assert_eq!(
                    read(words.as_ptr(), 0xfffc_0000_0000_0000 | at as u64),
                    word & 0xffff_ffff,
                    "handle {at} into {into:?}"
                );
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn to_int32_is_the_languages_with_and_without_fjcvtzs() {
        let values = [
            0.0,
            -0.0,
            1.5,
            -1.5,
            2_147_483_647.0,
            2_147_483_648.0,
            -2_147_483_649.0,
            4_294_967_301.0,
            -4_294_967_301.5,
            1e15 + 0.5,
            9_007_199_254_740_993.0,
            9.3e18,
            -9.3e18,
            (1u64 << 63) as f64,
            -((1u64 << 63) as f64),
            ((1u128 << 64) + (1 << 12)) as f64,
            ((1u128 << 84) + (1 << 32) + (1 << 31)) as f64,
            -(((1u128 << 75) + (1 << 40)) as f64),
            1e300,
            f64::MIN_POSITIVE,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        for jscvt in [false, crate::native::features::features().jscvt] {
            let mut asm = Arm64 {
                asm: Assembler::new(),
                jscvt,
                cssc: false,
                sha3: false,
                far: false,
            };
            asm.to_int32(Arm64::RET, Arm64::FRET, [Arm64::T0, Arm64::T1, Arm64::T2]);
            asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            // SAFETY: code this test just made, taking a double in d0 and answering in w0.
            let truncate: crate::jit_fn!(fn(f64) -> i32) =
                unsafe { std::mem::transmute(code.entry()) };
            for value in values {
                assert_eq!(
                    truncate(value),
                    reference(value),
                    "{value:e}, fjcvtzs {jscvt}"
                );
            }
        }
    }
}
