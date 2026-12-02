// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The vector instructions both WebAssembly tiers write on x86-64.
//!
//! [`vector_arm64`]'s twin in SSE up to 4.2, shared by the WebAssembly baseline and the optimizing
//! tier, so the two cannot disagree. SSE's first operand is also the destination, so each function
//! takes the destination apart and may write the [`Scratch`] registers.
//!
//! [`vector_arm64`]: super::vector_arm64

use super::vector::{VBin, VUn};
use super::x64::{Assembler, Cond, Label, Reg, XReg};

/// What a vector instruction may write besides its destination.
///
/// Three vector registers and a general one, none an operand or the destination.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Scratch {
    /// The three vector registers.
    pub v: [XReg; 3],
    /// The general register.
    pub g: Reg,
}

impl Scratch {
    /// The scratch of these registers.
    #[must_use]
    pub const fn new(v: [XReg; 3], g: Reg) -> Self {
        Self { v, g }
    }
}

// The `66 0F …` opcodes by lane size, bytes, words, doublewords, quadwords.
const PADD: [&[u8]; 4] = [&[0x0f, 0xfc], &[0x0f, 0xfd], &[0x0f, 0xfe], &[0x0f, 0xd4]];
const PSUB: [&[u8]; 4] = [&[0x0f, 0xf8], &[0x0f, 0xf9], &[0x0f, 0xfa], &[0x0f, 0xfb]];
const PCMPEQ: [&[u8]; 4] = [
    &[0x0f, 0x74],
    &[0x0f, 0x75],
    &[0x0f, 0x76],
    &[0x0f, 0x38, 0x29],
];
const PCMPGT: [&[u8]; 4] = [
    &[0x0f, 0x64],
    &[0x0f, 0x65],
    &[0x0f, 0x66],
    &[0x0f, 0x38, 0x37],
];
const PMINS: [&[u8]; 3] = [&[0x0f, 0x38, 0x38], &[0x0f, 0xea], &[0x0f, 0x38, 0x39]];
const PMINU: [&[u8]; 3] = [&[0x0f, 0xda], &[0x0f, 0x38, 0x3a], &[0x0f, 0x38, 0x3b]];
const PMAXS: [&[u8]; 3] = [&[0x0f, 0x38, 0x3c], &[0x0f, 0xee], &[0x0f, 0x38, 0x3d]];
const PMAXU: [&[u8]; 3] = [&[0x0f, 0xde], &[0x0f, 0x38, 0x3e], &[0x0f, 0x38, 0x3f]];
const PABS: [&[u8]; 3] = [
    &[0x0f, 0x38, 0x1c],
    &[0x0f, 0x38, 0x1d],
    &[0x0f, 0x38, 0x1e],
];
const PMOVSX: [&[u8]; 3] = [
    &[0x0f, 0x38, 0x20],
    &[0x0f, 0x38, 0x23],
    &[0x0f, 0x38, 0x25],
];
const PMOVZX: [&[u8]; 3] = [
    &[0x0f, 0x38, 0x30],
    &[0x0f, 0x38, 0x33],
    &[0x0f, 0x38, 0x35],
];
const PAND: &[u8] = &[0x0f, 0xdb];
const PANDN: &[u8] = &[0x0f, 0xdf];
const POR: &[u8] = &[0x0f, 0xeb];
const PXOR: &[u8] = &[0x0f, 0xef];
const PSHUFB: &[u8] = &[0x0f, 0x38, 0x00];
const PSHUFD: &[u8] = &[0x0f, 0x70];
const PUNPCKLQDQ: &[u8] = &[0x0f, 0x6c];
// The float operators, `0F …` for singles, with `66` for doubles.
const FADD: &[u8] = &[0x0f, 0x58];
const FSUB: &[u8] = &[0x0f, 0x5c];
const FMUL: &[u8] = &[0x0f, 0x59];
const FDIV: &[u8] = &[0x0f, 0x5e];
const FMIN: &[u8] = &[0x0f, 0x5d];
const FMAX: &[u8] = &[0x0f, 0x5f];
const FAND: &[u8] = &[0x0f, 0x54];
const FANDN: &[u8] = &[0x0f, 0x55];
const FOR: &[u8] = &[0x0f, 0x56];
const FXOR: &[u8] = &[0x0f, 0x57];
const FCMP: &[u8] = &[0x0f, 0xc2];
// `cmpps`'s predicates.
const EQ: u8 = 0;
const LT: u8 = 1;
const LE: u8 = 2;
const UNORD: u8 = 3;
const NEQ: u8 = 4;

/// A float operator on singles (`double` false) or doubles.
fn f(a: &mut Assembler, double: bool, opcode: &[u8], d: XReg, n: XReg) {
    if double {
        a.p66(opcode, d, n);
    } else {
        a.pps(opcode, d, n);
    }
}

fn fcmp(a: &mut Assembler, double: bool, d: XReg, n: XReg, predicate: u8) {
    if double {
        a.p66_imm(FCMP, d, n, predicate);
    } else {
        a.pps_imm(FCMP, d, n, predicate);
    }
}

/// `d = n op m` from a two-operand instruction.
///
/// In place where `d` is `n`, operands swapped where `d` is `m` and the operator allows, else
/// through `t`.
fn two(
    a: &mut Assembler,
    d: XReg,
    n: XReg,
    m: XReg,
    t: XReg,
    commutative: bool,
    op: impl Fn(&mut Assembler, XReg, XReg),
) {
    if d == n {
        op(a, d, m);
    } else if d == m {
        if commutative {
            op(a, d, n);
        } else {
            a.vmov(t, n);
            op(a, t, m);
            a.vmov(d, t);
        }
    } else {
        a.vmov(d, n);
        op(a, d, m);
    }
}

/// Every bit of `d` flipped. `t` is used.
fn not(a: &mut Assembler, d: XReg, t: XReg) {
    a.vones(t);
    a.p66(PXOR, d, t);
}

/// A doubleword in every lane of `t`, through `g`.
pub(crate) fn splat32(a: &mut Assembler, t: XReg, g: Reg, value: u32) {
    a.mov_imm32(g, value);
    a.fmov_to_s(t, g);
    a.p66_imm(PSHUFD, t, t, 0);
}

/// A quadword in both lanes of `t`, through `g`.
pub(crate) fn splat64(a: &mut Assembler, t: XReg, g: Reg, value: u64) {
    a.load64(g, value);
    a.fmov_to_d(t, g);
    a.p66(PUNPCKLQDQ, t, t);
}

/// A binary operator of lane size `size`, as [`vector_arm64::bin`] takes it.
///
/// The destination's for the narrowing ones, the source's for the extending multiplies.
///
/// [`vector_arm64::bin`]: super::vector_arm64::bin
pub fn bin(a: &mut Assembler, op: VBin, size: u32, d: XReg, n: XReg, m: XReg, s: Scratch) {
    let [t0, t1, _] = s.v;
    let lane = size as usize;
    let double = size == 3;
    match op {
        VBin::Add => two(a, d, n, m, t0, true, |a, x, y| a.p66(PADD[lane], x, y)),
        VBin::Sub => two(a, d, n, m, t0, false, |a, x, y| a.p66(PSUB[lane], x, y)),
        VBin::Mul => match size {
            1 => two(a, d, n, m, t0, true, |a, x, y| a.p66(&[0x0f, 0xd5], x, y)),
            2 => two(a, d, n, m, t0, true, |a, x, y| {
                a.p66(&[0x0f, 0x38, 0x40], x, y);
            }),
            _ => mul64(a, d, n, m, s),
        },
        VBin::And => two(a, d, n, m, t0, true, |a, x, y| a.p66(PAND, x, y)),
        VBin::Or => two(a, d, n, m, t0, true, |a, x, y| a.p66(POR, x, y)),
        VBin::Xor => two(a, d, n, m, t0, true, |a, x, y| a.p66(PXOR, x, y)),
        // `pandn` complements its destination, `~m & n`.
        VBin::AndNot => {
            a.vmov(t0, m);
            a.p66(PANDN, t0, n);
            a.vmov(d, t0);
        }
        VBin::Eq => two(a, d, n, m, t0, true, |a, x, y| a.p66(PCMPEQ[lane], x, y)),
        VBin::Ne => {
            two(a, d, n, m, t0, true, |a, x, y| a.p66(PCMPEQ[lane], x, y));
            not(a, d, t0);
        }
        VBin::GtS => two(a, d, n, m, t0, false, |a, x, y| a.p66(PCMPGT[lane], x, y)),
        VBin::LtS => two(a, d, m, n, t0, false, |a, x, y| a.p66(PCMPGT[lane], x, y)),
        VBin::GeS | VBin::LeS => {
            let (x, y) = if op == VBin::GeS { (n, m) } else { (m, n) };
            if size == 3 {
                // Not `y > x`.
                two(a, d, y, x, t0, false, |a, p, q| a.p66(PCMPGT[3], p, q));
                not(a, d, t0);
            } else {
                // `max(x, y) == x`.
                a.vmov(t0, x);
                a.p66(PMAXS[lane], t0, y);
                a.p66(PCMPEQ[lane], t0, x);
                a.vmov(d, t0);
            }
        }
        VBin::GeU | VBin::LeU => {
            let (x, y) = if op == VBin::GeU { (n, m) } else { (m, n) };
            a.vmov(t0, x);
            a.p66(PMAXU[lane], t0, y);
            a.p66(PCMPEQ[lane], t0, x);
            a.vmov(d, t0);
        }
        VBin::GtU | VBin::LtU => {
            // Not `max(y, x) == y`, which is `y >= x`.
            let (x, y) = if op == VBin::GtU { (n, m) } else { (m, n) };
            a.vmov(t0, y);
            a.p66(PMAXU[lane], t0, x);
            a.p66(PCMPEQ[lane], t0, y);
            not(a, t0, t1);
            a.vmov(d, t0);
        }
        VBin::MinS => two(a, d, n, m, t0, true, |a, x, y| a.p66(PMINS[lane], x, y)),
        VBin::MinU => two(a, d, n, m, t0, true, |a, x, y| a.p66(PMINU[lane], x, y)),
        VBin::MaxS => two(a, d, n, m, t0, true, |a, x, y| a.p66(PMAXS[lane], x, y)),
        VBin::MaxU => two(a, d, n, m, t0, true, |a, x, y| a.p66(PMAXU[lane], x, y)),
        VBin::AddSatS => two(a, d, n, m, t0, true, |a, x, y| {
            a.p66(&[[0x0f, 0xec], [0x0f, 0xed]][lane], x, y);
        }),
        VBin::AddSatU => two(a, d, n, m, t0, true, |a, x, y| {
            a.p66(&[[0x0f, 0xdc], [0x0f, 0xdd]][lane], x, y);
        }),
        VBin::SubSatS => two(a, d, n, m, t0, false, |a, x, y| {
            a.p66(&[[0x0f, 0xe8], [0x0f, 0xe9]][lane], x, y);
        }),
        VBin::SubSatU => two(a, d, n, m, t0, false, |a, x, y| {
            a.p66(&[[0x0f, 0xd8], [0x0f, 0xd9]][lane], x, y);
        }),
        VBin::AvgrU => two(a, d, n, m, t0, true, |a, x, y| {
            a.p66(&[[0x0f, 0xe0], [0x0f, 0xe3]][lane], x, y);
        }),
        // `pmulhrsw` answers 0x8000 for 0x8000 times 0x8000, where the saturation is 0x7FFF.
        VBin::Q15MulRSatS => {
            two(a, d, n, m, t0, true, |a, x, y| {
                a.p66(&[0x0f, 0x38, 0x0b], x, y);
            });
            splat32(a, t0, s.g, 0x8000_8000);
            a.p66(PCMPEQ[1], t0, d);
            a.p66(PXOR, d, t0);
        }
        VBin::Dot => two(a, d, n, m, t0, true, |a, x, y| a.p66(&[0x0f, 0xf5], x, y)),
        VBin::FAdd => two(a, d, n, m, t0, true, |a, x, y| f(a, double, FADD, x, y)),
        VBin::FSub => two(a, d, n, m, t0, false, |a, x, y| f(a, double, FSUB, x, y)),
        VBin::FMul => two(a, d, n, m, t0, true, |a, x, y| f(a, double, FMUL, x, y)),
        VBin::FDiv => two(a, d, n, m, t0, false, |a, x, y| f(a, double, FDIV, x, y)),
        // `minps` answers its second operand for a NaN and for the two zeros, both orders, merged,
        // and a NaN made canonical, quieted, the payload cleared.
        VBin::FMin => {
            a.vmov(t0, n);
            f(a, double, FMIN, t0, m);
            a.vmov(t1, m);
            f(a, double, FMIN, t1, n);
            f(a, double, FOR, t0, t1);
            fcmp(a, double, t1, t0, UNORD);
            f(a, double, FOR, t0, t1);
            if double {
                a.pshift_imm(0x73, 2, t1, 13);
            } else {
                a.pshift_imm(0x72, 2, t1, 10);
            }
            f(a, double, FANDN, t1, t0);
            a.vmov(d, t1);
        }
        VBin::FMax => {
            a.vmov(t0, n);
            f(a, double, FMAX, t0, m);
            a.vmov(t1, m);
            f(a, double, FMAX, t1, n);
            // Where the two disagree. A NaN carried. The sign of a zero and a quiet NaN carried.
            f(a, double, FXOR, t1, t0);
            f(a, double, FOR, t0, t1);
            f(a, double, FSUB, t0, t1);
            fcmp(a, double, t1, t0, UNORD);
            if double {
                a.pshift_imm(0x73, 2, t1, 13);
            } else {
                a.pshift_imm(0x72, 2, t1, 10);
            }
            f(a, double, FANDN, t1, t0);
            a.vmov(d, t1);
        }
        // `pmin(a, b)` is `b < a ? b : a`, which is `minps(b, a)`. `pmax` likewise.
        VBin::FPMin | VBin::FPMax => {
            a.vmov(t0, m);
            f(
                a,
                double,
                if op == VBin::FPMin { FMIN } else { FMAX },
                t0,
                n,
            );
            a.vmov(d, t0);
        }
        VBin::FEq => two(a, d, n, m, t0, true, |a, x, y| fcmp(a, double, x, y, EQ)),
        VBin::FNe => two(a, d, n, m, t0, true, |a, x, y| fcmp(a, double, x, y, NEQ)),
        VBin::FLt => two(a, d, n, m, t0, false, |a, x, y| fcmp(a, double, x, y, LT)),
        VBin::FLe => two(a, d, n, m, t0, false, |a, x, y| fcmp(a, double, x, y, LE)),
        VBin::FGt => two(a, d, m, n, t0, false, |a, x, y| fcmp(a, double, x, y, LT)),
        VBin::FGe => two(a, d, m, n, t0, false, |a, x, y| fcmp(a, double, x, y, LE)),
        VBin::NarrowS => two(a, d, n, m, t0, false, |a, x, y| {
            a.p66(
                if size == 0 {
                    &[0x0f, 0x63]
                } else {
                    &[0x0f, 0x6b]
                },
                x,
                y,
            );
        }),
        VBin::NarrowU => two(a, d, n, m, t0, false, |a, x, y| {
            a.p66(
                if size == 0 {
                    &[0x0f, 0x67]
                } else {
                    &[0x0f, 0x38, 0x2b]
                },
                x,
                y,
            );
        }),
        VBin::ExtMulLowS | VBin::ExtMulHighS | VBin::ExtMulLowU | VBin::ExtMulHighU => {
            let high = matches!(op, VBin::ExtMulHighS | VBin::ExtMulHighU);
            let signed = matches!(op, VBin::ExtMulLowS | VBin::ExtMulHighS);
            ext_mul(a, size, high, signed, d, n, m, s);
        }
        // An index of sixteen or more is zero, added to 0x70 with saturation it has its top bit,
        // which `pshufb` reads as zero.
        VBin::Swizzle => {
            splat32(a, t0, s.g, 0x7070_7070);
            a.p66(&[0x0f, 0xdc], t0, m);
            a.vmov(t1, n);
            a.p66(PSHUFB, t1, t0);
            a.vmov(d, t1);
        }
    }
}

/// The extending multiplies, by the source's lane size.
#[expect(
    clippy::too_many_arguments,
    reason = "the operator's two choices beside its operands"
)]
fn ext_mul(
    a: &mut Assembler,
    size: u32,
    high: bool,
    signed: bool,
    d: XReg,
    n: XReg,
    m: XReg,
    s: Scratch,
) {
    let [t0, t1, _] = s.v;
    match size {
        // The bytes widened to words, then multiplied, the high half moved down first.
        0 => {
            let widen = if signed { PMOVSX[0] } else { PMOVZX[0] };
            if high {
                a.p66_imm(PSHUFD, t0, n, 0xee);
                a.p66(widen, t0, t0);
                a.p66_imm(PSHUFD, t1, m, 0xee);
                a.p66(widen, t1, t1);
            } else {
                a.p66(widen, t0, n);
                a.p66(widen, t1, m);
            }
            a.p66(&[0x0f, 0xd5], t0, t1);
            a.vmov(d, t0);
        }
        // The products' low and high words, interleaved into doublewords.
        1 => {
            a.vmov(t0, n);
            a.p66(&[0x0f, 0xd5], t0, m);
            a.vmov(t1, n);
            a.p66(if signed { &[0x0f, 0xe5] } else { &[0x0f, 0xe4] }, t1, m);
            a.p66(if high { &[0x0f, 0x69] } else { &[0x0f, 0x61] }, t0, t1);
            a.vmov(d, t0);
        }
        // `pmuldq`/`pmuludq` multiply lanes 0 and 2, the wanted pair spread there. `m` is spread
        // first, so that `d` may be either operand and takes the product itself.
        _ => {
            let spread = if high { 0xfa } else { 0x50 };
            a.p66_imm(PSHUFD, t1, m, spread);
            a.p66_imm(PSHUFD, d, n, spread);
            a.p66(
                if signed {
                    &[0x0f, 0x38, 0x28]
                } else {
                    &[0x0f, 0xf4]
                },
                d,
                t1,
            );
        }
    }
}

/// `i64x2.mul`, the low halves' product, and the two cross products shifted up.
pub fn mul64(a: &mut Assembler, d: XReg, n: XReg, m: XReg, s: Scratch) {
    const PMULUDQ: &[u8] = &[0x0f, 0xf4];
    let [t0, t1, _] = s.v;
    a.vmov(t0, n);
    a.pshift_imm(0x73, 2, t0, 32);
    a.p66(PMULUDQ, t0, m);
    a.vmov(t1, m);
    a.pshift_imm(0x73, 2, t1, 32);
    a.p66(PMULUDQ, t1, n);
    a.p66(PADD[3], t0, t1);
    a.pshift_imm(0x73, 6, t0, 32);
    a.vmov(t1, n);
    a.p66(PMULUDQ, t1, m);
    a.p66(PADD[3], t1, t0);
    a.vmov(d, t1);
}

/// A unary operator of lane size `size`, the source's for the extensions.
pub fn un(a: &mut Assembler, op: VUn, size: u32, d: XReg, n: XReg, s: Scratch) {
    let [t0, t1, t2] = s.v;
    let lane = size as usize;
    let double = size == 3;
    match op {
        VUn::Not => {
            a.vones(t0);
            a.p66(PXOR, t0, n);
            a.vmov(d, t0);
        }
        VUn::Neg => {
            a.vzero(t0);
            a.p66(PSUB[lane], t0, n);
            a.vmov(d, t0);
        }
        VUn::Abs if size < 3 => a.p66(PABS[lane], d, n),
        // The sign of each quadword in both its halves, then `(x ^ sign) - sign`.
        VUn::Abs => {
            a.vmov(t1, n);
            a.pshift_imm(0x72, 4, t1, 31);
            a.p66_imm(PSHUFD, t0, t1, 0xf5);
            a.vmov(t1, n);
            a.p66(PXOR, t1, t0);
            a.p66(PSUB[3], t1, t0);
            a.vmov(d, t1);
        }
        // Each nibble looked up in a table of their counts.
        VUn::Popcnt => {
            splat32(a, t0, s.g, 0x0f0f_0f0f);
            a.vmov(t2, n);
            a.pshift_imm(0x71, 2, t2, 4);
            a.p66(PAND, t2, t0);
            a.vmov(t1, n);
            a.p66(PAND, t1, t0);
            a.load64(s.g, 0x0302_0201_0201_0100);
            a.fmov_to_d(t0, s.g);
            a.load64(s.g, 0x0403_0302_0302_0201);
            a.pinsr(3, t0, s.g, 1);
            a.vmov(d, t0);
            a.p66(PSHUFB, d, t1);
            a.p66(PSHUFB, t0, t2);
            a.p66(PADD[0], d, t0);
        }
        VUn::FAbs | VUn::FNeg => {
            a.vones(t0);
            match (op, double) {
                (VUn::FAbs, false) => a.pshift_imm(0x72, 2, t0, 1),
                (VUn::FAbs, true) => a.pshift_imm(0x73, 2, t0, 1),
                (_, false) => a.pshift_imm(0x72, 6, t0, 31),
                (_, true) => a.pshift_imm(0x73, 6, t0, 63),
            }
            a.vmov(d, n);
            f(a, double, if op == VUn::FAbs { FAND } else { FXOR }, d, t0);
        }
        VUn::FSqrt => f(a, double, &[0x0f, 0x51], d, n),
        // `roundps`/`roundpd`, the precision exception left alone.
        VUn::FCeil | VUn::FFloor | VUn::FTrunc | VUn::FNearest => {
            let mode = match op {
                VUn::FNearest => 0,
                VUn::FFloor => 1,
                VUn::FCeil => 2,
                _ => 3,
            };
            a.p66_imm(
                if double {
                    &[0x0f, 0x3a, 0x09]
                } else {
                    &[0x0f, 0x3a, 0x08]
                },
                d,
                n,
                mode | 8,
            );
        }
        VUn::ExtendLowS => a.p66(PMOVSX[lane], d, n),
        VUn::ExtendLowU => a.p66(PMOVZX[lane], d, n),
        VUn::ExtendHighS | VUn::ExtendHighU => {
            a.p66_imm(PSHUFD, t0, n, 0xee);
            a.p66(
                if op == VUn::ExtendHighS {
                    PMOVSX[lane]
                } else {
                    PMOVZX[lane]
                },
                d,
                t0,
            );
        }
        VUn::ExtAddPairwiseS | VUn::ExtAddPairwiseU => {
            let signed = op == VUn::ExtAddPairwiseS;
            if size == 0 {
                // `pmaddubsw` takes its first operand unsigned and its second signed.
                splat32(a, t0, s.g, 0x0101_0101);
                if signed {
                    a.p66(&[0x0f, 0x38, 0x04], t0, n);
                } else {
                    a.vmov(t1, n);
                    a.p66(&[0x0f, 0x38, 0x04], t1, t0);
                    a.vmov(t0, t1);
                }
                a.vmov(d, t0);
            } else {
                // `pmaddwd` by ones. Unsigned, the words shifted down by 0x8000 first and the
                // pairs' 0x10000 added back.
                a.vmov(t1, n);
                if !signed {
                    splat32(a, t0, s.g, 0x8000_8000);
                    a.p66(PXOR, t1, t0);
                }
                splat32(a, t0, s.g, 0x0001_0001);
                a.p66(&[0x0f, 0xf5], t1, t0);
                if !signed {
                    splat32(a, t0, s.g, 0x0001_0000);
                    a.p66(PADD[2], t1, t0);
                }
                a.vmov(d, t1);
            }
        }
        // NaN to zero, then `cvttps2dq`, whose 0x80000000 for a positive past the range is
        // turned to 0x7FFFFFFF.
        VUn::TruncSatS => {
            a.vmov(t1, n);
            a.vmov(t0, n);
            fcmp(a, false, t0, t0, EQ);
            a.pps(FAND, t1, t0);
            a.p66(PXOR, t0, t1);
            a.pf3(&[0x0f, 0x5b], t1, t1);
            a.p66(PAND, t0, t1);
            a.pshift_imm(0x72, 4, t0, 31);
            a.p66(PXOR, t1, t0);
            a.vmov(d, t1);
        }
        // NaN and negatives to zero. A value at or past 2^31 converted less 2^31 and added.
        VUn::TruncSatU => {
            let (w, max, tmp) = (t2, t0, t1);
            a.vmov(w, n);
            a.vzero(tmp);
            a.pps(FMAX, w, tmp);
            a.vones(max);
            a.pshift_imm(0x72, 2, max, 1);
            a.pps(&[0x0f, 0x5b], max, max);
            a.vmov(tmp, w);
            a.pps(FSUB, tmp, max);
            a.pps_imm(FCMP, max, tmp, LE);
            a.pf3(&[0x0f, 0x5b], tmp, tmp);
            a.p66(PXOR, tmp, max);
            a.vzero(max);
            a.p66(PMAXS[2], tmp, max);
            a.pf3(&[0x0f, 0x5b], w, w);
            a.p66(PADD[2], w, tmp);
            a.vmov(d, w);
        }
        VUn::ConvertS => a.pps(&[0x0f, 0x5b], d, n),
        // The low sixteen bits converted exactly, the rest halved, converted, doubled, added.
        VUn::ConvertU => {
            a.vzero(t0);
            a.p66_imm(&[0x0f, 0x3a, 0x0e], t0, n, 0x55);
            a.vmov(t1, n);
            a.p66(PSUB[2], t1, t0);
            a.pps(&[0x0f, 0x5b], t0, t0);
            a.pshift_imm(0x72, 2, t1, 1);
            a.pps(&[0x0f, 0x5b], t1, t1);
            a.pps(FADD, t1, t1);
            a.pps(FADD, t1, t0);
            a.vmov(d, t1);
        }
        // NaN to zero, at most 2147483647.0, then `cvttpd2dq`, which zeroes the high lanes.
        VUn::TruncSatZeroS => {
            a.vmov(t1, n);
            a.vmov(t0, n);
            fcmp(a, true, t0, t0, EQ);
            splat64(a, t2, s.g, 2_147_483_647f64.to_bits());
            a.p66(FAND, t0, t2);
            a.p66(FMIN, t1, t0);
            a.p66(&[0x0f, 0xe6], t1, t1);
            a.vmov(d, t1);
        }
        // Clamped to 0.=4294967295.0, truncated, and its low word read by adding 2^52.
        VUn::TruncSatZeroU => {
            a.vmov(t1, n);
            a.vzero(t0);
            a.p66(FMAX, t1, t0);
            splat64(a, t2, s.g, 4_294_967_295f64.to_bits());
            a.p66(FMIN, t1, t2);
            a.p66_imm(&[0x0f, 0x3a, 0x09], t1, t1, 3 | 8);
            splat64(a, t2, s.g, 0x4330_0000_0000_0000);
            a.p66(FADD, t1, t2);
            a.pps_imm(&[0x0f, 0xc6], t1, t0, 0x88);
            a.vmov(d, t1);
        }
        VUn::ConvertLowS => a.pf3(&[0x0f, 0xe6], d, n),
        // Each word made the low half of the double 2^52 + x, and 2^52 taken off.
        VUn::ConvertLowU => {
            a.vmov(t1, n);
            splat32(a, t0, s.g, 0x4330_0000);
            a.pps(&[0x0f, 0x14], t1, t0);
            splat64(a, t0, s.g, 0x4330_0000_0000_0000);
            a.p66(FSUB, t1, t0);
            a.vmov(d, t1);
        }
        VUn::Demote => a.p66(&[0x0f, 0x5a], d, n),
        VUn::Promote => a.pps(&[0x0f, 0x5a], d, n),
    }
}

/// A shift by an integer in a general register, modulo the lane's width.
///
/// Bytes shift as words, masked or unpacked around it, and a quadword's arithmetic shift is the
/// logical one with its sign shifted alike.
#[expect(
    clippy::too_many_arguments,
    reason = "the shift's three choices beside its operands"
)]
pub fn shift(
    a: &mut Assembler,
    size: u32,
    arithmetic: bool,
    right: bool,
    d: XReg,
    n: XReg,
    count: Reg,
    s: Scratch,
) {
    let [t0, t1, t2] = s.v;
    a.mov_w(s.g, count);
    a.and_imm_w(s.g, ((8u32 << size) - 1) as i32);
    shift_by_register(a, size, arithmetic, right, d, n, s.g, [t0, t1, t2]);
}

/// [`shift`] by a constant.
///
/// Words, doublewords and quadwords by the instruction's own immediate, bytes as the general case.
#[expect(
    clippy::too_many_arguments,
    reason = "the shift's three choices beside its operands"
)]
pub fn shift_by(
    a: &mut Assembler,
    size: u32,
    arithmetic: bool,
    right: bool,
    d: XReg,
    n: XReg,
    count: u32,
    s: Scratch,
) {
    let count = count & ((8 << size) - 1);
    if count == 0 {
        a.vmov(d, n);
        return;
    }
    if size != 0 && !(size == 3 && arithmetic && right) {
        // `/6` left, `/2` right, `/4` arithmetic right, of `66 0F 71|72|73`.
        let digit = match (arithmetic, right) {
            (_, false) => 6,
            (false, true) => 2,
            (true, true) => 4,
        };
        a.vmov(d, n);
        a.pshift_imm(0x70 + size as u8, digit, d, count as u8);
        return;
    }
    a.mov_imm32(s.g, count);
    shift_by_register(a, size, arithmetic, right, d, n, s.g, s.v);
}

/// A shuffle of whole doublewords, in one instruction.
///
/// `pshufd` from one source, or `shufps` from both, covering whole quadwords too. `false`, writing
/// nothing, for any other.
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(
        dead_code,
        reason = "the x64 lowering, built only for x64, is what calls it"
    )
)]
pub(crate) fn shuffle_doublewords(
    a: &mut Assembler,
    d: XReg,
    n: XReg,
    m: XReg,
    lanes: [u8; 16],
    t: XReg,
) -> bool {
    const SHUFPS: &[u8] = &[0x0f, 0xc6];
    // Each doubleword of the result, which of the eight, `n`'s four, then `m`'s, it is.
    let mut from = [0u8; 4];
    for (at, four) in lanes.as_chunks::<4>().0.iter().enumerate() {
        if four[0] % 4 != 0
            || four
                .iter()
                .zip(four[0]..)
                .any(|(&lane, whole)| lane != whole)
        {
            return false;
        }
        from[at] = four[0] / 4;
    }
    let source = |index: u8| if index < 4 { n } else { m };
    let (low, high) = (source(from[0]), source(from[2]));
    if source(from[1]) != low || source(from[3]) != high {
        return false;
    }
    let chosen = from
        .iter()
        .enumerate()
        .fold(0u8, |chosen, (at, &index)| chosen | (index & 3) << (2 * at));
    if low == high {
        a.p66_imm(PSHUFD, d, low, chosen);
    } else if d == high {
        // `shufps` takes the low two from its destination.
        a.vmov(t, low);
        a.pps_imm(SHUFPS, t, high, chosen);
        a.vmov(d, t);
    } else {
        a.vmov(d, low);
        a.pps_imm(SHUFPS, d, high, chosen);
    }
    true
}

/// Every quadword rotated right by `count`, one to sixty-three.
///
/// By `pshufd` for thirty-two, else two shifts by their immediates, joined. `t` is written. `d`
/// may be `n`.
#[cfg_attr(
    not(target_arch = "x86_64"),
    expect(
        dead_code,
        reason = "the x64 lowering, built only for x64, is what calls it"
    )
)]
pub(crate) fn rotate_right(a: &mut Assembler, d: XReg, n: XReg, count: u32, t: XReg) {
    if count == 32 {
        a.p66_imm(PSHUFD, d, n, 0b10_11_00_01);
        return;
    }
    a.vmov(t, n);
    a.pshift_imm(0x73, 6, t, (64 - count) as u8);
    a.vmov(d, n);
    a.pshift_imm(0x73, 2, d, count as u8);
    a.p66(POR, d, t);
}

/// The shifts, the count already in range in `g`.
#[expect(
    clippy::too_many_arguments,
    reason = "the shift's three choices beside its operands"
)]
fn shift_by_register(
    a: &mut Assembler,
    size: u32,
    arithmetic: bool,
    right: bool,
    d: XReg,
    n: XReg,
    g: Reg,
    [t0, t1, t2]: [XReg; 3],
) {
    // `66 0F …` with the count in a vector register, `psll`, `psrl`, `psra` by words, doublewords
    // and quadwords.
    const PSLL: [&[u8]; 3] = [&[0x0f, 0xf1], &[0x0f, 0xf2], &[0x0f, 0xf3]];
    const PSRL: [&[u8]; 3] = [&[0x0f, 0xd1], &[0x0f, 0xd2], &[0x0f, 0xd3]];
    const PSRA: [&[u8]; 2] = [&[0x0f, 0xe1], &[0x0f, 0xe2]];
    match (size, arithmetic, right) {
        (0, _, false) => {
            // The bits a byte's shift would push into the next byte, cleared first.
            a.add_imm_w(g, 8);
            a.fmov_to_s(t0, g);
            a.vones(t1);
            a.p66(PSRL[0], t1, t0);
            a.p66(&[0x0f, 0x67], t1, t1);
            a.vmov(t2, n);
            a.p66(PAND, t2, t1);
            a.sub_imm_w(g, 8);
            a.fmov_to_s(t0, g);
            a.p66(PSLL[0], t2, t0);
            a.vmov(d, t2);
        }
        (0, _, true) => {
            // Each byte the high byte of a word, shifted by eight more, packed back.
            a.add_imm_w(g, 8);
            a.fmov_to_s(t0, g);
            a.vmov(t1, n);
            a.p66(&[0x0f, 0x68], t1, n);
            a.vmov(t2, n);
            a.p66(&[0x0f, 0x60], t2, n);
            let (shift, pack): (&[u8], &[u8]) = if arithmetic {
                (PSRA[0], &[0x0f, 0x63])
            } else {
                (PSRL[0], &[0x0f, 0x67])
            };
            a.p66(shift, t1, t0);
            a.p66(shift, t2, t0);
            a.p66(pack, t2, t1);
            a.vmov(d, t2);
        }
        (3, true, true) => {
            // `((x >>> c) ^ m) - m`, `m` the sign bit shifted the same.
            a.fmov_to_s(t0, g);
            a.vones(t1);
            a.pshift_imm(0x73, 6, t1, 63);
            a.p66(PSRL[2], t1, t0);
            a.vmov(t2, n);
            a.p66(PSRL[2], t2, t0);
            a.p66(PXOR, t2, t1);
            a.p66(PSUB[3], t2, t1);
            a.vmov(d, t2);
        }
        _ => {
            let lane = size as usize - 1;
            let op = match (arithmetic, right) {
                (_, false) => PSLL[lane],
                (false, true) => PSRL[lane],
                (true, true) => PSRA[lane],
            };
            a.fmov_to_s(t0, g);
            a.vmov(t1, n);
            a.p66(op, t1, t0);
            a.vmov(d, t1);
        }
    }
}

/// A general register in every lane.
pub fn splat(a: &mut Assembler, size: u32, d: XReg, value: Reg, s: Scratch) {
    match size {
        0 => {
            a.fmov_to_s(d, value);
            a.vzero(s.v[0]);
            a.p66(PSHUFB, d, s.v[0]);
        }
        1 => {
            a.fmov_to_s(d, value);
            a.pshuflw(d, d, 0);
            a.p66_imm(PSHUFD, d, d, 0);
        }
        2 => {
            a.fmov_to_s(d, value);
            a.p66_imm(PSHUFD, d, d, 0);
        }
        _ => {
            a.fmov_to_d(d, value);
            a.p66(PUNPCKLQDQ, d, d);
        }
    }
}

/// A float in every lane.
pub fn splat_f(a: &mut Assembler, single: bool, d: XReg, n: XReg) {
    if single {
        a.vmov(d, n);
        a.pps_imm(&[0x0f, 0xc6], d, d, 0);
    } else {
        a.movddup(d, n);
    }
}

/// A lane into a general register, sign-extended where `signed`.
pub fn extract(a: &mut Assembler, size: u32, signed: bool, d: Reg, n: XReg, lane: u32) {
    a.pextr(size, d, n, lane as u8);
    match (size, signed) {
        (0, true) => a.sxtb_w(d, d),
        (1, true) => a.sxth_w(d, d),
        _ => {}
    }
}

/// A float lane into lane zero of `d`. The rest of `d` is not read.
pub fn extract_f(a: &mut Assembler, single: bool, d: XReg, n: XReg, lane: u32) {
    match (single, lane) {
        (_, 0) => a.vmov(d, n),
        (true, _) => a.p66_imm(PSHUFD, d, n, lane as u8),
        (false, _) => a.p66_imm(PSHUFD, d, n, 0xee),
    }
}

/// `n` with a lane replaced by a general register.
pub fn replace(a: &mut Assembler, size: u32, d: XReg, n: XReg, lane: u32, value: Reg) {
    a.vmov(d, n);
    a.pinsr(size, d, value, lane as u8);
}

/// `n` with a lane replaced by a float's lane zero.
pub fn replace_f(
    a: &mut Assembler,
    single: bool,
    d: XReg,
    n: XReg,
    lane: u32,
    value: XReg,
    s: Scratch,
) {
    let value = if value == d && d != n {
        a.vmov(s.v[0], value);
        s.v[0]
    } else {
        value
    };
    a.vmov(d, n);
    match (single, lane) {
        // `insertps`, the source's lane zero into lane `lane`.
        (true, _) => a.p66_imm(&[0x0f, 0x3a, 0x21], d, value, (lane as u8) << 4),
        (false, 0) => a.pf2(&[0x0f, 0x10], d, value),
        (false, _) => a.pps(&[0x0f, 0x16], d, value),
    }
}

/// `i8x16.shuffle` by the sixteen indices at `mask`, each below thirty-two.
///
/// `pshufb` of each operand by its own indices, the others top-bit set, and the two merged.
pub fn shuffle(a: &mut Assembler, d: XReg, n: XReg, m: XReg, mask: Label, s: Scratch) {
    let [t0, t1, t2] = s.v;
    a.ldr_q_label(t0, mask);
    splat32(a, t1, s.g, 0x7070_7070);
    a.vmov(t2, t0);
    a.p66(&[0x0f, 0xdc], t2, t1);
    splat32(a, t1, s.g, 0x1010_1010);
    a.p66(PSUB[0], t0, t1);
    a.vmov(t1, m);
    a.p66(PSHUFB, t1, t0);
    a.vmov(t0, n);
    a.p66(PSHUFB, t0, t2);
    a.p66(POR, t0, t1);
    a.vmov(d, t0);
}

/// `v128.bitselect`, `((n ^ m) & mask) ^ m`.
pub fn bitselect(a: &mut Assembler, d: XReg, n: XReg, m: XReg, mask: XReg, s: Scratch) {
    let t0 = s.v[0];
    a.vmov(t0, n);
    a.p66(PXOR, t0, m);
    a.p66(PAND, t0, mask);
    a.p66(PXOR, t0, m);
    a.vmov(d, t0);
}

/// `v128.any_true`, one where any bit is.
pub fn any_true(a: &mut Assembler, d: Reg, n: XReg) {
    a.p66(&[0x0f, 0x38, 0x17], n, n);
    a.cset_w(d, Cond::Ne);
}

/// `all_true`, one where no lane is zero.
pub fn all_true(a: &mut Assembler, size: u32, d: Reg, n: XReg, s: Scratch) {
    let t0 = s.v[0];
    a.vzero(t0);
    a.p66(PCMPEQ[size as usize], t0, n);
    a.p66(&[0x0f, 0x38, 0x17], t0, t0);
    a.cset_w(d, Cond::E);
}

/// `bitmask`, each lane's top bit.
///
/// Words are packed to bytes first, into the high half, whose bits shift up by eight.
pub fn bitmask(a: &mut Assembler, size: u32, d: Reg, n: XReg, s: Scratch) {
    match size {
        0 => a.pmovmskb(d, n),
        1 => {
            a.p66(&[0x0f, 0x63], s.v[0], n);
            a.pmovmskb(d, s.v[0]);
            a.shr_imm_w(d, 8);
        }
        2 => a.movmskps(d, n),
        _ => a.movmskpd(d, n),
    }
}
