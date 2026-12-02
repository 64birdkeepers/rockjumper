// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The x86-64 [`Machine`] of the JavaScript tier.
//!
//! The world and the object cage's base take `r15` and `r14`, and `xmm15` is the machine's own
//! scratch (`backend::convention` has the rest). Three-operand operations are built from
//! two-operand ones, a shift's count goes through `cl`, and a float compare reads NaN through the
//! parity bit. Constants load with `mov`, so flags survive them.

use super::machine::{Cond, FReg, Label, Machine, Reg};
use super::x64::{self, Assembler, Cond as C};

const RAX: Reg = Reg(0);
const RCX: Reg = Reg(1);
const RDX: Reg = Reg(2);
const RSP: Reg = Reg(4);
const RSI: Reg = Reg(6);
const RDI: Reg = Reg(7);
const R8: Reg = Reg(8);
const R9: Reg = Reg(9);
const R10: Reg = Reg(10);
const R11: Reg = Reg(11);
const R12: Reg = Reg(12);
const R13: Reg = Reg(13);
const RBP: Reg = Reg(5);
/// The machine's own float scratch.
const XF: FReg = FReg(15);
/// A vector register holding no Wasm body value, beside the convention's two temporaries, `xmm5`.
const VECTOR_SCRATCH: x64::XReg = x64::XReg(5);

pub(crate) struct X64 {
    asm: Assembler,
}

fn r(reg: Reg) -> x64::Reg {
    x64::Reg(reg.0)
}

fn f(reg: FReg) -> x64::XReg {
    x64::XReg(reg.0)
}

fn l(label: Label) -> x64::Label {
    x64::Label::from_raw(label.0)
}

/// The machine's condition for one that a single `jcc`/`setcc`/`cmovcc` answers.
fn simple(c: Cond) -> Option<C> {
    Some(match c {
        Cond::Eq => C::E,
        Cond::Ne => C::Ne,
        Cond::Hs => C::Ae,
        Cond::Lo => C::B,
        Cond::Hi => C::A,
        Cond::Ls => C::Be,
        Cond::Ge => C::Ge,
        Cond::Lt => C::L,
        Cond::Gt => C::G,
        Cond::Le => C::Le,
        Cond::Mi => C::S,
        Cond::Pl => C::Ns,
        Cond::Vs => C::O,
        Cond::Vc => C::No,
        // After `ucomisd`, above and above-or-equal are false for a NaN, their negations true.
        Cond::FGt => C::A,
        Cond::FGe => C::Ae,
        Cond::FNotGt => C::Be,
        Cond::FNotGe => C::B,
        Cond::Unordered => C::P,
        Cond::Ordered => C::Np,
        Cond::FEq | Cond::FNe | Cond::FLt | Cond::FLe | Cond::FNotLt | Cond::FNotLe => return None,
    })
}

/// A compound float condition, as it is when ordered and for a NaN.
fn compound(c: Cond) -> (C, bool) {
    match c {
        Cond::FEq => (C::E, false),
        Cond::FNe => (C::Ne, true),
        Cond::FLt => (C::B, false),
        Cond::FLe => (C::Be, false),
        Cond::FNotLt => (C::Ae, true),
        Cond::FNotLe => (C::A, true),
        _ => unreachable!("a simple condition"),
    }
}

impl X64 {
    /// `clz` (`leading`) or `ctz` by `bsr` or `bsf`, without `lzcnt` or `tzcnt`.
    ///
    /// The highest bit's index becomes the zeros above it, and zero gives the width.
    fn scan_bits(&mut self, wide: bool, leading: bool, rd: Reg, rn: Reg) {
        let (zero, done) = (self.asm.label(), self.asm.label());
        match (leading, wide) {
            (true, true) => self.asm.bsr(r(rd), r(rn)),
            (true, false) => self.asm.bsr_w(r(rd), r(rn)),
            (false, true) => self.asm.bsf(r(rd), r(rn)),
            (false, false) => self.asm.bsf_w(r(rd), r(rn)),
        }
        self.asm.jcc(x64::Cond::E, zero);
        if leading {
            if wide {
                self.asm.xor_imm(r(rd), 63);
            } else {
                self.asm.xor_imm_w(r(rd), 31);
            }
        }
        self.asm.jmp(done);
        self.asm.bind(zero);
        self.asm.mov_imm32(r(rd), if wide { 64 } else { 32 });
        self.asm.bind(done);
    }

    /// `rd = rn op rm` out of a two-operand instruction, where `rd` may be either source.
    fn three(
        &mut self,
        wide: bool,
        rd: Reg,
        rn: Reg,
        rm: Reg,
        commutative: bool,
        op: fn(&mut Assembler, bool, x64::Reg, x64::Reg),
    ) {
        if rd == rn {
            op(&mut self.asm, wide, r(rd), r(rm));
        } else if rd == rm {
            if commutative {
                op(&mut self.asm, wide, r(rd), r(rn));
            } else {
                // Only `sub` comes here, as negate and add, whose flags the emitter never reads.
                if wide {
                    self.asm.neg(r(rd));
                } else {
                    self.asm.neg_w(r(rd));
                }
                if wide {
                    self.asm.add(r(rd), r(rn));
                } else {
                    self.asm.add_w(r(rd), r(rn));
                }
            }
        } else {
            self.set(wide, rd, rn);
            op(&mut self.asm, wide, r(rd), r(rm));
        }
    }

    /// [`Machine::branch_if_bit`] in `T3` alone, by the 32-bit word holding the bit.
    ///
    /// A count is taken modulo the word's size, so neither form asks `cl`. BMI2 shifts the word
    /// down.
    fn branch_if_bit_by(&mut self, shifted: bool, bits: Reg, offset: u32, index: Reg, set: Label) {
        debug_assert!(
            bits != Self::T3 && index != Self::T3,
            "the word is loaded into `T3`"
        );
        self.asm.mov_w(r(Self::T3), r(index));
        self.asm.shr_imm_w(r(Self::T3), 5);
        // The map where it lies past its base, a cage's, off the cage's register, is the load's own
        // displacement, no register holds its address.
        if offset == 0 {
            self.asm.ldr_w_indexed(r(Self::T3), r(bits), r(Self::T3));
        } else {
            self.asm
                .ldr_w_indexed_at(r(Self::T3), r(bits), r(Self::T3), offset as i32);
        }
        if shifted {
            self.asm
                .shift_x(false, Assembler::SHRX, r(Self::T3), r(Self::T3), r(index));
            self.asm.test_imm_w(r(Self::T3), 1);
            self.asm.jcc(C::Ne, l(set));
        } else {
            self.asm.bt_w(r(Self::T3), r(index));
            self.asm.jcc(C::B, l(set));
        }
    }

    /// `rd = rn`, at the width. Nothing where they are the same register.
    fn set(&mut self, wide: bool, rd: Reg, rn: Reg) {
        if rd == rn {
            return;
        }
        if wide {
            self.asm.mov(r(rd), r(rn));
        } else {
            self.asm.mov_w(r(rd), r(rn));
        }
    }

    /// `rd = rn shifted by rm`, by BMI2's three-operand shift where the processor has it.
    ///
    /// Else through `cl`, `rcx` kept in `scratch`. A rotation has no such form and gives `None`.
    fn shift(&mut self, wide: bool, rd: Reg, rn: Reg, rm: Reg, scratch: Reg, (op, by): Shift) {
        if let Some(by) = by
            && crate::native::features::features().bmi2
        {
            self.asm.shift_x(wide, by, r(rd), r(rn), r(rm));
            return;
        }
        if rm == RCX {
            if rd == RCX {
                self.set(wide, scratch, rn);
                op(&mut self.asm, r(scratch));
                self.set(wide, rd, scratch);
            } else {
                self.set(wide, rd, rn);
                op(&mut self.asm, r(rd));
            }
            return;
        }
        self.asm.mov(r(scratch), r(RCX));
        let source = if rn == RCX { scratch } else { rn };
        if rd == RCX {
            self.set(wide, scratch, source);
            self.asm.mov(r(RCX), r(rm));
            op(&mut self.asm, r(scratch));
            self.set(wide, RCX, scratch);
        } else {
            self.asm.mov(r(RCX), r(rm));
            self.set(wide, rd, source);
            op(&mut self.asm, r(rd));
            self.asm.mov(r(RCX), r(scratch));
        }
    }

    /// WebAssembly's division and remainder through `rax` and `rdx`, as the machine divides.
    ///
    /// The allocator keeps both clear (`Convention::takes`). A zero divisor and signed overflow
    /// trap.
    fn divide(&mut self, wide: bool, signed: bool, remainder: bool, rd: Reg, rn: Reg, rm: Reg) {
        debug_assert!(
            [rn, rm].iter().all(|&held| held != RAX && held != RDX),
            "an input in rax or rdx"
        );
        let answer = self.asm.label();
        self.set(wide, RAX, rn);
        if signed && remainder {
            let divide = self.asm.label();
            if wide {
                self.asm.cmp_imm(r(rm), -1);
            } else {
                self.asm.cmp_imm_w(r(rm), -1);
            }
            self.asm.jcc(C::Ne, divide);
            self.asm.mov_imm32(r(RDX), 0);
            self.asm.jmp(answer);
            self.asm.bind(divide);
        }
        match (wide, signed) {
            (true, true) => self.asm.cqo(),
            (false, true) => self.asm.cdq(),
            (_, false) => self.asm.mov_imm32(r(RDX), 0),
        }
        match (wide, signed) {
            (true, true) => self.asm.idiv(r(rm)),
            (true, false) => self.asm.div(r(rm)),
            (false, true) => self.asm.idiv_w(r(rm)),
            (false, false) => self.asm.div_w(r(rm)),
        }
        self.asm.bind(answer);
        self.set(wide, rd, if remainder { RDX } else { RAX });
    }

    /// Frees a scalar instruction's register of what it held, breaking a false dependency.
    ///
    /// `sqrtsd`, `roundsd`, `cvtsd2ss` and `cvtsi2sd` keep their register's upper half.
    fn fresh(&mut self, rd: FReg, rn: FReg) {
        if rd != rn {
            self.asm.vzero(f(rd));
        }
    }

    /// A float constant's `bits` into `XF`, through `T3`.
    fn float_constant(&mut self, single: bool, bits: u64) {
        self.asm.load64(r(Self::T3), bits);
        if single {
            self.asm.fmov_to_s(f(XF), r(Self::T3));
        } else {
            self.asm.fmov_to_d(f(XF), r(Self::T3));
        }
    }

    fn float_compare(&mut self, single: bool, rn: FReg, rm: FReg) {
        if single {
            self.asm.fcmp_s(f(rn), f(rm));
        } else {
            self.asm.fcmp(f(rn), f(rm));
        }
    }

    /// `trunc_sat`, a float to an integer, NaN zero and out-of-range the nearest end.
    ///
    /// As arm64's conversion does by itself, the range checked in `XF` before `cvttsd2si`.
    fn truncate(&mut self, single: bool, wide: bool, signed: bool, rd: Reg, rn: FReg) {
        debug_assert!(
            rn != Self::FT1 && rn != XF,
            "the operand in a scratch register"
        );
        // A power of two's bits, built from its exponent.
        let power = |n: i32| {
            if single {
                ((n + 127) as u64) << 23
            } else {
                ((n + 1023) as u64) << 52
            }
        };
        let sign = if single { 0x8000_0000 } else { 1 << 63 };
        let (t, done, nan, low, high) = (
            Self::FT1,
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        if single {
            self.asm.fround_s(f(t), f(rn), 3);
        } else {
            self.asm.fround(f(t), f(rn), 3);
        }
        self.float_compare(single, rn, rn);
        self.asm.jcc(C::P, nan);
        let magnitude = match (wide, signed) {
            (false, true) => 31,
            (false, false) => 32,
            (true, true) => 63,
            (true, false) => 64,
        };
        if signed {
            self.float_constant(single, power(magnitude) | sign);
        } else {
            self.asm.vzero(f(XF));
        }
        self.float_compare(single, t, XF);
        self.asm.jcc(C::B, low);
        self.float_constant(single, power(magnitude));
        self.float_compare(single, t, XF);
        self.asm.jcc(C::Ae, high);
        let convert = |asm: &mut Assembler, w: bool| {
            if single {
                asm.fcvtzs_s(r(rd), f(t), w);
            } else {
                asm.fcvtzs(r(rd), f(t), w);
            }
        };
        if signed || !wide {
            // An unsigned 32-bit value is in the signed 64-bit range, converted whole.
            convert(&mut self.asm, wide || !signed);
        } else {
            let small = self.asm.label();
            self.float_constant(single, power(63));
            self.float_compare(single, t, XF);
            self.asm.jcc(C::B, small);
            if single {
                self.asm.fsub_s(f(t), f(XF));
            } else {
                self.asm.fsub(f(t), f(XF));
            }
            convert(&mut self.asm, true);
            self.asm.load64(r(Self::T3), 1 << 63);
            self.asm.or(r(rd), r(Self::T3));
            self.asm.jmp(done);
            self.asm.bind(small);
            convert(&mut self.asm, true);
        }
        self.asm.jmp(done);
        self.asm.bind(low);
        match (wide, signed) {
            (false, true) => self.asm.mov_imm32(r(rd), 1 << 31),
            (true, true) => self.asm.load64(r(rd), 1 << 63),
            _ => self.asm.mov_imm32(r(rd), 0),
        }
        self.asm.jmp(done);
        self.asm.bind(high);
        match (wide, signed) {
            (false, true) => self.asm.mov_imm32(r(rd), i32::MAX as u32),
            (false, false) => self.asm.mov_imm32(r(rd), u32::MAX),
            (true, true) => self.asm.load64(r(rd), i64::MAX as u64),
            (true, false) => self.asm.load64(r(rd), u64::MAX),
        }
        self.asm.jmp(done);
        self.asm.bind(nan);
        self.asm.mov_imm32(r(rd), 0);
        self.asm.bind(done);
    }

    /// An unsigned 64-bit integer to a float.
    ///
    /// Past `2^63` it is halved with its low bit kept, converted and doubled.
    fn convert_unsigned(&mut self, single: bool, rd: FReg, rn: Reg) {
        let (big, done) = (self.asm.label(), self.asm.label());
        let convert = |asm: &mut Assembler, from: Reg| {
            if single {
                asm.scvtf_s(f(rd), r(from), true);
            } else {
                asm.scvtf(f(rd), r(from), true);
            }
        };
        self.asm.test(r(rn), r(rn));
        self.asm.jcc(C::S, big);
        convert(&mut self.asm, rn);
        self.asm.jmp(done);
        self.asm.bind(big);
        // In `T3` alone, the bit the shift drops is its carry, put back where it was set.
        let even = self.asm.label();
        self.asm.mov(r(Self::T3), r(rn));
        self.asm.shr_imm(r(Self::T3), 1);
        self.asm.jcc(C::Ae, even);
        self.asm.or_imm(r(Self::T3), 1);
        self.asm.bind(even);
        convert(&mut self.asm, Self::T3);
        if single {
            self.asm.fadd_s(f(rd), f(rd));
        } else {
            self.asm.fadd(f(rd), f(rd));
        }
        self.asm.bind(done);
    }

    /// WebAssembly's `min` and `max` of either width, by [`X64::min_max`]'s shared rules.
    fn wasm_min_max(&mut self, single: bool, rd: FReg, rn: FReg, rm: FReg, min: bool) {
        if !single {
            return self.min_max(rd, rn, rm, min);
        }
        let (nan, same, done) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.fcmp_s(f(rn), f(rm));
        self.asm.jcc(C::P, nan);
        self.asm.jcc(C::E, same);
        self.asm.vmov(f(XF), f(rn));
        if min {
            self.asm.fmin_raw_s(f(XF), f(rm));
        } else {
            self.asm.fmax_raw_s(f(XF), f(rm));
        }
        self.asm.jmp(done);
        self.asm.bind(same);
        self.asm.vmov(f(XF), f(rn));
        if min {
            self.asm.vor(f(XF), f(rm));
        } else {
            self.asm.vand(f(XF), f(rm));
        }
        self.asm.jmp(done);
        self.asm.bind(nan);
        self.asm.vmov(f(XF), f(rn));
        self.asm.fadd_s(f(XF), f(rm));
        self.asm.bind(done);
        self.asm.vmov(f(rd), f(XF));
    }

    /// `rd = rn op rm` for the floats, through `XF` where `rd` is a non-commutative right operand.
    fn fthree(
        &mut self,
        rd: FReg,
        rn: FReg,
        rm: FReg,
        commutative: bool,
        op: fn(&mut Assembler, x64::XReg, x64::XReg),
    ) {
        if rd == rn {
            op(&mut self.asm, f(rd), f(rm));
        } else if rd == rm {
            if commutative {
                op(&mut self.asm, f(rd), f(rn));
            } else {
                self.asm.vmov(f(XF), f(rn));
                op(&mut self.asm, f(XF), f(rm));
                self.asm.vmov(f(rd), f(XF));
            }
        } else {
            self.asm.vmov(f(rd), f(rn));
            op(&mut self.asm, f(rd), f(rm));
        }
    }

    /// The flags of bit `bit` of `reg`, and the condition that says it is clear.
    fn bit_test(&mut self, reg: Reg, bit: u32) -> C {
        debug_assert!(bit < 64, "a bit of a register");
        // A word's sign is the sign flag of the word tested against itself, without a mask.
        if bit == 31 {
            self.asm.test_w(r(reg), r(reg));
            C::Ns
        } else if bit < 32 {
            self.asm.test_imm_w(r(reg), (1u32 << bit) as i32);
            C::E
        } else {
            self.asm.bt_imm(r(reg), bit as u8);
            C::Ae
        }
    }

    /// `min` and `max` as JavaScript has them, from `minsd` and `maxsd`.
    ///
    /// Equal operands combine their bits to pick the right zero, and a NaN propagates by an add.
    fn min_max(&mut self, rd: FReg, rn: FReg, rm: FReg, min: bool) {
        let nan = self.asm.label();
        let same = self.asm.label();
        let done = self.asm.label();
        self.asm.fcmp(f(rn), f(rm));
        self.asm.jcc(C::P, nan);
        self.asm.jcc(C::E, same);
        self.asm.vmov(f(XF), f(rn));
        if min {
            self.asm.fmin_raw(f(XF), f(rm));
        } else {
            self.asm.fmax_raw(f(XF), f(rm));
        }
        self.asm.jmp(done);
        self.asm.bind(same);
        self.asm.vmov(f(XF), f(rn));
        if min {
            self.asm.vor(f(XF), f(rm));
        } else {
            self.asm.vand(f(XF), f(rm));
        }
        self.asm.jmp(done);
        self.asm.bind(nan);
        self.asm.vmov(f(XF), f(rn));
        self.asm.fadd(f(XF), f(rm));
        self.asm.bind(done);
        self.asm.vmov(f(rd), f(XF));
    }
}

/// A shift through `cl`, or by BMI2's three-operand form.
///
/// See [`Assembler::shift_x`], which rotations lack.
type Shift = (fn(&mut Assembler, x64::Reg), Option<u8>);

impl Machine for X64 {
    const T0: Reg = R10;
    const T1: Reg = R11;
    /// Not the return register, which the emitter still reads after a call.
    const T2: Reg = R12;
    const T3: Reg = R9;
    const T4: Reg = R8;
    /// A callee-saved register as scratch, every caller-saved one having a part.
    ///
    /// Not `r15`, the world's register ([`Convention::JS_WORLD`]).
    ///
    /// [`Convention::JS_WORLD`]: crate::backend::convention::Convention::JS_WORLD
    const T5: Reg = R13;
    const FT0: FReg = FReg(0);
    const FT1: FReg = FReg(1);
    const SP: Reg = RSP;
    const ARG: &'static [Reg] = &[RDI, RSI, RDX, RCX, R8, R9];
    const RET: Reg = RAX;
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
        Self {
            asm: Assembler::new(),
        }
    }
    fn at(&self) -> u32 {
        self.asm.here()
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
        self.asm.bound_at(l(label))
    }
    fn patch_site(&mut self) -> u32 {
        let at = self.asm.here();
        self.asm.nop5();
        at
    }
    fn jump_bytes(from: u32, to: u32) -> Option<(u64, u8)> {
        // `jmp rel32` reaches ±2 GiB, past any body, so the offset always fits. Checked all the
        // same, so the engine's "refuse, never truncate" contract holds for every machine.
        let rel = i32::try_from(i64::from(to) - i64::from(from) - 5).ok()?;
        Some((0xe9 | u64::from(rel as u32) << 8, 5))
    }
    fn align(&mut self, bytes: u32) {
        while !self.asm.here().is_multiple_of(bytes) {
            self.asm.nop();
        }
    }

    fn mov_from_sp(&mut self, rd: Reg) {
        self.asm.mov(r(rd), r(RSP));
    }

    const FP: Reg = RBP;
    fn push_frame_record(&mut self) {
        self.asm.push(r(RBP));
        self.asm.mov(r(RBP), r(RSP));
    }
    fn pop_frame_record(&mut self) {
        self.asm.mov(r(RSP), r(RBP));
        self.asm.pop(r(RBP));
    }
    fn cmp_sp(&mut self, rn: Reg) {
        self.asm.cmp(r(RSP), r(rn));
    }
    fn mov_to_sp(&mut self, rn: Reg) {
        self.asm.mov(r(RSP), r(rn));
    }
    fn sub_sp(&mut self, bytes: u32) {
        self.asm.sub_imm(r(RSP), bytes as i32);
    }
    fn add_sp(&mut self, bytes: u32) {
        self.asm.add_imm(r(RSP), bytes as i32);
    }
    fn touch(&mut self, base: Reg) {
        self.asm.str_imm(r(base), 0, 0);
    }

    fn b(&mut self, label: Label) {
        self.asm.jmp(l(label));
    }
    fn address_of(&mut self, rd: Reg, label: Label) {
        self.asm.lea_label(r(rd), l(label));
    }
    fn b_cond(&mut self, cond: Cond, label: Label) {
        if let Some(cond) = simple(cond) {
            self.asm.jcc(cond, l(label));
            return;
        }
        let (ordered, for_nan) = compound(cond);
        if for_nan {
            self.asm.jcc(C::P, l(label));
            self.asm.jcc(ordered, l(label));
        } else {
            let skip = self.asm.label();
            self.asm.jcc(C::P, skip);
            self.asm.jcc(ordered, l(label));
            self.asm.bind(skip);
        }
    }
    fn blr(&mut self, reg: Reg) {
        self.asm.call_reg(r(reg));
    }
    fn br(&mut self, reg: Reg) {
        self.asm.jmp_reg(r(reg));
    }
    fn bl(&mut self, label: Label) {
        self.asm.call(l(label));
    }
    fn jump_through(&mut self, index: Reg, scratch: Reg, table: Label) {
        self.asm.lea_label(r(scratch), l(table));
        self.asm.ldrsw_indexed(r(index), r(scratch), r(index));
        self.asm.add(r(scratch), r(index));
        self.asm.jmp_reg(r(scratch));
    }
    fn jump_table(&mut self, table: Label, targets: &[Label]) {
        self.asm.bind(l(table));
        for &target in targets {
            self.asm.table_word(l(target), l(table));
        }
    }
    fn cbz_w(&mut self, reg: Reg, label: Label) {
        self.asm.test_w(r(reg), r(reg));
        self.asm.jcc(C::E, l(label));
    }
    fn cbnz_w(&mut self, reg: Reg, label: Label) {
        self.asm.test_w(r(reg), r(reg));
        self.asm.jcc(C::Ne, l(label));
    }
    fn cbnz(&mut self, reg: Reg, label: Label) {
        self.asm.test(r(reg), r(reg));
        self.asm.jcc(C::Ne, l(label));
    }
    // One bit is tested with a `test` of its mask, as arm64 branches on it, a tag's and the sign
    // among them.
    fn tbz(&mut self, reg: Reg, bit: u32, label: Label) {
        let clear = self.bit_test(reg, bit);
        self.asm.jcc(clear, l(label));
    }
    fn tbnz(&mut self, reg: Reg, bit: u32, label: Label) {
        let clear = self.bit_test(reg, bit);
        self.asm.jcc(clear.invert(), l(label));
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
        self.load64(rd, u64::from(imm) << shift);
    }
    fn movz_w(&mut self, rd: Reg, imm: u16, shift: u32) {
        self.asm.mov_imm32(r(rd), u32::from(imm) << shift);
    }
    fn load32(&mut self, rd: Reg, value: u32) {
        self.asm.mov_imm32(r(rd), value);
    }
    fn load64(&mut self, rd: Reg, value: u64) {
        if u32::try_from(value).is_ok() {
            self.asm.mov_imm32(r(rd), value as u32);
        } else {
            self.asm.load64(r(rd), value);
        }
    }
    fn zero(&mut self, rd: Reg) {
        self.asm.mov_imm32(r(rd), 0);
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
        self.asm.prefetcht0(r(base), offset);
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
    fn store_zero(&mut self, width: u8, base: Reg, offset: i32) {
        self.asm.store_zero(width, r(base), offset);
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
    fn ldr_element(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.asm.ldr_indexed(r(rt), r(base), r(scratch));
    }
    fn str_element(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.asm.str_indexed(r(rt), r(base), r(scratch));
    }
    fn ldrb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldrb_indexed(rt, base, scratch);
    }
    fn ldrsb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldrsb_indexed(rt, base, scratch);
    }
    fn strb_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.strb_indexed(rt, base, scratch);
    }
    fn ldrh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldrh_indexed(rt, base, scratch);
    }
    fn ldrsh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldrsh_indexed(rt, base, scratch);
    }
    fn strh_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.strh_indexed(rt, base, scratch);
    }
    fn ldr_w_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldr_w_indexed(rt, base, scratch);
    }
    fn str_w_word(&mut self, rt: Reg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.str_w_indexed(rt, base, scratch);
    }
    fn ldr_s_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldr_s_indexed(rt, base, scratch);
    }
    fn str_s_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.str_s_indexed(rt, base, scratch);
    }
    fn ldr_d_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.ldr_d_indexed(rt, base, scratch);
    }
    fn str_d_word(&mut self, rt: FReg, base: Reg, index: Reg, scratch: Reg) {
        self.asm.mov_w(r(scratch), r(index));
        self.str_d_indexed(rt, base, scratch);
    }
    fn ldr_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldr_w_indexed(r(rt), r(base), r(index));
    }
    fn ldr_w_granule(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldr_w_granule(r(rt), r(base), r(index));
    }
    fn str_w_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.str_w_indexed(r(rt), r(base), r(index));
    }
    fn ldrh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrh_indexed(r(rt), r(base), r(index));
    }
    fn ldrsh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrsh_w_indexed(r(rt), r(base), r(index));
    }
    fn strh_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.strh_indexed(r(rt), r(base), r(index));
    }
    fn ldrb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrb_indexed(r(rt), r(base), r(index));
    }
    fn ldrsb_indexed(&mut self, rt: Reg, base: Reg, index: Reg) {
        self.asm.ldrsb_w_indexed(r(rt), r(base), r(index));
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
    // No vector instructions for the optimizing Wasm tier here yet (`Backend::optimizing`).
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
        use crate::vector_x64 as v;
        let (d, n, m) = (f(d), f(n), f(m));
        let scratch = v::Scratch {
            v: [f(t1), f(t2), VECTOR_SCRATCH],
            g: r(Self::T3),
        };
        match op {
            Bin(op, size) => v::bin(&mut self.asm, op, u32::from(size), d, n, m, scratch),
            Un(op, size) => v::un(&mut self.asm, op, u32::from(size), d, n, scratch),
            ShiftBy {
                size,
                arithmetic,
                right,
                count,
            } => v::shift_by(
                &mut self.asm,
                u32::from(size),
                arithmetic,
                right,
                d,
                n,
                u32::from(count),
                scratch,
            ),
            // The exclusive or into `t1`, then the rotation of it into `d`, through `t2`.
            RotateRight { count, xor } => {
                let (t1, t2) = (f(t1), f(t2));
                let from = if xor {
                    v::bin(
                        &mut self.asm,
                        crate::vector::VBin::Xor,
                        3,
                        t1,
                        n,
                        m,
                        v::Scratch {
                            v: [VECTOR_SCRATCH, t1, t1],
                            g: r(Self::T3),
                        },
                    );
                    t1
                } else {
                    n
                };
                v::rotate_right(&mut self.asm, d, from, u32::from(count), t2);
            }
            Shift {
                size,
                arithmetic,
                right,
            } => v::shift(
                &mut self.asm,
                u32::from(size),
                arithmetic,
                right,
                d,
                n,
                r(count),
                scratch,
            ),
            // `t1` holds the mask (the lowering's, for arm64's `bsl`).
            BitSelect => v::bitselect(
                &mut self.asm,
                d,
                n,
                m,
                f(t1),
                v::Scratch {
                    v: [f(t2), VECTOR_SCRATCH, VECTOR_SCRATCH],
                    g: r(Self::T3),
                },
            ),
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
        _: FReg,
    ) -> bool {
        use crate::opt::graph::WasmVector::{AllTrue, AnyTrue, Bitmask};
        use crate::vector_x64 as v;
        let scratch = v::Scratch {
            v: [f(t1), VECTOR_SCRATCH, VECTOR_SCRATCH],
            g: r(Self::T3),
        };
        match op {
            AnyTrue => v::any_true(&mut self.asm, r(d), f(n)),
            AllTrue(size) => v::all_true(&mut self.asm, u32::from(size), r(d), f(n), scratch),
            // The lanes' signs straight, `pmovmskb`, `movmskps`, `movmskpd` (the powers the
            // lowering lays down for arm64 are not read).
            Bitmask(size) => v::bitmask(&mut self.asm, u32::from(size), r(d), f(n), scratch),
            _ => return false,
        }
        true
    }
    fn wasm_splat(&mut self, size: u32, d: FReg, n: Reg) -> bool {
        crate::vector_x64::splat(
            &mut self.asm,
            size,
            f(d),
            r(n),
            crate::vector_x64::Scratch {
                v: [VECTOR_SCRATCH; 3],
                g: r(Self::T3),
            },
        );
        true
    }
    fn wasm_extract(&mut self, size: u32, signed: bool, d: Reg, n: FReg, lane: u32) -> bool {
        crate::vector_x64::extract(&mut self.asm, size, signed, r(d), f(n), lane);
        true
    }
    fn wasm_splat_lane(&mut self, size: u32, d: FReg, n: FReg) -> bool {
        crate::vector_x64::splat_f(&mut self.asm, size == 2, f(d), f(n));
        true
    }
    fn wasm_extract_float(&mut self, size: u32, d: FReg, n: FReg, lane: u32) -> bool {
        crate::vector_x64::extract_f(&mut self.asm, size == 2, f(d), f(n), lane);
        true
    }
    /// In place, the lowering has copied the vector into `d`.
    fn wasm_replace(
        &mut self,
        size: u32,
        d: FReg,
        lane: u32,
        value: Reg,
        from: FReg,
        float: bool,
    ) -> bool {
        let scratch = crate::vector_x64::Scratch {
            v: [VECTOR_SCRATCH; 3],
            g: r(Self::T3),
        };
        if float {
            crate::vector_x64::replace_f(
                &mut self.asm,
                size == 2,
                f(d),
                f(d),
                lane,
                f(from),
                scratch,
            );
        } else {
            crate::vector_x64::replace(&mut self.asm, size, f(d), f(d), lane, r(value));
        }
        true
    }
    /// `tbl`'s meaning by `pshufb`, of one table or two in adjacent registers.
    ///
    /// Indices are saturated so each table's lanes select within it and others read zero.
    fn wasm_table(&mut self, d: FReg, table: FReg, mask: FReg, two: bool) -> bool {
        use crate::vector_x64 as v;
        const PSHUFB: &[u8] = &[0x0f, 0x38, 0x00];
        let (d, table, mask) = (f(d), f(table), f(mask));
        if !two {
            self.asm.vmov(d, table);
            self.asm.p66(PSHUFB, d, mask);
            return true;
        }
        let second = x64::XReg(table.0 + 1);
        v::splat32(&mut self.asm, f(XF), r(Self::T3), 0x7070_7070);
        self.asm.p66(&[0x0f, 0xdc], f(XF), mask);
        v::splat32(&mut self.asm, mask, r(Self::T3), 0x8080_8080);
        self.asm.p66(&[0x0f, 0xef], mask, f(XF));
        self.asm.p66(PSHUFB, table, f(XF));
        self.asm.p66(PSHUFB, second, mask);
        self.asm.p66(&[0x0f, 0xeb], table, second);
        self.asm.vmov(d, table);
        true
    }
    fn wasm_indexes(offset: u32) -> bool {
        i32::try_from(offset).is_ok()
    }
    const WIDENS_BY_MOVE: bool = true;
    /// The index's low word into `T3`, then the access at base, index and offset.
    fn wasm_indexed(
        &mut self,
        access: crate::opt::graph::WasmAccess,
        store: bool,
        float: bool,
        rt: u8,
        base: Reg,
        (index, whole): (Reg, bool),
        offset: u32,
    ) -> bool {
        use crate::opt::graph::WasmAccess::{
            Byte, Double, Half, Long, SignedByte, SignedByteLong, SignedHalf, SignedHalfLong,
            Single, Vector, VectorLow32, VectorLow64,
        };
        let Ok(disp) = i32::try_from(offset) else {
            return false;
        };
        let bytes = matches!(access, Byte | SignedByte | SignedByteLong);
        let halves = matches!(access, Half | SignedHalf | SignedHalfLong);
        let (prefix, w, opcode): (Option<u8>, bool, &[u8]) = match (float, store) {
            // Loads zero-extend. A signed one is widened after (`Lowering::wasm_widened`).
            (false, false) if bytes => (None, false, &[0x0f, 0xb6]),
            (false, false) if halves => (None, false, &[0x0f, 0xb7]),
            (false, false) => (None, access == Long, &[0x8b]),
            (false, true) if bytes => (None, false, &[0x88]),
            (false, true) if halves => (Some(0x66), false, &[0x89]),
            (false, true) => (None, access == Long, &[0x89]),
            (true, false) => match access {
                Single | VectorLow32 => (Some(0xf3), false, &[0x0f, 0x10]),
                Double | VectorLow64 => (Some(0xf2), false, &[0x0f, 0x10]),
                Vector => (Some(0xf3), false, &[0x0f, 0x6f]),
                _ => return false,
            },
            (true, true) => match access {
                Single => (Some(0xf3), false, &[0x0f, 0x11]),
                Double => (Some(0xf2), false, &[0x0f, 0x11]),
                Vector => (Some(0xf3), false, &[0x0f, 0x7f]),
                _ => return false,
            },
        };
        let (base, index) = (r(base), r(index));
        let widened = if whole {
            index
        } else {
            self.asm.mov_w(r(Self::T3), index);
            r(Self::T3)
        };
        if store && !float && rt == 31 {
            let width = if bytes {
                1
            } else if halves {
                2
            } else if access == Long {
                8
            } else {
                4
            };
            self.asm.store_zero_indexed(width, base, widened, disp);
        } else {
            self.asm
                .at_indexed(prefix, w, bytes && store, opcode, rt, base, widened, disp);
        }
        true
    }
    fn wasm_shuffle(&mut self, d: FReg, a: FReg, b: FReg, lanes: [u8; 16]) -> bool {
        crate::vector_x64::shuffle_doublewords(&mut self.asm, f(d), f(a), f(b), lanes, f(XF))
    }
    fn wasm_vector_literal(&mut self, rd: FReg, label: Label) -> bool {
        self.asm.ldr_q_label(f(rd), l(label));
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
        self.branch_if_bit_by(
            crate::native::features::features().bmi2,
            bits,
            0,
            index,
            set,
        );
    }
    fn branch_if_bit_at(&mut self, base: Reg, offset: u32, index: Reg, set: Label) {
        self.branch_if_bit_by(
            crate::native::features::features().bmi2,
            base,
            offset,
            index,
            set,
        );
    }
    const MAP_TEMPS: &'static [Reg] = &[Self::T3];
    /// The write barrier's slow path in `T3`, `T2` kept on the stack for the mask.
    ///
    /// Marks the block's dirty byte, then sets the written bit by `bts`.
    fn mark_written_at(&mut self, base: Reg, handle: Reg) {
        debug_assert!(
            base != Self::T3 && handle != Self::T3,
            "the word's index is made in `T3`"
        );
        self.asm.mov_w(r(Self::T3), r(handle));
        self.asm
            .shr_imm_w(r(Self::T3), crate::layout::CAGE_BLOCK_SHIFT as u8);
        self.asm
            .store_byte_indexed(r(base), r(Self::T3), crate::layout::CAGE_DIRTY as i32, 1);
        // The handle before `T2` is parked, it may be the register the handle is in.
        self.asm.mov_w(r(Self::T3), r(handle));
        self.asm.push(r(Self::T2));
        self.asm.mov_imm32(r(Self::T2), 0);
        self.asm.bts_w(r(Self::T2), r(Self::T3));
        self.asm.shr_imm_w(r(Self::T3), 5);
        self.asm.or_w_indexed_at(
            r(Self::T2),
            r(base),
            r(Self::T3),
            crate::layout::CAGE_WRITTEN as i32,
        );
        self.asm.pop(r(Self::T2));
    }

    fn set_bit(&mut self, bits: Reg, index: Reg) {
        self.asm.mov_w(r(Self::T3), r(index));
        self.asm.shr_imm(r(Self::T3), 6);
        self.asm.shl_imm(r(Self::T3), 3);
        self.asm.add(r(bits), r(Self::T3));
        self.asm.mov(r(Self::T3), r(RCX));
        self.asm.mov_w(r(RCX), r(index));
        self.asm.mov_imm32(r(Self::T2), 1);
        self.asm.shl_cl(r(Self::T2));
        self.asm.mov(r(RCX), r(Self::T3));
        self.asm.ldr(r(Self::T3), r(bits), 0);
        self.asm.or(r(Self::T3), r(Self::T2));
        self.asm.str(r(Self::T3), r(bits), 0);
    }

    fn add(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(true, rd, rn, rm, true, |a, w, d, n| {
            if w { a.add(d, n) } else { a.add_w(d, n) }
        });
    }
    fn add_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, true, |a, w, d, n| {
            if w { a.add(d, n) } else { a.add_w(d, n) }
        });
    }
    fn sub(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(true, rd, rn, rm, false, |a, w, d, n| {
            if w { a.sub(d, n) } else { a.sub_w(d, n) }
        });
    }
    fn sub_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, false, |a, w, d, n| {
            if w { a.sub(d, n) } else { a.sub_w(d, n) }
        });
    }
    fn add_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.set(true, rd, rn);
        self.asm.add_imm(r(rd), imm as i32);
    }
    fn add_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.set(false, rd, rn);
        self.asm.add_imm_w(r(rd), imm as i32);
    }
    fn sub_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.set(true, rd, rn);
        self.asm.sub_imm(r(rd), imm as i32);
    }
    fn sub_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.set(false, rd, rn);
        self.asm.sub_imm_w(r(rd), imm as i32);
    }
    fn adds_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.add_w(rd, rn, rm);
    }
    fn subs_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        debug_assert!(
            rd != rm || rd == rn,
            "a flag-reading subtraction whose destination is its right operand"
        );
        self.sub_w(rd, rn, rm);
    }
    fn subs_imm(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.set(true, rd, rn);
        self.asm.sub_imm(r(rd), imm as i32);
    }
    // The flags an `add` or a `sub` sets are the overflow the caller branches on.
    fn adds_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.add_imm_w(rd, rn, imm);
    }
    fn subs_imm_w(&mut self, rd: Reg, rn: Reg, imm: u32) {
        self.sub_imm_w(rd, rn, imm);
    }
    fn cmp_upper_word(&mut self, scratch: Reg, value: Reg, upper: u32) {
        self.set(true, scratch, value);
        self.asm.shr_imm(r(scratch), 32);
        self.asm.cmp_imm_w(r(scratch), upper as i32);
    }
    /// A `lea` where the shift is an addressing scale, else a shift and an add.
    fn add_shifted(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        if shift <= 3 {
            self.asm.lea_indexed(r(rd), r(rn), r(rm), 1 << shift);
            return;
        }
        if rd != rn {
            self.set(true, rd, rm);
            self.asm.shl_imm(r(rd), shift as u8);
            self.asm.add(r(rd), r(rn));
            return;
        }
        // The base is the destination, the shifted index in a register borrowed through the
        // machine's float scratch, as `add_uxtw` borrows one.
        let borrowed = if rd == Self::T2 { Self::T3 } else { Self::T2 };
        self.asm.fmov_to_d(f(XF), r(borrowed));
        self.set(true, borrowed, rm);
        self.asm.shl_imm(r(borrowed), shift as u8);
        self.asm.add(r(rd), r(borrowed));
        self.asm.fmov_from_d(r(borrowed), f(XF));
    }
    /// Widens the index first, into `rd` where the base is elsewhere, writing nothing else.
    ///
    /// Where the base is `rd`, a borrowed register holds the widened index.
    fn add_uxtw(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u32) {
        if rd != rn {
            self.asm.mov_w(r(rd), r(rm));
            self.asm.lea_indexed(r(rd), r(rn), r(rd), 1 << shift);
            return;
        }
        let borrowed = if rd == Self::T2 { Self::T3 } else { Self::T2 };
        self.asm.fmov_to_d(f(XF), r(borrowed));
        self.asm.mov_w(r(borrowed), r(rm));
        self.asm.lea_indexed(r(rd), r(rn), r(borrowed), 1 << shift);
        self.asm.fmov_from_d(r(borrowed), f(XF));
    }
    fn and_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, true, |a, w, d, n| {
            if w { a.and(d, n) } else { a.and_w(d, n) }
        });
    }
    /// An `or` with a sign-extended 32-bit immediate, a larger mask refused for the caller.
    fn orr_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        if let Ok(small) = i32::try_from(mask as i64) {
            self.set(true, rd, rn);
            self.asm.or_imm(r(rd), small);
        } else if rd != rn {
            self.asm.load64(r(rd), mask);
            self.asm.or(r(rd), r(rn));
        } else {
            return None;
        }
        Some(())
    }
    fn and_imm(&mut self, rd: Reg, rn: Reg, mask: u64) -> Option<()> {
        if let Ok(small) = i32::try_from(mask as i64) {
            self.set(true, rd, rn);
            self.asm.and_imm(r(rd), small);
        } else if mask == u64::from(u32::MAX) {
            self.asm.mov_w(r(rd), r(rn));
        } else if mask.leading_zeros() == 0 && (mask.trailing_zeros() + mask.count_ones()) == 64 {
            // A run of ones at the top, shift the rest out and back.
            let below = mask.trailing_zeros() as u8;
            self.set(true, rd, rn);
            self.asm.shr_imm(r(rd), below);
            self.asm.shl_imm(r(rd), below);
        } else if mask.trailing_zeros() == 0 && (mask.leading_zeros() + mask.count_ones()) == 64 {
            let above = mask.leading_zeros() as u8;
            self.set(true, rd, rn);
            self.asm.shl_imm(r(rd), above);
            self.asm.shr_imm(r(rd), above);
        } else if rd != rn {
            self.asm.load64(r(rd), mask);
            self.asm.and(r(rd), r(rn));
        } else {
            return None;
        }
        Some(())
    }
    fn orr(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(true, rd, rn, rm, true, |a, w, d, n| {
            if w { a.or(d, n) } else { a.or_w(d, n) }
        });
    }
    fn orr_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, true, |a, w, d, n| {
            if w { a.or(d, n) } else { a.or_w(d, n) }
        });
    }
    fn eor_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, true, |a, w, d, n| {
            if w { a.xor(d, n) } else { a.xor_w(d, n) }
        });
    }
    fn eor(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(true, rd, rn, rm, true, |a, w, d, n| {
            if w { a.xor(d, n) } else { a.xor_w(d, n) }
        });
    }
    fn lsl_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.shift(
            false,
            rd,
            rn,
            rm,
            scratch,
            (Assembler::shl_cl_w, Some(Assembler::SHLX)),
        );
    }
    fn lsr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.shift(
            false,
            rd,
            rn,
            rm,
            scratch,
            (Assembler::shr_cl_w, Some(Assembler::SHRX)),
        );
    }
    fn lsr(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.shift(
            true,
            rd,
            rn,
            rm,
            scratch,
            (Assembler::shr_cl, Some(Assembler::SHRX)),
        );
    }
    fn asr_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.shift(
            false,
            rd,
            rn,
            rm,
            scratch,
            (Assembler::sar_cl_w, Some(Assembler::SARX)),
        );
    }
    fn lsl_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(true, rd, rn);
        self.asm.shl_imm(r(rd), shift as u8);
    }
    fn lsr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(true, rd, rn);
        self.asm.shr_imm(r(rd), shift as u8);
    }
    fn asr_imm(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(true, rd, rn);
        self.asm.sar_imm(r(rd), shift as u8);
    }
    fn lsl_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(false, rd, rn);
        self.asm.shl_imm_w(r(rd), shift as u8);
    }
    fn lsr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(false, rd, rn);
        self.asm.shr_imm_w(r(rd), shift as u8);
    }
    fn asr_imm_w(&mut self, rd: Reg, rn: Reg, shift: u32) {
        self.set(false, rd, rn);
        self.asm.sar_imm_w(r(rd), shift as u8);
    }
    // Any thirty-two-bit mask is an immediate here, where arm64 takes only its repeating patterns.
    fn and_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.set(false, rd, rn);
        self.asm.and_imm_w(r(rd), mask as i32);
        Some(())
    }
    fn orr_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.set(false, rd, rn);
        self.asm.or_imm_w(r(rd), mask as i32);
        Some(())
    }
    fn eor_imm_w(&mut self, rd: Reg, rn: Reg, mask: u32) -> Option<()> {
        self.set(false, rd, rn);
        self.asm.xor_imm_w(r(rd), mask as i32);
        Some(())
    }
    /// Three instructions for arm64's one, keeping the addend when it is the destination.
    fn umaddl(&mut self, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        if rd != rm && rd != ra {
            self.asm.mov_w(r(rd), r(rn));
            self.asm.imul(r(rd), r(rm));
            self.asm.add(r(rd), r(ra));
            return;
        }
        let borrowed = [Self::T0, Self::T1, Self::T2, Self::T3, Self::T4, Self::T5]
            .into_iter()
            .find(|held| ![rd, rn, rm, ra].contains(held))
            .expect("six temporaries and four operands");
        self.asm.fmov_to_d(f(XF), r(borrowed));
        self.asm.mov_w(r(borrowed), r(rn));
        self.asm.imul(r(borrowed), r(rm));
        self.asm.add(r(borrowed), r(ra));
        self.asm.mov(r(rd), r(borrowed));
        self.asm.fmov_from_d(r(borrowed), f(XF));
    }
    fn mul(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(true, rd, rn, rm, true, |a, _, d, n| a.imul(d, n));
    }
    fn mul_w(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.three(false, rd, rn, rm, true, |a, _, d, n| a.imul_w(d, n));
    }
    fn smull_check(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        self.asm.sxtw(r(scratch), r(rm));
        self.asm.sxtw(r(rd), r(rn));
        self.asm.imul(r(rd), r(scratch));
        self.asm.sxtw(r(scratch), r(rd));
        self.asm.cmp(r(rd), r(scratch));
    }
    fn rem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        // The dividend goes through `eax`, the remainder out of `edx`, a divisor of minus one
        // answering zero.
        let done = self.asm.label();
        let divide = self.asm.label();
        self.asm.push(r(RDX));
        self.asm.mov_w(r(scratch), r(rm));
        self.asm.mov_w(r(RAX), r(rn));
        self.asm.cmp_imm_w(r(scratch), -1);
        self.asm.jcc(C::Ne, divide);
        self.asm.mov_imm32(r(rd), 0);
        self.asm.jmp(done);
        self.asm.bind(divide);
        self.asm.cdq();
        self.asm.idiv_w(r(scratch));
        self.asm.mov_w(r(rd), r(RDX));
        self.asm.bind(done);
        if rd == RDX {
            self.asm.add_imm(r(RSP), 8);
        } else {
            self.asm.pop(r(RDX));
        }
    }
    fn urem_w(&mut self, rd: Reg, rn: Reg, rm: Reg, scratch: Reg) {
        // As `rem_w`, the dividend through `eax`, zero above it in `edx`, the remainder out of it.
        self.asm.push(r(RDX));
        self.asm.mov_w(r(scratch), r(rm));
        self.asm.mov_w(r(RAX), r(rn));
        self.asm.mov_imm32(r(RDX), 0);
        self.asm.div_w(r(scratch));
        self.asm.mov_w(r(rd), r(RDX));
        if rd == RDX {
            self.asm.add_imm(r(RSP), 8);
        } else {
            self.asm.pop(r(RDX));
        }
    }
    fn rem_w_by(&mut self, rd: Reg, rn: Reg, divisor: u32, t1: Reg, t2: Reg) {
        let (magic, shift) = super::machine::signed_magic(divisor);
        self.asm.mov_imm32(r(t1), magic as u32);
        self.asm.sxtw(r(t1), r(t1));
        self.asm.sxtw(r(t2), r(rn));
        self.asm.imul(r(t2), r(t1));
        self.asm.sar_imm(r(t2), 32);
        if magic < 0 {
            self.asm.add_w(r(t2), r(rn));
        }
        if shift > 0 {
            self.asm.sar_imm_w(r(t2), shift as u8);
        }
        // Truncated toward zero, one more where the quotient is negative.
        self.asm.mov_w(r(t1), r(t2));
        self.asm.shr_imm_w(r(t1), 31);
        self.asm.add_w(r(t2), r(t1));
        self.asm.mov_imm32(r(t1), divisor);
        self.asm.imul_w(r(t2), r(t1));
        self.asm.mov_w(r(rd), r(rn));
        self.asm.sub_w(r(rd), r(t2));
    }
    fn cmp(&mut self, rn: Reg, rm: Reg) {
        self.asm.cmp(r(rn), r(rm));
    }
    fn cmp_w(&mut self, rn: Reg, rm: Reg) {
        self.asm.cmp_w(r(rn), r(rm));
    }
    fn cmp_imm(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm(r(rn), imm as i32);
    }
    fn cmn_imm(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm(r(rn), -(imm as i32));
    }
    fn cmp_imm_w(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm_w(r(rn), imm as i32);
    }
    fn cmn_imm_w(&mut self, rn: Reg, imm: u32) {
        self.asm.cmp_imm_w(r(rn), -(imm as i32));
    }
    fn compare_immediate(imm: u32) -> bool {
        i32::try_from(imm).is_ok()
    }
    fn tst_imm_w(&mut self, rn: Reg, mask: u32) -> Option<()> {
        self.asm.test_imm_w(r(rn), mask as i32);
        Some(())
    }
    fn cmp_zero_w(&mut self, rn: Reg) {
        self.asm.test_w(r(rn), r(rn));
    }
    fn cmp_w_unless_equal(&mut self, rn: Reg, rm: Reg, scratch: Reg) {
        // `scratch` is `rm` where the flags say equal and `rn` otherwise, equal to `rm` either
        // where it already was or where `rn` is. Neither move touches the flags.
        self.asm.mov_w(r(scratch), r(rn));
        self.asm.cmov_w(C::E, r(scratch), r(rm));
        self.asm.cmp_w(r(scratch), r(rm));
    }
    fn csel(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        if let Some(simple) = simple(cond) {
            // The whole register, a 32-bit value is zero-extended already.
            if rd == rn {
                self.asm.cmov(simple.invert(), r(rd), r(rm));
            } else if rd == rm {
                self.asm.cmov(simple, r(rd), r(rn));
            } else {
                self.asm.mov(r(rd), r(rm));
                self.asm.cmov(simple, r(rd), r(rn));
            }
            return;
        }
        let other = self.asm.label();
        let done = self.asm.label();
        self.b_cond(cond.invert(), Label(other.raw()));
        self.asm.mov(r(rd), r(rn));
        self.asm.jmp(done);
        self.asm.bind(other);
        self.asm.mov(r(rd), r(rm));
        self.asm.bind(done);
    }
    fn rev(&mut self, rd: Reg, rn: Reg) {
        if rd != rn {
            self.asm.mov(r(rd), r(rn));
        }
        self.asm.bswap(r(rd));
    }
    fn rev_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.mov_w(r(rd), r(rn));
        self.asm.bswap_w(r(rd));
    }
    fn sxtb_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.sxtb_w(r(rd), r(rn));
    }
    fn sxth_w(&mut self, rd: Reg, rn: Reg) {
        self.asm.sxth_w(r(rd), r(rn));
    }
    fn cset_w(&mut self, rd: Reg, cond: Cond) {
        if let Some(simple) = simple(cond) {
            self.asm.cset_w(r(rd), simple);
            return;
        }
        // The NaN answer first, then the ordered one over it unless the compare was unordered.
        let (ordered, for_nan) = compound(cond);
        let skip = self.asm.label();
        self.asm.mov_imm32(r(rd), u32::from(for_nan));
        self.asm.jcc(C::P, skip);
        self.asm.setcc(ordered, r(rd));
        self.asm.bind(skip);
    }

    fn fadd(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(rd, rn, rm, true, Assembler::fadd);
    }
    fn fsub(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(rd, rn, rm, false, Assembler::fsub);
    }
    fn fmul(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(rd, rn, rm, true, Assembler::fmul);
    }
    fn fdiv(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.fthree(rd, rn, rm, false, Assembler::fdiv);
    }
    fn fmin(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.min_max(rd, rn, rm, true);
    }
    fn fmax(&mut self, rd: FReg, rn: FReg, rm: FReg) {
        self.min_max(rd, rn, rm, false);
    }
    fn fabs(&mut self, rd: FReg, rn: FReg) {
        self.asm.vones(f(XF));
        self.asm.vshr64_imm(f(XF), 1);
        self.asm.vmov(f(rd), f(rn));
        self.asm.vand(f(rd), f(XF));
    }
    /// arm64's `wasm_int` on two-operand instructions, `T3` and `T4` the machine's own.
    ///
    /// `rcx` holds shift counts and `rax` and `rdx` divisions, whose answers move out last.
    const WASM_INT_WRITES_EARLY: bool = false;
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
        match op {
            Add => self.three(wide, rd, rn, rm, true, |a, w, d, n| {
                if w { a.add(d, n) } else { a.add_w(d, n) }
            }),
            Sub => self.three(wide, rd, rn, rm, false, |a, w, d, n| {
                if w { a.sub(d, n) } else { a.sub_w(d, n) }
            }),
            Mul => self.three(wide, rd, rn, rm, true, |a, w, d, n| {
                if w { a.imul(d, n) } else { a.imul_w(d, n) }
            }),
            And => self.three(wide, rd, rn, rm, true, |a, w, d, n| {
                if w { a.and(d, n) } else { a.and_w(d, n) }
            }),
            Or => self.three(wide, rd, rn, rm, true, |a, w, d, n| {
                if w { a.or(d, n) } else { a.or_w(d, n) }
            }),
            Xor => self.three(wide, rd, rn, rm, true, |a, w, d, n| {
                if w { a.xor(d, n) } else { a.xor_w(d, n) }
            }),
            // The machine takes the count modulo the width, as WebAssembly does.
            Shl => self.shift(
                wide,
                rd,
                rn,
                rm,
                Self::T3,
                (
                    if wide {
                        Assembler::shl_cl
                    } else {
                        Assembler::shl_cl_w
                    },
                    Some(Assembler::SHLX),
                ),
            ),
            ShrS => self.shift(
                wide,
                rd,
                rn,
                rm,
                Self::T3,
                (
                    if wide {
                        Assembler::sar_cl
                    } else {
                        Assembler::sar_cl_w
                    },
                    Some(Assembler::SARX),
                ),
            ),
            ShrU => self.shift(
                wide,
                rd,
                rn,
                rm,
                Self::T3,
                (
                    if wide {
                        Assembler::shr_cl
                    } else {
                        Assembler::shr_cl_w
                    },
                    Some(Assembler::SHRX),
                ),
            ),
            Rotl => self.shift(
                wide,
                rd,
                rn,
                rm,
                Self::T3,
                (
                    if wide {
                        Assembler::rol_cl
                    } else {
                        Assembler::rol_cl_w
                    },
                    None,
                ),
            ),
            Rotr => self.shift(
                wide,
                rd,
                rn,
                rm,
                Self::T3,
                (
                    if wide {
                        Assembler::ror_cl
                    } else {
                        Assembler::ror_cl_w
                    },
                    None,
                ),
            ),
            DivS => self.divide(wide, true, false, rd, rn, rm),
            DivU => self.divide(wide, false, false, rd, rn, rm),
            RemS => self.divide(wide, true, true, rd, rn, rm),
            RemU => self.divide(wide, false, true, rd, rn, rm),
            // `lzcnt` and `tzcnt` answer the width for zero where present, else `bsr` and `bsf`
            // with fix-ups.
            Clz => {
                let features = crate::native::features::features();
                match (features.lzcnt, wide) {
                    (true, true) => self.asm.lzcnt(r(rd), r(rn)),
                    (true, false) => self.asm.lzcnt_w(r(rd), r(rn)),
                    (false, _) => self.scan_bits(wide, true, rd, rn),
                }
            }
            Ctz => {
                let features = crate::native::features::features();
                match (features.bmi1, wide) {
                    (true, true) => self.asm.tzcnt(r(rd), r(rn)),
                    (true, false) => self.asm.tzcnt_w(r(rd), r(rn)),
                    (false, _) => self.scan_bits(wide, false, rd, rn),
                }
            }
            // No code without the processor's `popcnt`, which refuses the body. The
            // baseline's bit count when a machine without it matters.
            Popcnt => match (crate::native::features::features().popcnt, wide) {
                (true, true) => self.asm.popcnt(r(rd), r(rn)),
                (true, false) => self.asm.popcnt_w(r(rd), r(rn)),
                (false, _) => return false,
            },
            Wrap | ExtendU => self.asm.mov_w(r(rd), r(rn)),
            ExtendS | Extend32S => self.asm.sxtw(r(rd), r(rn)),
            Extend8S => {
                if wide {
                    self.asm.sxtb(r(rd), r(rn));
                } else {
                    self.asm.sxtb_w(r(rd), r(rn));
                }
            }
            Extend16S => {
                if wide {
                    self.asm.sxth(r(rd), r(rn));
                } else {
                    self.asm.sxth_w(r(rd), r(rn));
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
            F64FromI64S => self.asm.scvtf(f(float), r(int), true),
            F64FromI64U => self.convert_unsigned(false, float, int),
            I64FromF64Bits => self.asm.fmov_from_d(r(int), f(float)),
            F64FromI64Bits => self.asm.fmov_to_d(f(float), r(int)),
            F32FromI32S => self.asm.scvtf_s(f(float), r(int), false),
            // Zero-extended, a 32-bit value converts exactly as a signed 64-bit one.
            F32FromI32U => {
                self.asm.mov_w(r(Self::T3), r(int));
                self.asm.scvtf_s(f(float), r(Self::T3), true);
            }
            F32FromI64S => self.asm.scvtf_s(f(float), r(int), true),
            F32FromI64U => self.convert_unsigned(true, float, int),
            I32FromF32Bits => self.asm.fmov_from_s(r(int), f(float)),
            F32FromI32Bits => self.asm.fmov_to_s(f(float), r(int)),
            Truncate {
                signed,
                wide,
                single,
            } => self.truncate(single, wide, signed, int, float),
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
        match op {
            Add => self.fthree(
                rd,
                rn,
                rm,
                true,
                if single {
                    Assembler::fadd_s
                } else {
                    Assembler::fadd
                },
            ),
            Sub => self.fthree(
                rd,
                rn,
                rm,
                false,
                if single {
                    Assembler::fsub_s
                } else {
                    Assembler::fsub
                },
            ),
            Mul => self.fthree(
                rd,
                rn,
                rm,
                true,
                if single {
                    Assembler::fmul_s
                } else {
                    Assembler::fmul
                },
            ),
            Div => self.fthree(
                rd,
                rn,
                rm,
                false,
                if single {
                    Assembler::fdiv_s
                } else {
                    Assembler::fdiv
                },
            ),
            Min => self.wasm_min_max(single, rd, rn, rm, true),
            Max => self.wasm_min_max(single, rd, rn, rm, false),
            // The sign bit, flipped or cleared, by a mask in `XF`.
            Neg | Abs => {
                let bits = match (op, single) {
                    (Neg, true) => 0x8000_0000,
                    (Neg, false) => 1 << 63,
                    (_, true) => 0x7fff_ffff,
                    (_, false) => u64::MAX >> 1,
                };
                self.float_constant(single, bits);
                self.asm.vmov(f(rd), f(rn));
                if op == Neg {
                    self.asm.vxor(f(rd), f(XF));
                } else {
                    self.asm.vand(f(rd), f(XF));
                }
            }
            Sqrt => {
                if single {
                    self.asm.fsqrt_s(f(rd), f(rn));
                } else {
                    self.asm.fsqrt(f(rd), f(rn));
                }
            }
            Ceil | Floor | Trunc | Nearest => {
                let mode = match op {
                    Nearest => 0,
                    Floor => 1,
                    Ceil => 2,
                    _ => 3,
                };
                if single {
                    self.asm.fround_s(f(rd), f(rn), mode);
                } else {
                    self.asm.fround(f(rd), f(rn), mode);
                }
            }
            // Through `T3` and `XF`, the sign's bit by shifts into `XF`, then the magnitude's into
            // `rd`, both operands are read before `rd`, which may be either, is written.
            Copysign => {
                let x = r(Self::T3);
                if single {
                    self.asm.fmov_from_s(x, f(rm));
                    self.asm.shr_imm_w(x, 31);
                    self.asm.shl_imm_w(x, 31);
                    self.asm.fmov_to_s(f(XF), x);
                    self.asm.fmov_from_s(x, f(rn));
                    self.asm.shl_imm_w(x, 1);
                    self.asm.shr_imm_w(x, 1);
                    self.asm.fmov_to_s(f(rd), x);
                } else {
                    self.asm.fmov_from_d(x, f(rm));
                    self.asm.shr_imm(x, 63);
                    self.asm.shl_imm(x, 63);
                    self.asm.fmov_to_d(f(XF), x);
                    self.asm.fmov_from_d(x, f(rn));
                    self.asm.shl_imm(x, 1);
                    self.asm.shr_imm(x, 1);
                    self.asm.fmov_to_d(f(rd), x);
                }
                self.asm.vor(f(rd), f(XF));
            }
        }
        true
    }
    fn wasm_fcmp(&mut self, single: bool, rn: FReg, rm: FReg) -> bool {
        self.float_compare(single, rn, rm);
        true
    }
    fn fsqrt(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fsqrt(f(rd), f(rn));
    }
    fn frintm(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fround(f(rd), f(rn), 1);
    }
    fn frintp(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fround(f(rd), f(rn), 2);
    }
    fn frintz(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fround(f(rd), f(rn), 3);
    }
    fn fcvt_s_d(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fcvt_s_d(f(rd), f(rn));
    }
    fn fcvt_d_s(&mut self, rd: FReg, rn: FReg) {
        self.fresh(rd, rn);
        self.asm.fcvt_d_s(f(rd), f(rn));
    }
    fn fcvtzs_w(&mut self, rd: Reg, rn: FReg) {
        self.asm.fcvtzs(r(rd), f(rn), false);
    }
    fn fcvtzs_x(&mut self, rd: Reg, rn: FReg) {
        self.asm.fcvtzs(r(rd), f(rn), true);
    }
    // An integer made a double writes the low half of its register and keeps the rest, so it waits
    // for whatever wrote the register last, zeroed first, it waits for nothing.
    fn scvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.asm.vzero(f(rd));
        self.asm.scvtf(f(rd), r(rn), false);
    }
    fn scvtf_x(&mut self, rd: FReg, rn: Reg) {
        self.asm.vzero(f(rd));
        self.asm.scvtf(f(rd), r(rn), true);
    }
    fn ucvtf_w(&mut self, rd: FReg, rn: Reg) {
        self.asm.vzero(f(rd));
        self.asm.scvtf(f(rd), r(rn), true);
    }
    fn fcmp(&mut self, rn: FReg, rm: FReg) {
        self.asm.fcmp(f(rn), f(rm));
    }
    fn fcmp_zero(&mut self, rn: FReg) {
        self.asm.vzero(f(XF));
        self.asm.fcmp(f(rn), f(XF));
    }
    fn fmov_d(&mut self, rd: FReg, rn: FReg) {
        self.asm.vmov(f(rd), f(rn));
    }
    const MAKES_CANONICAL_NAN: bool = false;
    fn fmov_to_d(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_d(f(rd), r(rn));
    }
    fn fmov_to_s(&mut self, rd: FReg, rn: Reg) {
        self.asm.fmov_to_s(f(rd), r(rn));
    }
    // Zero is `pxor`, which waits on nothing. Any other constant goes through `scratch`.
    fn double_constant(&mut self, rd: FReg, bits: u64, _scratch: Reg) {
        if bits == 0 {
            return self.asm.vzero(f(rd));
        }
        self.asm.ldr_float_literal(f(rd), bits, true);
    }
    fn single_constant(&mut self, rd: FReg, bits: u32, _scratch: Reg) {
        if bits == 0 {
            return self.asm.vzero(f(rd));
        }
        self.asm.ldr_float_literal(f(rd), u64::from(bits), false);
    }
    fn fmov_from_s(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_s(r(rd), f(rn));
    }
    fn fmov_to_x(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_d(r(rd), f(rn));
    }
    fn fmov_from_d(&mut self, rd: Reg, rn: FReg) {
        self.asm.fmov_from_d(r(rd), f(rn));
    }
    fn fjcvtzs(&mut self, _: Reg, _: FReg) -> Option<()> {
        None
    }
    /// `ToInt32` by `cvttsd2si`, whose answer for an unfit double is detected by `cmp rd, 1`.
    ///
    /// The low word answering for everything that fits.
    fn to_int32(&mut self, rd: Reg, rn: FReg, temporaries: [Reg; 3]) {
        let (done, past) = (self.label(), self.label());
        self.fcvtzs_x(rd, rn);
        self.cmp_imm(rd, 1);
        self.b_cond(Cond::Vs, past);
        self.mov_w(rd, rd);
        self.b(done);
        self.bind(past);
        self.to_int32_past(rd, rn, temporaries, done);
        self.bind(done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Executable;

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_bit_of_a_map_is_asked_by_the_low_word_of_its_index() {
        for shifted in [false, true] {
            if shifted && !crate::native::features::features().bmi2 {
                continue;
            }
            let mut asm = X64::new();
            let set = asm.label();
            asm.branch_if_bit_by(shifted, RDI, 0, RSI, set);
            asm.asm.mov_imm32(r(RAX), 0);
            asm.asm.ret();
            asm.bind(set);
            asm.asm.mov_imm32(r(RAX), 1);
            asm.asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            // SAFETY: code this test just made, reading one word of the map at `rdi`.
            let ask: crate::jit_fn!(fn(*const u64, u64) -> u32) =
                unsafe { std::mem::transmute(code.entry()) };
            let map = [0x8000_0001_0000_0005u64, 0, 0x0123_4567_89ab_cdef];
            for index in 0..192u64 {
                let wanted = (map[(index / 64) as usize] >> (index % 64)) as u32 & 1;
                assert_eq!(
                    ask(map.as_ptr(), index | 0xfffc << 48),
                    wanted,
                    "bit {index}, shifted: {shifted}"
                );
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_written_cell_has_its_bit_and_its_blocks_byte_and_t2_is_put_back() {
        use crate::layout::{CAGE_BLOCK_SHIFT, CAGE_DIRTY, CAGE_WRITTEN};
        for in_t2 in [false, true] {
            let mut asm = X64::new();
            // The cage in `rdi`, the handle in `rsi`, what `r12` holds in `rdx`. `r12` answered.
            asm.asm.push(r(X64::T2));
            asm.asm.mov(r(X64::T2), r(if in_t2 { RSI } else { RDX }));
            asm.mark_written_at(RDI, if in_t2 { X64::T2 } else { RSI });
            asm.asm.mov(r(RAX), r(X64::T2));
            asm.asm.pop(r(X64::T2));
            asm.asm.ret();
            let code = Executable::new(&asm.finish().unwrap()).unwrap();
            // SAFETY: code this test just made, writing one word and one byte of the cage at `rdi`.
            let mark: crate::jit_fn!(fn(*mut u8, u64, u64) -> u64) =
                unsafe { std::mem::transmute(code.entry()) };
            for handle in [0u64, 1, 31, 32, 63, 64, 4095, 4096, 123_456_789] {
                // Zeroed by the allocator and touched in two places, the pages between are never
                // made.
                let mut cage = vec![0u8; CAGE_DIRTY + (handle as usize >> CAGE_BLOCK_SHIFT) + 128];
                let tagged = handle | 0xfffc << 48;
                assert_eq!(
                    mark(cage.as_mut_ptr(), tagged, 0x1234_5678_9abc_def0),
                    if in_t2 { tagged } else { 0x1234_5678_9abc_def0 },
                    "r12 after {handle}"
                );
                let word = CAGE_WRITTEN + 8 * (handle as usize / 64);
                assert_eq!(
                    u64::from_le_bytes(cage[word..word + 8].try_into().unwrap()),
                    1 << (handle % 64),
                    "the written bit of {handle}"
                );
                assert_eq!(
                    cage[CAGE_DIRTY + (handle as usize >> CAGE_BLOCK_SHIFT)],
                    1,
                    "the block's byte of {handle}"
                );
                cage[word..word + 8].fill(0);
                cage[CAGE_DIRTY + (handle as usize >> CAGE_BLOCK_SHIFT)] = 0;
                assert!(
                    cage[CAGE_WRITTEN - 64..CAGE_WRITTEN + 4096]
                        .iter()
                        .all(|&byte| byte == 0)
                        && cage[CAGE_DIRTY - 64..CAGE_DIRTY + 64]
                            .iter()
                            .all(|&byte| byte == 0),
                    "nothing else written near {handle}"
                );
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn an_unsigned_conversion_and_a_copied_sign_work_in_t3_alone() {
        const KEPT: u64 = 0x0123_4567_89ab_cdef;
        // `rax` is the answer's bits, and whatever `r8` changed by on top of them.
        let finish = |mut asm: X64, single: bool, answer: FReg| {
            if single {
                asm.asm.fmov_from_s(r(RAX), f(answer));
            } else {
                asm.asm.fmov_from_d(r(RAX), f(answer));
            }
            asm.load64(X64::T0, KEPT);
            asm.asm.sub(r(X64::T4), r(X64::T0));
            asm.asm.add(r(RAX), r(X64::T4));
            asm.asm.ret();
            Executable::new(&asm.finish().unwrap()).unwrap()
        };
        for single in [false, true] {
            let mut asm = X64::new();
            asm.load64(X64::T4, KEPT);
            asm.convert_unsigned(single, FReg(2), RDI);
            let code = finish(asm, single, FReg(2));
            // SAFETY: code this test just made, which reads its argument and nothing else.
            let run: crate::jit_fn!(fn(u64) -> u64) = unsafe { std::mem::transmute(code.entry()) };
            for value in [
                0,
                1,
                u64::MAX >> 1,
                1 << 63,
                (1 << 63) + 1,
                (1 << 63) + 0x401,
                (1 << 63) + 0xc00,
                u64::MAX - 0x3ff,
                u64::MAX,
            ] {
                let wanted = if single {
                    u64::from((value as f32).to_bits())
                } else {
                    (value as f64).to_bits()
                };
                assert_eq!(run(value), wanted, "{value:#x}, single {single}");
            }
            for (rd, rn, rm) in [
                (FReg(4), FReg(2), FReg(3)),
                (FReg(2), FReg(2), FReg(3)),
                (FReg(3), FReg(2), FReg(3)),
            ] {
                let mut asm = X64::new();
                asm.load64(X64::T4, KEPT);
                if single {
                    asm.asm.fmov_to_s(f(rn), r(RDI));
                    asm.asm.fmov_to_s(f(rm), r(RSI));
                } else {
                    asm.asm.fmov_to_d(f(rn), r(RDI));
                    asm.asm.fmov_to_d(f(rm), r(RSI));
                }
                assert!(asm.wasm_float(crate::opt::graph::WasmFloat::Copysign, single, rd, rn, rm));
                let code = finish(asm, single, rd);
                // SAFETY: code this test just made, which reads its two arguments and nothing else.
                let run: crate::jit_fn!(fn(u64, u64) -> u64) =
                    unsafe { std::mem::transmute(code.entry()) };
                for magnitude in [1.5f64, -2.25, 0.0, f64::INFINITY, f64::NAN] {
                    for sign in [3.0f64, -0.0, f64::NEG_INFINITY] {
                        let (given, wanted) = if single {
                            let (magnitude, sign) = (magnitude as f32, sign as f32);
                            (
                                (u64::from(magnitude.to_bits()), u64::from(sign.to_bits())),
                                u64::from(magnitude.copysign(sign).to_bits()),
                            )
                        } else {
                            (
                                (magnitude.to_bits(), sign.to_bits()),
                                magnitude.copysign(sign).to_bits(),
                            )
                        };
                        assert_eq!(
                            run(given.0, given.1),
                            wanted,
                            "{magnitude} with the sign of {sign}, single {single}, into {rd:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn an_indexed_access_widens_only_an_index_not_known_whole() {
        use crate::opt::graph::WasmAccess;
        let code = |whole: bool| {
            let mut asm = X64::new();
            assert!(asm.wasm_indexed(WasmAccess::Word, false, false, RAX.0, RDI, (RSI, whole), 8));
            asm.finish().unwrap()
        };
        // `mov eax, [rdi + rsi + 8]`. And `mov r9d, esi` before `mov eax, [rdi + r9 + 8]`.
        assert_eq!(code(true), vec![0x8b, 0x44, 0x37, 0x08]);
        assert_eq!(
            code(false),
            vec![0x41, 0x89, 0xf1, 0x42, 0x8b, 0x44, 0x0f, 0x08]
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn a_shift_by_a_register_is_the_same_with_and_without_bmi2() {
        type Op = fn(&mut Assembler, x64::Reg);
        // Through `cl` at each width, BMI2's, and what the processor's shift of each width answers.
        type Kind = (Op, Op, u8, fn(u64, u32) -> u64, fn(u32, u32) -> u32);
        if !crate::native::features::features().bmi2 {
            return;
        }
        let kinds: [Kind; 3] = [
            (
                Assembler::shl_cl,
                Assembler::shl_cl_w,
                Assembler::SHLX,
                |a, c| a << (c & 63),
                |a, c| a << (c & 31),
            ),
            (
                Assembler::shr_cl,
                Assembler::shr_cl_w,
                Assembler::SHRX,
                |a, c| a >> (c & 63),
                |a, c| a >> (c & 31),
            ),
            (
                Assembler::sar_cl,
                Assembler::sar_cl_w,
                Assembler::SARX,
                |a, c| ((a as i64) >> (c & 63)) as u64,
                |a, c| ((a as i32) >> (c & 31)) as u32,
            ),
        ];
        // The value in `rdi`, the count in `rsi`. (answer, value, count) as the body places them.
        let places = [
            (RAX, RDI, RSI),
            (RDI, RDI, RSI),
            (RAX, RDI, RCX),
            (RCX, RDI, RSI),
            (RSI, RDI, RSI),
        ];
        for (wide_op, word_op, by, wide_answer, word_answer) in kinds {
            for wide in [true, false] {
                for (rd, rn, rm) in places {
                    let mut asm = X64::new();
                    if rm == RCX {
                        asm.asm.mov(r(RCX), r(RSI));
                    }
                    asm.shift(
                        wide,
                        rd,
                        rn,
                        rm,
                        X64::T3,
                        (if wide { wide_op } else { word_op }, Some(by)),
                    );
                    asm.asm.mov(r(RAX), r(rd));
                    asm.asm.ret();
                    let code = Executable::new(&asm.finish().unwrap()).unwrap();
                    // SAFETY: code this test just made, which reads its two arguments and nothing
                    // else.
                    let run: crate::jit_fn!(fn(u64, u64) -> u64) =
                        unsafe { std::mem::transmute(code.entry()) };
                    for value in [0x8123_4567_89ab_cdefu64, 1, u64::MAX, 0x8000_0000] {
                        for count in [0u32, 1, 5, 31, 32, 33, 63, 64, 95] {
                            let wanted = if wide {
                                wide_answer(value, count)
                            } else {
                                u64::from(word_answer(value as u32, count))
                            };
                            assert_eq!(
                                run(value, u64::from(count)),
                                wanted,
                                "{value:#x} by {count}, wide {wide}, kind {by}, into {rd:?} from {rn:?} by {rm:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
