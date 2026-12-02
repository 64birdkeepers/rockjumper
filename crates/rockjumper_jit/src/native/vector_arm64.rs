// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The vector instructions both WebAssembly tiers write on arm64.
//!
//! Shared by the WebAssembly baseline and the optimizing tier's lowering, so the two cannot
//! disagree about what an instruction does.

use super::arm64::{Assembler, FReg};
use super::vector::{VBin, VUn};

/// `d = op(n, m)` on lanes of `size`, `t1` and `t2` scratch vector registers.
///
/// `t2` is none of the others, and `t1` may be `m`, read first by every instruction writing it.
#[expect(
    clippy::too_many_arguments,
    reason = "an instruction's registers, each named"
)]
pub fn bin(a: &mut Assembler, op: VBin, size: u32, d: FReg, n: FReg, m: FReg, t1: FReg, t2: FReg) {
    let double = size == 3;
    match op {
        VBin::Add => a.vadd(size, d, n, m),
        VBin::Sub => a.vsub(size, d, n, m),
        VBin::Mul => a.vmul(size, d, n, m),
        VBin::And => a.vand(d, n, m),
        VBin::AndNot => a.vbic(d, n, m),
        VBin::Or => a.vorr(d, n, m),
        VBin::Xor => a.veor(d, n, m),
        VBin::Eq => a.vcmeq(size, d, n, m),
        VBin::Ne => {
            a.vcmeq(size, d, n, m);
            a.vnot(d, d);
        }
        VBin::LtS => a.vcmgt(size, d, m, n),
        VBin::LtU => a.vcmhi(size, d, m, n),
        VBin::GtS => a.vcmgt(size, d, n, m),
        VBin::GtU => a.vcmhi(size, d, n, m),
        VBin::LeS => a.vcmge(size, d, m, n),
        VBin::LeU => a.vcmhs(size, d, m, n),
        VBin::GeS => a.vcmge(size, d, n, m),
        VBin::GeU => a.vcmhs(size, d, n, m),
        VBin::MinS => a.vsmin(size, d, n, m),
        VBin::MinU => a.vumin(size, d, n, m),
        VBin::MaxS => a.vsmax(size, d, n, m),
        VBin::MaxU => a.vumax(size, d, n, m),
        VBin::AddSatS => a.vsqadd(size, d, n, m),
        VBin::AddSatU => a.vuqadd(size, d, n, m),
        VBin::SubSatS => a.vsqsub(size, d, n, m),
        VBin::SubSatU => a.vuqsub(size, d, n, m),
        VBin::AvgrU => a.vurhadd(size, d, n, m),
        VBin::Q15MulRSatS => a.vsqrdmulh(1, d, n, m),
        VBin::Dot => {
            a.vsmull(1, false, t2, n, m);
            a.vsmull(1, true, t1, n, m);
            a.vaddp(2, d, t2, t1);
        }
        VBin::FAdd => a.vfadd(double, d, n, m),
        VBin::FSub => a.vfsub(double, d, n, m),
        VBin::FMul => a.vfmul(double, d, n, m),
        VBin::FDiv => a.vfdiv(double, d, n, m),
        VBin::FMin => a.vfmin(double, d, n, m),
        VBin::FMax => a.vfmax(double, d, n, m),
        // `pmin(a, b)` is `b < a ? b : a`. `pmax(a, b)` is `a < b ? b : a`.
        VBin::FPMin => {
            a.vfcmgt(double, t2, n, m);
            a.vbsl(t2, m, n);
            a.vmov(d, t2);
        }
        VBin::FPMax => {
            a.vfcmgt(double, t2, m, n);
            a.vbsl(t2, m, n);
            a.vmov(d, t2);
        }
        VBin::FEq => a.vfcmeq(double, d, n, m),
        VBin::FNe => {
            a.vfcmeq(double, d, n, m);
            a.vnot(d, d);
        }
        VBin::FLt => a.vfcmgt(double, d, m, n),
        VBin::FGt => a.vfcmgt(double, d, n, m),
        VBin::FLe => a.vfcmge(double, d, m, n),
        VBin::FGe => a.vfcmge(double, d, n, m),
        VBin::NarrowS => {
            a.vsqxtn(size, false, t2, n);
            a.vsqxtn(size, true, t2, m);
            a.vmov(d, t2);
        }
        VBin::NarrowU => {
            a.vsqxtun(size, false, t2, n);
            a.vsqxtun(size, true, t2, m);
            a.vmov(d, t2);
        }
        VBin::ExtMulLowS => a.vsmull(size, false, d, n, m),
        VBin::ExtMulHighS => a.vsmull(size, true, d, n, m),
        VBin::ExtMulLowU => a.vumull(size, false, d, n, m),
        VBin::ExtMulHighU => a.vumull(size, true, d, n, m),
        VBin::Swizzle => a.vtbl1(d, n, m),
    }
}

/// `d = op(n)` on lanes of `size`. `t2` is a scratch vector register, neither of the others.
pub fn un(a: &mut Assembler, op: VUn, size: u32, d: FReg, n: FReg, t2: FReg) {
    let double = size == 3;
    match op {
        VUn::Not => a.vnot(d, n),
        VUn::Neg => a.vneg(size, d, n),
        VUn::Abs => a.vabs(size, d, n),
        VUn::Popcnt => a.vcnt(d, n),
        VUn::FAbs => a.vfabs(double, d, n),
        VUn::FNeg => a.vfneg(double, d, n),
        VUn::FSqrt => a.vfsqrt(double, d, n),
        VUn::FCeil => a.vfrintp(double, d, n),
        VUn::FFloor => a.vfrintm(double, d, n),
        VUn::FTrunc => a.vfrintz(double, d, n),
        VUn::FNearest => a.vfrintn(double, d, n),
        VUn::ExtendLowS => a.vsxtl(size, false, d, n),
        VUn::ExtendHighS => a.vsxtl(size, true, d, n),
        VUn::ExtendLowU => a.vuxtl(size, false, d, n),
        VUn::ExtendHighU => a.vuxtl(size, true, d, n),
        VUn::ExtAddPairwiseS => a.vsaddlp(size, d, n),
        VUn::ExtAddPairwiseU => a.vuaddlp(size, d, n),
        VUn::TruncSatS => a.vfcvtzs(false, d, n),
        VUn::TruncSatU => a.vfcvtzu(false, d, n),
        VUn::ConvertS => a.vscvtf(false, d, n),
        VUn::ConvertU => a.vucvtf(false, d, n),
        VUn::TruncSatZeroS => {
            a.vfcvtzs(true, t2, n);
            a.vsqxtn(2, false, d, t2);
        }
        VUn::TruncSatZeroU => {
            a.vfcvtzu(true, t2, n);
            a.vuqxtn(2, false, d, t2);
        }
        VUn::ConvertLowS => {
            a.vsxtl(2, false, t2, n);
            a.vscvtf(true, d, t2);
        }
        VUn::ConvertLowU => {
            a.vuxtl(2, false, t2, n);
            a.vucvtf(true, d, t2);
        }
        VUn::Demote => a.vfcvtn(d, n),
        VUn::Promote => a.vfcvtl(d, n),
    }
}
