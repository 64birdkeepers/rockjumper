// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! x86-64 as a [`Machine`], over the jit crate's assembler.
//!
//! System V at the boundary, the context in `rdi` and parameters in the argument registers, results
//! returned the same way with the status in `rax`. Callee-saved registers hold the context, the
//! memory and two locals. Constants load with `mov`, never `xor`, so a compare's flags survive.

use rockjumper_jit::vector_x64;
use rockjumper_jit::x64::{self, Assembler, Label, RAX, RBX, RCX, RDI, RDX, RSI, RSP, Reg, XReg};

use super::machine::{Cond, FCond, Machine, Rmw, Round, VBin, VUn};

const R8: Reg = Reg(8);
const R9: Reg = Reg(9);
const R10: Reg = Reg(10);
const R11: Reg = Reg(11);
const R12: Reg = Reg(12);
const R13: Reg = Reg(13);
const R14: Reg = Reg(14);
const R15: Reg = Reg(15);

pub(super) struct X64 {
    asm: Assembler,
}

fn x64_cond(c: Cond) -> x64::Cond {
    match c {
        Cond::Eq => x64::Cond::E,
        Cond::Ne => x64::Cond::Ne,
        Cond::Lt => x64::Cond::L,
        Cond::Le => x64::Cond::Le,
        Cond::Gt => x64::Cond::G,
        Cond::Ge => x64::Cond::Ge,
        Cond::Lo => x64::Cond::B,
        Cond::Ls => x64::Cond::Be,
        Cond::Hi => x64::Cond::A,
        Cond::Hs => x64::Cond::Ae,
    }
}

/// Whether `fcmp` swaps the operands for this comparison.
///
/// `ucomis` answers "above" with a NaN counted as neither, so the two "below" comparisons swap.
fn swapped(c: FCond) -> bool {
    matches!(c, FCond::Lt | FCond::Le)
}

/// The bits of a power of two in the float type, built from its exponent.
fn power_bits(single: bool, power: i32) -> u64 {
    if single {
        ((power + 127) as u64) << 23
    } else {
        ((power + 1023) as u64) << 52
    }
}

/// Where a float-to-integer conversion's out-of-range and NaN cases go.
#[derive(Clone, Copy)]
enum Outcome {
    Saturate,
    Trap { invalid: Label, overflow: Label },
}

impl X64 {
    /// The return address in a prologue or at `ret`, read from the sample's stack words.
    #[cfg(any(unix, windows))]
    pub(super) fn unframed_return(pc: usize, offset: usize, back: [usize; 2]) -> Option<usize> {
        if offset == 1 {
            return Some(back[1]);
        }
        // SAFETY: an instruction of placed code, readable as all of it is.
        let first = unsafe { (pc as *const u8).read() };
        (offset == 0 || first == 0xc3).then_some(back[0])
    }

    /// The four bytes pointing the direct call at `site` to `target`, `None` out of reach.
    pub(super) fn direct_word(site: u64, target: u64) -> Option<u32> {
        x64::call_word(site, target)
    }
}

impl X64 {
    /// `rd = rn op rm` from a two-operand instruction, `rd` possibly either source.
    ///
    /// `negate` is the way round when `rd` is a non-commutative right operand.
    fn three(
        &mut self,
        wide: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        commutative: bool,
        op: fn(&mut Assembler, bool, Reg, Reg),
    ) {
        if rd == rn {
            op(&mut self.asm, wide, rd, rm);
        } else if rd == rm {
            if commutative {
                op(&mut self.asm, wide, rd, rn);
            } else {
                if wide {
                    self.asm.neg(rd);
                } else {
                    self.asm.neg_w(rd);
                }
                if wide {
                    self.asm.add(rd, rn);
                } else {
                    self.asm.add_w(rd, rn);
                }
            }
        } else {
            self.set(wide, rd, rn);
            op(&mut self.asm, wide, rd, rm);
        }
    }

    /// `rd = rn`, at the width. Nothing where they are the same register.
    fn set(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rd == rn {
            return;
        }
        if wide {
            self.asm.mov(rd, rn);
        } else {
            self.asm.mov_w(rd, rn);
        }
    }

    /// `rd = rn shifted by rm`, the count through `cl`, every register but `rd` kept.
    ///
    /// The value is shifted in a scratch register no operand is, kept on the stack with `rcx`.
    fn shift(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg, op: fn(&mut Assembler, bool, Reg)) {
        let scratch = [R10, R11, RAX, R8, R9]
            .into_iter()
            .find(|&reg| reg != rd && reg != rn && reg != rm && reg != RCX)
            .expect("five registers and three operands");
        let keeps_rcx = rd != RCX;
        self.asm.push(scratch);
        if keeps_rcx {
            self.asm.push(RCX);
        }
        // The value first, while `rcx` is as it was. Then the count, which `rm` still holds.
        self.asm.mov(scratch, rn);
        self.asm.mov(RCX, rm);
        op(&mut self.asm, wide, scratch);
        self.set(wide, rd, scratch);
        if keeps_rcx {
            self.asm.pop(RCX);
        }
        self.asm.pop(scratch);
    }

    /// What a vector instruction may write, [`Machine::VECTOR_SCRATCH`] and `T2`.
    ///
    /// Or `T1` where `T2` is an operand.
    fn vector_scratch(operand: Reg) -> vector_x64::Scratch {
        vector_x64::Scratch::new(Self::VECTOR_SCRATCH, if operand == RAX { R11 } else { RAX })
    }

    /// `rd = rn op count`.
    fn shift_imm(
        &mut self,
        wide: bool,
        rd: Reg,
        rn: Reg,
        count: u32,
        op: fn(&mut Assembler, bool, Reg, u8),
    ) {
        self.set(wide, rd, rn);
        op(
            &mut self.asm,
            wide,
            rd,
            (count & if wide { 63 } else { 31 }) as u8,
        );
    }

    /// `rd = rn op rm` for the floats, `rd` possibly either source.
    ///
    /// `FT2` is the way round when `rd` is a non-commutative right operand.
    fn fthree(
        &mut self,
        rd: XReg,
        rn: XReg,
        rm: XReg,
        commutative: bool,
        op: fn(&mut Assembler, XReg, XReg),
    ) {
        if rd == rn {
            op(&mut self.asm, rd, rm);
        } else if rd == rm {
            if commutative {
                op(&mut self.asm, rd, rn);
            } else {
                self.asm.vmov(Self::FT2, rn);
                op(&mut self.asm, Self::FT2, rm);
                self.asm.vmov(rd, Self::FT2);
            }
        } else {
            self.asm.vmov(rd, rn);
            op(&mut self.asm, rd, rm);
        }
    }

    fn compare(&mut self, single: bool, rn: XReg, rm: XReg) {
        if single {
            self.asm.fcmp_s(rn, rm);
        } else {
            self.asm.fcmp(rn, rm);
        }
    }

    /// A float constant into `FT2`, through `T2`.
    fn constant(&mut self, single: bool, bits: u64) {
        self.asm.load64(Self::T2, bits);
        if single {
            self.asm.fmov_to_s(Self::FT2, Self::T2);
        } else {
            self.asm.fmov_to_d(Self::FT2, Self::T2);
        }
    }

    /// `min` and `max` as wasm has them, a NaN winning and `-0` below `+0`.
    ///
    /// `minsd` and `maxsd` answer the second operand for a NaN or two zeros, so the rest is built.
    fn min_max(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg, min: bool) {
        let nan = self.asm.label();
        let same = self.asm.label();
        let done = self.asm.label();
        self.compare(single, rn, rm);
        self.asm.jcc(x64::Cond::P, nan);
        self.asm.jcc(x64::Cond::E, same);
        self.asm.vmov(Self::FT2, rn);
        match (single, min) {
            (true, true) => self.asm.fmin_raw_s(Self::FT2, rm),
            (true, false) => self.asm.fmax_raw_s(Self::FT2, rm),
            (false, true) => self.asm.fmin_raw(Self::FT2, rm),
            (false, false) => self.asm.fmax_raw(Self::FT2, rm),
        }
        self.asm.jmp(done);
        self.asm.bind(same);
        self.asm.vmov(Self::FT2, rn);
        if min {
            self.asm.vor(Self::FT2, rm);
        } else {
            self.asm.vand(Self::FT2, rm);
        }
        self.asm.jmp(done);
        self.asm.bind(nan);
        self.asm.vmov(Self::FT2, rn);
        if single {
            self.asm.fadd_s(Self::FT2, rm);
        } else {
            self.asm.fadd(Self::FT2, rm);
        }
        self.asm.bind(done);
        self.asm.vmov(rd, Self::FT2);
    }

    /// A float into an integer, the out-of-range cases going where `outcome` says.
    ///
    /// The range is checked on the truncated value in `FT1`, so `-0.9` is `0`, not a trap.
    fn float_to_int(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Reg,
        rn: XReg,
        outcome: Outcome,
    ) {
        let done = self.asm.label();
        let (nan, low, high) = match outcome {
            Outcome::Saturate => (self.asm.label(), self.asm.label(), self.asm.label()),
            Outcome::Trap { invalid, overflow } => (invalid, overflow, overflow),
        };
        if single {
            self.asm.fround_s(Self::FT1, rn, 3);
        } else {
            self.asm.fround(Self::FT1, rn, 3);
        }
        self.compare(single, rn, rn);
        self.asm.jcc(x64::Cond::P, nan);
        let magnitude = match (wide, signed) {
            (false, true) => 31,
            (false, false) => 32,
            (true, true) => 63,
            (true, false) => 64,
        };
        if signed {
            self.constant(
                single,
                power_bits(single, magnitude) | if single { 0x8000_0000 } else { 1 << 63 },
            );
        } else {
            self.asm.vzero(Self::FT2);
        }
        self.compare(single, Self::FT1, Self::FT2);
        self.asm.jcc(x64::Cond::B, low);
        self.constant(single, power_bits(single, magnitude));
        self.compare(single, Self::FT1, Self::FT2);
        self.asm.jcc(x64::Cond::Ae, high);
        self.convert_in_range(single, wide, signed, rd, Self::FT1);
        if let Outcome::Saturate = outcome {
            self.asm.jmp(done);
            self.asm.bind(low);
            match (wide, signed) {
                (false, true) => self.asm.load32(rd, 1 << 31),
                (true, true) => self.asm.load64(rd, 1 << 63),
                _ => self.asm.load32(rd, 0),
            }
            self.asm.jmp(done);
            self.asm.bind(high);
            match (wide, signed) {
                (false, true) => self.asm.load32(rd, i32::MAX as u32),
                (false, false) => self.asm.load32(rd, u32::MAX),
                (true, true) => self.asm.load64(rd, i64::MAX as u64),
                (true, false) => self.asm.load64(rd, u64::MAX),
            }
            self.asm.jmp(done);
            self.asm.bind(nan);
            self.asm.load32(rd, 0);
        }
        self.asm.bind(done);
    }

    /// The conversion itself, for a truncated value the range allows.
    ///
    /// An unsigned 64-bit result past the signed range converts from the value less `2^63`.
    fn convert_in_range(&mut self, single: bool, wide: bool, signed: bool, rd: Reg, src: XReg) {
        let convert = |asm: &mut Assembler, w: bool| {
            if single {
                asm.fcvtzs_s(rd, src, w);
            } else {
                asm.fcvtzs(rd, src, w);
            }
        };
        if signed {
            convert(&mut self.asm, wide);
        } else if !wide {
            convert(&mut self.asm, true);
        } else {
            let small = self.asm.label();
            let done = self.asm.label();
            self.constant(single, power_bits(single, 63));
            self.compare(single, src, Self::FT2);
            self.asm.jcc(x64::Cond::B, small);
            if single {
                self.asm.fsub_s(src, Self::FT2);
            } else {
                self.asm.fsub(src, Self::FT2);
            }
            convert(&mut self.asm, true);
            self.asm.load64(Self::T2, 1 << 63);
            self.asm.or(rd, Self::T2);
            self.asm.jmp(done);
            self.asm.bind(small);
            convert(&mut self.asm, true);
            self.asm.bind(done);
        }
    }
}

impl Machine for X64 {
    type Reg = Reg;
    type FReg = XReg;
    type Label = Label;

    const CTX: Reg = RBX;
    const MEM: Reg = R12;
    const LEN: Reg = R13;
    const KEEP: Reg = R14;
    const RREF: Reg = R15;
    /// None, the argument registers are `rdx`, `rcx` and `r8`, which division, shifts and `T3` use.
    const REF_CACHE: &'static [Reg] = &[];
    // `rax` is the last scratch, since the entry reads results through `T0` after the body left its
    // status in `rax`.
    const T0: Reg = R10;
    const T1: Reg = R11;
    const T2: Reg = RAX;
    const T3: Reg = R8;
    const FT0: XReg = XReg(0);
    const FT1: XReg = XReg(1);
    const FT2: XReg = XReg(2);
    const SP: Reg = RSP;
    /// `call` pushed the return address, which is the top eight bytes of the frame.
    const ENTERED_WITH: u32 = 8;
    const SHIM_ARGS: &'static [Reg] = &[RDI, RSI, RDX, RCX, R8, R9];
    const RET: Reg = RAX;
    const STACK_REGS: &'static [Reg] = &[RDI, R9];
    const STACK_FREGS: &'static [XReg] = &[
        XReg(8),
        XReg(9),
        XReg(10),
        XReg(11),
        XReg(12),
        XReg(13),
        XReg(14),
        XReg(15),
    ];
    const LOCAL_REGS: &'static [Reg] = &[R14, R15];
    const LOCAL_FREGS: &'static [XReg] = &[];
    const ARG_REGS: &'static [Reg] = &[RSI, RDX, RCX, R8];
    const ARG_FREGS: &'static [XReg] = &[
        XReg(0),
        XReg(1),
        XReg(2),
        XReg(3),
        XReg(4),
        XReg(5),
        XReg(6),
        XReg(7),
    ];
    const VECTORS: bool = true;
    /// `xmm3` to `xmm5`, which no local then makes its home.
    const VECTOR_SCRATCH: [XReg; 3] = [XReg(3), XReg(4), XReg(5)];

    fn callee_saved(reg: Reg) -> bool {
        reg == RBX || (12..=15).contains(&reg.0)
    }
    fn callee_saved_f(_: XReg) -> bool {
        false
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
        self.asm.here() as usize
    }
    fn offset_of(&self, label: Label) -> Option<usize> {
        self.asm.bound_at(label).map(|at| at as usize)
    }
    fn finish(self) -> Option<Vec<u8>> {
        self.asm.finish()
    }
    /// A `jcc` reaches two gigabytes already.
    fn long_branches(&mut self) {}
    fn data128(&mut self, label: Label, bits: u128) {
        self.asm.data128(label, bits);
    }
    fn table_word(&mut self, target: Label, base: Label) {
        self.asm.table_word(target, base);
    }

    fn prologue(&mut self, bytes: u32) {
        // The return address and the frame pointer are the sixteen bytes at the top of the
        // frame the generator laid out, as they are on arm64.
        self.asm.push(x64::RBP);
        self.asm.mov(x64::RBP, RSP);
        // A page at a time, each touched, where the stack grows through a guard page (Windows).
        let mut left = bytes - 16;
        if rockjumper_jit::memory::probes_stack() {
            let page = rockjumper_jit::memory::STACK_PAGE;
            while left >= page {
                self.asm.sub_imm(RSP, page as i32);
                self.asm.str_imm(RSP, 0, 0);
                left -= page;
            }
        }
        if left > 0 {
            self.asm.sub_imm(RSP, left as i32);
        }
    }
    fn epilogue(&mut self, _: u32) {
        self.asm.leave();
        self.asm.ret();
    }
    fn way_in_prologue(&mut self, bytes: u32) {
        self.asm.push(x64::RBP);
        self.asm.mov(x64::RBP, RSP);
        self.asm.sub_imm(RSP, bytes as i32 + 16);
        self.asm.str(Self::CTX, RSP, bytes as i32);
    }
    fn way_in_epilogue(&mut self, bytes: u32) {
        self.asm.ldr(Self::CTX, RSP, bytes as i32);
        self.asm.leave();
        self.asm.ret();
    }
    fn sp_into(&mut self, reg: Reg) {
        self.asm.mov(reg, RSP);
    }
    fn sp_offset_into(&mut self, reg: Reg, offset: u32) {
        self.asm.lea(reg, RSP, offset as i32);
    }

    fn b(&mut self, label: Label) {
        self.asm.jmp(label);
    }
    fn b_cond(&mut self, cond: Cond, label: Label) {
        self.asm.jcc(x64_cond(cond), label);
    }
    fn cbz(&mut self, reg: Reg, label: Label) {
        self.asm.test(reg, reg);
        self.asm.jcc(x64::Cond::E, label);
    }
    fn cbz_w(&mut self, reg: Reg, label: Label) {
        self.asm.test_w(reg, reg);
        self.asm.jcc(x64::Cond::E, label);
    }
    fn cbnz_w(&mut self, reg: Reg, label: Label) {
        self.asm.test_w(reg, reg);
        self.asm.jcc(x64::Cond::Ne, label);
    }
    fn call_label(&mut self, label: Label) {
        self.asm.call(label);
    }
    fn call_reg(&mut self, reg: Reg) {
        self.asm.call_reg(reg);
    }
    fn call_address(&mut self, address: usize) {
        self.asm.load64(Self::T1, address as u64);
        self.asm.call_reg(Self::T1);
    }
    fn address_of(&mut self, reg: Reg, label: Label) {
        self.asm.lea_label(reg, label);
    }
    fn store_frame_pointer(&mut self, base: Reg, offset: i32) {
        self.asm.str(x64::RBP, base, offset);
    }
    fn jump_table(&mut self, index: Reg, table: Label) {
        self.asm.lea_label(Self::T1, table);
        self.asm.ldrsw_indexed(Self::T2, Self::T1, index);
        self.asm.add(Self::T1, Self::T2);
        self.asm.jmp_reg(Self::T1);
    }

    fn mov(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov(rd, rn);
    }
    fn mov_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov_w(rd, rn);
    }
    fn add_handle(&mut self, rd: Reg, base: Reg, handle: Reg, shift: u32) {
        debug_assert!(rd != base, "the handle is widened in place of the base");
        self.asm.mov_w(rd, handle);
        self.shl_imm(true, rd, rd, shift);
        self.add(true, rd, rd, base);
    }
    fn zero(&mut self, rd: Reg) {
        self.asm.load32(rd, 0);
    }
    // Through `mov`, never `xor`, a constant may be put in its home between a compare and the
    // branch that takes it.
    fn load32(&mut self, rd: Reg, value: u32) {
        self.asm.mov_imm32(rd, value);
    }
    fn load64(&mut self, rd: Reg, value: u64) {
        if u32::try_from(value).is_ok() {
            self.asm.mov_imm32(rd, value as u32);
        } else {
            self.asm.load64(rd, value);
        }
    }
    fn ldr(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldr(rt, base, offset);
    }
    fn ldr_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldr_w(rt, base, offset);
    }
    fn ldrb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrb(rt, base, offset);
    }
    fn ldrsb_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrsb_w(rt, base, offset);
    }
    fn ldrsb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrsb(rt, base, offset);
    }
    fn ldrh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrh(rt, base, offset);
    }
    fn ldrsh_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrsh_w(rt, base, offset);
    }
    fn ldrsh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrsh(rt, base, offset);
    }
    fn ldrsw(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.ldrsw(rt, base, offset);
    }
    fn str(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.str(rt, base, offset);
    }
    fn str_w(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.str_w(rt, base, offset);
    }
    fn strb(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.strb(rt, base, offset);
    }
    fn strh(&mut self, rt: Reg, base: Reg, offset: i32) {
        self.asm.strh(rt, base, offset);
    }
    fn str_zero(&mut self, base: Reg, offset: i32) {
        self.asm.str_imm(base, offset, 0);
    }
    fn ldr_s(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.ldr_s(rt, base, offset);
    }
    fn ldr_d(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.ldr_d(rt, base, offset);
    }
    fn ldr_q(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.ldr_q(rt, base, offset);
    }
    fn str_s(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.str_s(rt, base, offset);
    }
    fn str_d(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.str_d(rt, base, offset);
    }
    fn str_q(&mut self, rt: XReg, base: Reg, offset: i32) {
        self.asm.str_q(rt, base, offset);
    }
    fn ldr_q_literal(&mut self, rt: XReg, label: Label) {
        self.asm.lea_label(Self::T1, label);
        self.asm.ldr_q(rt, Self::T1, 0);
    }
    fn fmov_s(&mut self, rd: XReg, rn: XReg) {
        self.asm.vmov(rd, rn);
    }
    fn fmov_d(&mut self, rd: XReg, rn: XReg) {
        self.asm.vmov(rd, rn);
    }
    fn vmov(&mut self, rd: XReg, rn: XReg) {
        self.asm.vmov(rd, rn);
    }
    fn vzero(&mut self, rd: XReg) {
        self.asm.vzero(rd);
    }
    fn fmov_to_s(&mut self, rd: XReg, rn: Reg) {
        self.asm.fmov_to_s(rd, rn);
    }
    fn fmov_to_d(&mut self, rd: XReg, rn: Reg) {
        self.asm.fmov_to_d(rd, rn);
    }
    fn fmov_from_s(&mut self, rd: Reg, rn: XReg) {
        self.asm.fmov_from_s(rd, rn);
    }
    fn fmov_from_d(&mut self, rd: Reg, rn: XReg) {
        self.asm.fmov_from_d(rd, rn);
    }

    fn add(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, true, |a, w, d, n| {
            if w { a.add(d, n) } else { a.add_w(d, n) }
        });
    }
    fn sub(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, false, |a, w, d, n| {
            if w { a.sub(d, n) } else { a.sub_w(d, n) }
        });
    }
    fn mul(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, true, |a, w, d, n| {
            if w { a.imul(d, n) } else { a.imul_w(d, n) }
        });
    }
    fn and(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, true, |a, w, d, n| {
            if w { a.and(d, n) } else { a.and_w(d, n) }
        });
    }
    fn or(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, true, |a, w, d, n| {
            if w { a.or(d, n) } else { a.or_w(d, n) }
        });
    }
    fn xor(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.three(wide, rd, rn, rm, true, |a, w, d, n| {
            if w { a.xor(d, n) } else { a.xor_w(d, n) }
        });
    }
    fn shl(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.shift(wide, rd, rn, rm, |a, w, d| {
            if w { a.shl_cl(d) } else { a.shl_cl_w(d) }
        });
    }
    fn shr_s(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.shift(wide, rd, rn, rm, |a, w, d| {
            if w { a.sar_cl(d) } else { a.sar_cl_w(d) }
        });
    }
    fn shr_u(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.shift(wide, rd, rn, rm, |a, w, d| {
            if w { a.shr_cl(d) } else { a.shr_cl_w(d) }
        });
    }
    fn rotl(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.shift(wide, rd, rn, rm, |a, w, d| {
            if w { a.rol_cl(d) } else { a.rol_cl_w(d) }
        });
    }
    fn rotr(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.shift(wide, rd, rn, rm, |a, w, d| {
            if w { a.ror_cl(d) } else { a.ror_cl_w(d) }
        });
    }
    /// Every displacement of 32 bits.
    fn reaches(_: i32, _: u32) -> bool {
        true
    }
    /// A 32-bit immediate, sign-extended for the 64-bit forms, what every immediate form takes.
    fn fits_arith_imm(wide: bool, imm: u64) -> bool {
        if wide {
            i32::try_from(imm as i64).is_ok()
        } else {
            u32::try_from(imm).is_ok()
        }
    }
    fn fits_logical_imm(wide: bool, bits: u64) -> bool {
        Self::fits_arith_imm(wide, bits)
    }
    fn add_trap_carry(&mut self, rd: Reg, rn: Reg, rm: Reg, carry: Label) {
        self.add(true, rd, rn, rm);
        self.asm.jcc(x64::Cond::B, carry);
    }
    fn add_imm(&mut self, wide: bool, rd: Reg, rn: Reg, imm: u64) {
        self.set(wide, rd, rn);
        if wide {
            self.asm.add_imm(rd, imm as i32);
        } else {
            self.asm.add_imm_w(rd, imm as u32 as i32);
        }
    }
    fn sub_imm(&mut self, wide: bool, rd: Reg, rn: Reg, imm: u64) {
        self.set(wide, rd, rn);
        if wide {
            self.asm.sub_imm(rd, imm as i32);
        } else {
            self.asm.sub_imm_w(rd, imm as u32 as i32);
        }
    }
    fn and_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        self.set(wide, rd, rn);
        if wide {
            self.asm.and_imm(rd, bits as i32);
        } else {
            self.asm.and_imm_w(rd, bits as u32 as i32);
        }
    }
    fn or_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        self.set(wide, rd, rn);
        if wide {
            self.asm.or_imm(rd, bits as i32);
        } else {
            self.asm.or_imm_w(rd, bits as u32 as i32);
        }
    }
    fn xor_imm(&mut self, wide: bool, rd: Reg, rn: Reg, bits: u64) {
        self.set(wide, rd, rn);
        if wide {
            self.asm.xor_imm(rd, bits as i32);
        } else {
            self.asm.xor_imm_w(rd, bits as u32 as i32);
        }
    }
    fn shl_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        self.shift_imm(wide, rd, rn, count, |a, w, d, c| {
            if w {
                a.shl_imm(d, c);
            } else {
                a.shl_imm_w(d, c);
            }
        });
    }
    fn shr_s_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        self.shift_imm(wide, rd, rn, count, |a, w, d, c| {
            if w {
                a.sar_imm(d, c);
            } else {
                a.sar_imm_w(d, c);
            }
        });
    }
    fn shr_u_imm(&mut self, wide: bool, rd: Reg, rn: Reg, count: u32) {
        self.shift_imm(wide, rd, rn, count, |a, w, d, c| {
            if w {
                a.shr_imm(d, c);
            } else {
                a.shr_imm_w(d, c);
            }
        });
    }
    /// `lzcnt` where the processor has it (`rockjumper_jit::features`), else `bsr` and a fix-up.
    ///
    /// A machine without `lzcnt` runs its bytes as `bsr` and answers wrongly.
    fn clz(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rockjumper_jit::features::features().lzcnt {
            if wide {
                self.asm.lzcnt(rd, rn);
            } else {
                self.asm.lzcnt_w(rd, rn);
            }
            return;
        }
        let zero = self.asm.label();
        let done = self.asm.label();
        if wide {
            self.asm.bsr(rd, rn);
        } else {
            self.asm.bsr_w(rd, rn);
        }
        self.asm.jcc(x64::Cond::E, zero);
        if wide {
            self.asm.xor_imm(rd, 63);
        } else {
            self.asm.xor_imm_w(rd, 31);
        }
        self.asm.jmp(done);
        self.asm.bind(zero);
        self.asm.mov_imm32(rd, if wide { 64 } else { 32 });
        self.asm.bind(done);
    }
    /// `tzcnt` where the processor has `BMI1`. `bsf` and a fix-up where not.
    fn ctz(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rockjumper_jit::features::features().bmi1 {
            if wide {
                self.asm.tzcnt(rd, rn);
            } else {
                self.asm.tzcnt_w(rd, rn);
            }
            return;
        }
        let done = self.asm.label();
        if wide {
            self.asm.bsf(rd, rn);
        } else {
            self.asm.bsf_w(rd, rn);
        }
        self.asm.jcc(x64::Cond::Ne, done);
        self.asm.mov_imm32(rd, if wide { 64 } else { 32 });
        self.asm.bind(done);
    }
    /// `popcnt` where the processor has it, else bits counted in a register.
    ///
    /// Pairs, then nibbles, then bytes summed by one multiply.
    fn popcnt(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rockjumper_jit::features::features().popcnt {
            if wide {
                self.asm.popcnt(rd, rn);
            } else {
                self.asm.popcnt_w(rd, rn);
            }
            return;
        }
        // `rn` may be `T1` and `rd` either of `T0` and `T1`, the count is made in `T2` and `T3`,
        // the masks in `T1` once `rn` is read, and `rd` written last.
        let (x, t, mask) = (Self::T2, Self::T3, Self::T1);
        if wide {
            self.asm.mov(x, rn);
        } else {
            self.asm.mov_w(x, rn);
        }
        self.asm.mov(t, x);
        self.asm.shr_imm(t, 1);
        self.asm.load64(mask, 0x5555_5555_5555_5555);
        self.asm.and(t, mask);
        self.asm.sub(x, t);
        self.asm.load64(mask, 0x3333_3333_3333_3333);
        self.asm.mov(t, x);
        self.asm.and(t, mask);
        self.asm.shr_imm(x, 2);
        self.asm.and(x, mask);
        self.asm.add(x, t);
        self.asm.mov(t, x);
        self.asm.shr_imm(t, 4);
        self.asm.add(x, t);
        self.asm.load64(mask, 0x0f0f_0f0f_0f0f_0f0f);
        self.asm.and(x, mask);
        self.asm.load64(mask, 0x0101_0101_0101_0101);
        self.asm.imul(x, mask);
        self.asm.shr_imm(x, 56);
        self.asm.mov(rd, x);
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
        if imm == 0 {
            if wide {
                self.asm.test(rn, rn);
            } else {
                self.asm.test_w(rn, rn);
            }
        } else if wide {
            self.asm.cmp_imm(rn, imm as i32);
        } else {
            self.asm.cmp_imm_w(rn, imm as u32 as i32);
        }
    }
    fn cset(&mut self, rd: Reg, cond: Cond) {
        self.asm.cset_w(rd, x64_cond(cond));
    }
    fn csel(&mut self, _: bool, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        // Always the full register, a 32-bit value is zero-extended already, and a `cmov` that does
        // not move would leave the upper half as it was.
        if rd == rn {
            self.asm.cmov(x64_cond(cond).invert(), rd, rm);
        } else if rd == rm {
            self.asm.cmov(x64_cond(cond), rd, rn);
        } else {
            self.asm.mov(rd, rm);
            self.asm.cmov(x64_cond(cond), rd, rn);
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
        let done = self.asm.label();
        if wide {
            self.asm.test(rm, rm);
        } else {
            self.asm.test_w(rm, rm);
        }
        self.asm.jcc(x64::Cond::E, zero);
        if signed {
            // The one pair that has no answer, the most negative value divided by minus one. The
            // machine faults on it for the remainder as well, where the answer is zero.
            let fine = self.asm.label();
            if wide {
                self.asm.cmp_imm(rm, -1);
            } else {
                self.asm.cmp_imm_w(rm, -1);
            }
            self.asm.jcc(x64::Cond::Ne, fine);
            if remainder {
                self.asm.mov_imm32(rd, 0);
                self.asm.jmp(done);
            } else {
                if wide {
                    self.asm.load64(Self::T0, 1 << 63);
                    self.asm.cmp(rn, Self::T0);
                } else {
                    self.asm.cmp_imm_w(rn, i32::MIN);
                }
                self.asm.jcc(x64::Cond::E, overflow);
            }
            self.asm.bind(fine);
        }
        // The dividend goes through `rax` and the remainder comes out of `rdx`, whatever `rdx` held
        // is kept in `T3`, and an operand that lives in either is read from where it was moved to.
        self.asm.mov(Self::T3, RDX);
        let divisor = if rm == RAX {
            self.asm.mov(Self::T0, rm);
            Self::T0
        } else if rm == RDX {
            Self::T3
        } else {
            rm
        };
        let dividend = if rn == RDX { Self::T3 } else { rn };
        self.set(wide, RAX, dividend);
        match (wide, signed) {
            (true, true) => self.asm.cqo(),
            (false, true) => self.asm.cdq(),
            (_, false) => self.asm.load32(RDX, 0),
        }
        match (wide, signed) {
            (true, true) => self.asm.idiv(divisor),
            (true, false) => self.asm.div(divisor),
            (false, true) => self.asm.idiv_w(divisor),
            (false, false) => self.asm.div_w(divisor),
        }
        self.set(wide, rd, if remainder { RDX } else { RAX });
        if rd != RDX {
            self.asm.mov(RDX, Self::T3);
        }
        self.asm.bind(done);
    }

    fn fadd(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.fthree(
            rd,
            rn,
            rm,
            true,
            if single {
                Assembler::fadd_s
            } else {
                Assembler::fadd
            },
        );
    }
    fn fsub(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.fthree(
            rd,
            rn,
            rm,
            false,
            if single {
                Assembler::fsub_s
            } else {
                Assembler::fsub
            },
        );
    }
    fn fmul(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.fthree(
            rd,
            rn,
            rm,
            true,
            if single {
                Assembler::fmul_s
            } else {
                Assembler::fmul
            },
        );
    }
    fn fdiv(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.fthree(
            rd,
            rn,
            rm,
            false,
            if single {
                Assembler::fdiv_s
            } else {
                Assembler::fdiv
            },
        );
    }
    fn fmin(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.min_max(single, rd, rn, rm, true);
    }
    fn fmax(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        self.min_max(single, rd, rn, rm, false);
    }
    fn fsqrt(&mut self, single: bool, rd: XReg, rn: XReg) {
        if single {
            self.asm.fsqrt_s(rd, rn);
        } else {
            self.asm.fsqrt(rd, rn);
        }
    }
    fn fabs(&mut self, single: bool, rd: XReg, rn: XReg) {
        self.constant(single, if single { 0x7fff_ffff } else { u64::MAX >> 1 });
        self.asm.vmov(rd, rn);
        self.asm.vand(rd, Self::FT2);
    }
    fn fneg(&mut self, single: bool, rd: XReg, rn: XReg) {
        self.constant(single, if single { 0x8000_0000 } else { 1 << 63 });
        self.asm.vmov(rd, rn);
        self.asm.vxor(rd, Self::FT2);
    }
    fn fround(&mut self, single: bool, round: Round, rd: XReg, rn: XReg) {
        let mode = match round {
            Round::Nearest => 0,
            Round::Down => 1,
            Round::Up => 2,
            Round::Zero => 3,
        };
        if single {
            self.asm.fround_s(rd, rn, mode);
        } else {
            self.asm.fround(rd, rn, mode);
        }
    }
    fn fcvt_s_d(&mut self, rd: XReg, rn: XReg) {
        self.asm.fcvt_s_d(rd, rn);
    }
    fn fcvt_d_s(&mut self, rd: XReg, rn: XReg) {
        self.asm.fcvt_d_s(rd, rn);
    }
    fn copysign(&mut self, single: bool, rd: XReg, rn: XReg, rm: XReg) {
        // The sign bit isolated and cleared by shifts, no constant to load.
        if single {
            self.asm.fmov_from_s(Self::T1, rn);
            self.asm.fmov_from_s(Self::T2, rm);
            self.asm.shr_imm_w(Self::T2, 31);
            self.asm.shl_imm_w(Self::T2, 31);
            self.asm.shl_imm_w(Self::T1, 1);
            self.asm.shr_imm_w(Self::T1, 1);
            self.asm.or_w(Self::T1, Self::T2);
            self.asm.fmov_to_s(rd, Self::T1);
        } else {
            self.asm.fmov_from_d(Self::T1, rn);
            self.asm.fmov_from_d(Self::T2, rm);
            self.asm.shr_imm(Self::T2, 63);
            self.asm.shl_imm(Self::T2, 63);
            self.asm.shl_imm(Self::T1, 1);
            self.asm.shr_imm(Self::T1, 1);
            self.asm.or(Self::T1, Self::T2);
            self.asm.fmov_to_d(rd, Self::T1);
        }
    }
    fn int_to_float(&mut self, single: bool, wide: bool, signed: bool, rd: XReg, rn: Reg) {
        let convert = |asm: &mut Assembler, from: Reg, w: bool| {
            if single {
                asm.scvtf_s(rd, from, w);
            } else {
                asm.scvtf(rd, from, w);
            }
        };
        if signed {
            convert(&mut self.asm, rn, wide);
        } else if !wide {
            // A 32-bit value is zero-extended already, a 64-bit signed conversion is exact.
            convert(&mut self.asm, rn, true);
        } else {
            // Past the signed range, the value halved with its low bit kept (so the rounding
            // is right), converted, and doubled.
            let big = self.asm.label();
            let done = self.asm.label();
            self.asm.test(rn, rn);
            self.asm.jcc(x64::Cond::S, big);
            convert(&mut self.asm, rn, true);
            self.asm.jmp(done);
            self.asm.bind(big);
            self.asm.mov(Self::T0, rn);
            self.asm.shr_imm(Self::T0, 1);
            self.asm.mov(Self::T2, rn);
            self.asm.and_imm(Self::T2, 1);
            self.asm.or(Self::T0, Self::T2);
            convert(&mut self.asm, Self::T0, true);
            if single {
                self.asm.fadd_s(rd, rd);
            } else {
                self.asm.fadd(rd, rd);
            }
            self.asm.bind(done);
        }
    }
    fn float_to_int_sat(&mut self, single: bool, wide: bool, signed: bool, rd: Reg, rn: XReg) {
        self.float_to_int(single, wide, signed, rd, rn, Outcome::Saturate);
    }
    fn float_to_int_trapping(
        &mut self,
        single: bool,
        wide: bool,
        signed: bool,
        rd: Reg,
        rn: XReg,
        invalid: Label,
        overflow: Label,
    ) {
        self.float_to_int(
            single,
            wide,
            signed,
            rd,
            rn,
            Outcome::Trap { invalid, overflow },
        );
    }
    fn fcmp_set(&mut self, single: bool, rd: Reg, rn: XReg, rm: XReg, cond: FCond) {
        self.fcmp(single, rn, rm, cond);
        match cond {
            // Equal is equal and ordered, and not-equal is either.
            FCond::Eq => {
                self.asm.cset_w(rd, x64::Cond::E);
                self.asm.cset_w(Self::T1, x64::Cond::Np);
                self.asm.and_w(rd, Self::T1);
            }
            FCond::Ne => {
                self.asm.cset_w(rd, x64::Cond::Ne);
                self.asm.cset_w(Self::T1, x64::Cond::P);
                self.asm.or_w(rd, Self::T1);
            }
            FCond::Gt | FCond::Lt => self.asm.cset_w(rd, x64::Cond::A),
            FCond::Ge | FCond::Le => self.asm.cset_w(rd, x64::Cond::Ae),
        }
    }
    fn fcmp(&mut self, single: bool, rn: XReg, rm: XReg, cond: FCond) {
        if swapped(cond) {
            self.compare(single, rm, rn);
        } else {
            self.compare(single, rn, rm);
        }
    }
    fn b_fcond(&mut self, cond: FCond, negate: bool, label: Label) {
        match (cond, negate) {
            (FCond::Eq, false) | (FCond::Ne, true) => {
                let skip = self.asm.label();
                self.asm.jcc(x64::Cond::P, skip);
                self.asm.jcc(x64::Cond::E, label);
                self.asm.bind(skip);
            }
            (FCond::Eq, true) | (FCond::Ne, false) => {
                self.asm.jcc(x64::Cond::P, label);
                self.asm.jcc(x64::Cond::Ne, label);
            }
            (FCond::Gt | FCond::Lt, false) => self.asm.jcc(x64::Cond::A, label),
            (FCond::Gt | FCond::Lt, true) => self.asm.jcc(x64::Cond::Be, label),
            (FCond::Ge | FCond::Le, false) => self.asm.jcc(x64::Cond::Ae, label),
            (FCond::Ge | FCond::Le, true) => self.asm.jcc(x64::Cond::B, label),
        }
    }
    fn fcsel(&mut self, _: bool, rd: XReg, rn: XReg, rm: XReg, cond: Cond) {
        self.vcsel(rd, rn, rm, cond);
    }
    fn vcsel(&mut self, rd: XReg, rn: XReg, rm: XReg, cond: Cond) {
        let other = self.asm.label();
        let done = self.asm.label();
        self.asm.jcc(x64_cond(cond).invert(), other);
        self.asm.vmov(rd, rn);
        self.asm.jmp(done);
        self.asm.bind(other);
        self.asm.vmov(rd, rm);
        self.asm.bind(done);
    }

    // The JIT crate's sequences (`rockjumper_jit::vector_x64`), as the optimizing tier writes them.
    fn v_bin(&mut self, op: VBin, size: u32, rd: XReg, rn: XReg, rm: XReg) {
        vector_x64::bin(
            &mut self.asm,
            op,
            size,
            rd,
            rn,
            rm,
            Self::vector_scratch(RAX),
        );
    }
    fn v_un(&mut self, op: VUn, size: u32, rd: XReg, rn: XReg) {
        vector_x64::un(&mut self.asm, op, size, rd, rn, Self::vector_scratch(RAX));
    }
    fn v_shift(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: XReg,
        rn: XReg,
        count: Reg,
    ) {
        vector_x64::shift(
            &mut self.asm,
            size,
            arithmetic,
            right,
            rd,
            rn,
            count,
            Self::vector_scratch(count),
        );
    }
    fn v_shift_by(
        &mut self,
        size: u32,
        arithmetic: bool,
        right: bool,
        rd: XReg,
        rn: XReg,
        count: u32,
    ) {
        vector_x64::shift_by(
            &mut self.asm,
            size,
            arithmetic,
            right,
            rd,
            rn,
            count,
            Self::vector_scratch(RAX),
        );
    }
    fn v_splat(&mut self, size: u32, rd: XReg, rn: Reg) {
        vector_x64::splat(&mut self.asm, size, rd, rn, Self::vector_scratch(rn));
    }
    fn v_splat_f(&mut self, single: bool, rd: XReg, rn: XReg) {
        vector_x64::splat_f(&mut self.asm, single, rd, rn);
    }
    fn v_extract(&mut self, size: u32, signed: bool, rd: Reg, rn: XReg, lane: u32) {
        vector_x64::extract(&mut self.asm, size, signed, rd, rn, lane);
    }
    fn v_extract_f(&mut self, single: bool, rd: XReg, rn: XReg, lane: u32) {
        vector_x64::extract_f(&mut self.asm, single, rd, rn, lane);
    }
    fn v_replace(&mut self, size: u32, rd: XReg, rn: XReg, lane: u32, value: Reg) {
        vector_x64::replace(&mut self.asm, size, rd, rn, lane, value);
    }
    fn v_replace_f(&mut self, single: bool, rd: XReg, rn: XReg, lane: u32, value: XReg) {
        vector_x64::replace_f(
            &mut self.asm,
            single,
            rd,
            rn,
            lane,
            value,
            Self::vector_scratch(RAX),
        );
    }
    fn v_shuffle(&mut self, rd: XReg, rn: XReg, rm: XReg, mask: Label) {
        vector_x64::shuffle(&mut self.asm, rd, rn, rm, mask, Self::vector_scratch(RAX));
    }
    fn v_bitselect(&mut self, rd: XReg, rn: XReg, rm: XReg, mask: XReg) {
        vector_x64::bitselect(&mut self.asm, rd, rn, rm, mask, Self::vector_scratch(RAX));
    }
    fn v_any_true(&mut self, rd: Reg, rn: XReg) {
        vector_x64::any_true(&mut self.asm, rd, rn);
    }
    fn v_all_true(&mut self, size: u32, rd: Reg, rn: XReg) {
        vector_x64::all_true(&mut self.asm, size, rd, rn, Self::vector_scratch(rd));
    }
    fn v_bitmask(&mut self, size: u32, rd: Reg, rn: XReg, _: Label) {
        vector_x64::bitmask(&mut self.asm, size, rd, rn, Self::vector_scratch(rd));
    }
    fn v_mul64(&mut self, rd: XReg, rn: XReg, rm: XReg) {
        vector_x64::mul64(&mut self.asm, rd, rn, rm, Self::vector_scratch(RAX));
    }

    // As C++ maps sequential consistency onto x86-64, plain loads, `xchg` stores and `lock`ed
    // changes, with a `cmpxchg` loop for the three bitwise ones.
    fn atomic_load(&mut self, bytes: u32, rd: Reg) {
        match bytes {
            1 => self.asm.ldrb(rd, Self::T0, 0),
            2 => self.asm.ldrh(rd, Self::T0, 0),
            4 => self.asm.ldr_w(rd, Self::T0, 0),
            _ => self.asm.ldr(rd, Self::T0, 0),
        }
    }
    fn atomic_store(&mut self, bytes: u32) {
        self.asm.xchg_mem(bytes, Self::T2, Self::T0);
    }
    fn atomic_rmw(&mut self, op: Rmw, bytes: u32) {
        let (old, at, operand) = (Self::T2, Self::T0, Self::T3);
        match op {
            Rmw::Add => {
                self.mov(old, operand);
                self.asm.lock_xadd(bytes, old, at);
            }
            Rmw::Sub => {
                self.zero(old);
                self.sub(true, old, old, operand);
                self.asm.lock_xadd(bytes, old, at);
            }
            Rmw::Exchange => {
                self.mov(old, operand);
                self.asm.xchg_mem(bytes, old, at);
            }
            Rmw::And | Rmw::Or | Rmw::Xor => {
                let new = Self::T1;
                self.atomic_load(bytes, old);
                let again = self.label();
                self.bind(again);
                self.mov(new, old);
                match op {
                    Rmw::And => self.and(true, new, new, operand),
                    Rmw::Or => self.or(true, new, new, operand),
                    _ => self.xor(true, new, new, operand),
                }
                self.asm.lock_cmpxchg(bytes, new, at);
                self.b_cond(Cond::Ne, again);
            }
        }
        self.narrow(bytes, old);
    }
    fn atomic_cmpxchg(&mut self, bytes: u32) {
        self.asm.lock_cmpxchg(bytes, Self::T3, Self::T0);
        // Equal, `rax` still holds the whole expected value. Not, only its low bytes were loaded.
        self.narrow(bytes, Self::T2);
    }
    fn fence(&mut self) {
        self.asm.mfence();
    }

    fn wide_add(&mut self, subtract: bool) {
        if subtract {
            self.asm.sub(Self::T0, Self::T2);
            self.asm.sbb(Self::T1, Self::T3);
        } else {
            self.asm.add(Self::T0, Self::T2);
            self.asm.adc(Self::T1, Self::T3);
        }
    }
    fn wide_mul(&mut self, signed: bool) {
        // The one-operand multiply takes `rax`, which is `T2`, and answers in `rdx:rax`. `rdx` may
        // be a home, so it is kept in `T3` across.
        self.asm.mov(Self::T3, RDX);
        if signed {
            self.asm.imul_wide(Self::T0);
        } else {
            self.asm.mul_wide(Self::T0);
        }
        self.asm.mov(Self::T0, RAX);
        self.asm.mov(Self::T1, RDX);
        self.asm.mov(RDX, Self::T3);
    }
}

impl X64 {
    /// Zero-extends the low `bytes` of `reg`, the rest a narrow `xadd` or `cmpxchg` leaves.
    fn narrow(&mut self, bytes: u32, reg: Reg) {
        match bytes {
            1 => self.and_imm(false, reg, reg, 0xff),
            2 => self.and_imm(false, reg, reg, 0xffff),
            4 => self.mov_w(reg, reg),
            _ => {}
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_shift_by_a_register_keeps_every_register_but_its_destination() {
        const REGS: [Reg; 7] = [R10, R11, RAX, R8, R9, RCX, RDI];
        let value = |at: usize| 0x0123_4567_89ab_cdefu64.rotate_left(7 * at as u32) | 1;
        let mut cases = Vec::new();
        for rd in REGS {
            for rn in REGS {
                for rm in REGS {
                    cases.push((rd, rn, rm));
                }
            }
        }
        // Every case a function of its own, all in one mapping, under Rosetta, mapping and
        // unmapping a page of code per case beside other threads' running code crashed them.
        let mut machine = X64::new();
        let mut entries = Vec::new();
        for &(rd, rn, rm) in &cases {
            entries.push(machine.here());
            // The buffer in `r15`, which the code keeps for its caller.
            machine.asm.push(R15);
            machine.asm.mov(R15, RDI);
            for (at, &reg) in REGS.iter().enumerate() {
                machine.asm.load64(reg, value(at));
            }
            // A small count, unless the count is the value itself.
            if rm != rn {
                machine.asm.load64(rm, 13);
            }
            machine.shl(true, rd, rn, rm);
            for (at, &reg) in REGS.iter().enumerate() {
                machine.asm.str(reg, R15, 8 * at as i32);
            }
            machine.asm.pop(R15);
            machine.asm.ret();
        }
        let bytes = machine.finish().expect("assembled");
        let code = rockjumper_jit::Executable::new(&bytes).expect("executable");
        for (&(rd, rn, rm), &entry) in cases.iter().zip(&entries) {
            let mut out = [0u64; REGS.len()];
            // SAFETY: one of the functions above, which writes `REGS.len()` words to its argument.
            let run: rockjumper_jit::jit_fn!(unsafe fn(*mut u64)) =
                unsafe { std::mem::transmute(code.entry().add(entry)) };
            // SAFETY: `out` holds the `REGS.len()` words the function writes.
            unsafe { run(out.as_mut_ptr()) };
            let value_at = REGS.iter().position(|&reg| reg == rn).unwrap();
            let count = if rm == rn { value(value_at) } else { 13 } & 63;
            for (at, &reg) in REGS.iter().enumerate() {
                let want = if reg == rd {
                    value(value_at) << count
                } else if reg == rm && rm != rn {
                    13
                } else {
                    value(at)
                };
                assert_eq!(out[at], want, "shl {rd:?}, {rn:?}, {rm:?}: {reg:?}");
            }
        }
    }
}
