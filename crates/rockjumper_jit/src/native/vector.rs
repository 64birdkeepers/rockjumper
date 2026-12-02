// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly's vector operators, as both tiers name them to either machine.
//!
//! [`vector_arm64`] and [`vector_x64`] write their instructions.
//!
//! [`vector_arm64`]: super::vector_arm64
//! [`vector_x64`]: super::vector_x64

/// The vector instructions with two vector operands, by WebAssembly's names.
///
/// With the lane size, 0 for bytes through 3 for 64-bit lanes, floats 2 for `f32x4`, 3 for `f64x2`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum VBin {
    /// `add`, wrapping.
    Add,
    /// `sub`, wrapping.
    Sub,
    /// `mul`, wrapping.
    Mul,
    /// `v128.and`.
    And,
    /// `v128.andnot`, the first's bits where the second's are clear.
    AndNot,
    /// `v128.or`.
    Or,
    /// `v128.xor`.
    Xor,
    /// `eq`, all ones where equal.
    Eq,
    /// `ne`, all ones where not equal.
    Ne,
    /// `lt_s`.
    LtS,
    /// `lt_u`.
    LtU,
    /// `gt_s`.
    GtS,
    /// `gt_u`.
    GtU,
    /// `le_s`.
    LeS,
    /// `le_u`.
    LeU,
    /// `ge_s`.
    GeS,
    /// `ge_u`.
    GeU,
    /// `min_s`.
    MinS,
    /// `min_u`.
    MinU,
    /// `max_s`.
    MaxS,
    /// `max_u`.
    MaxU,
    /// `add_sat_s`.
    AddSatS,
    /// `add_sat_u`.
    AddSatU,
    /// `sub_sat_s`.
    SubSatS,
    /// `sub_sat_u`.
    SubSatU,
    /// `avgr_u`, the unsigned average, rounded up.
    AvgrU,
    /// `i16x8.q15mulr_sat_s`.
    Q15MulRSatS,
    /// `i32x4.dot_i16x8_s`.
    Dot,
    /// `add` of floats.
    FAdd,
    /// `sub` of floats.
    FSub,
    /// `mul` of floats.
    FMul,
    /// `div` of floats.
    FDiv,
    /// `min` of floats, a NaN where either is, and `-0` below `+0`.
    FMin,
    /// `max` of floats, a NaN where either is, and `+0` above `-0`.
    FMax,
    /// `pmin`, the second where it is less than the first, else the first.
    FPMin,
    /// `pmax`, the second where the first is less than it, else the first.
    FPMax,
    /// `eq` of floats.
    FEq,
    /// `ne` of floats.
    FNe,
    /// `lt` of floats.
    FLt,
    /// `gt` of floats.
    FGt,
    /// `le` of floats.
    FLe,
    /// `ge` of floats.
    FGe,
    /// `narrow` of two vectors of the next lane size up, signed.
    NarrowS,
    /// `narrow` of two vectors of the next lane size up, unsigned.
    NarrowU,
    /// `extmul_low`, signed.
    ExtMulLowS,
    /// `extmul_high`, signed.
    ExtMulHighS,
    /// `extmul_low`, unsigned.
    ExtMulLowU,
    /// `extmul_high`, unsigned.
    ExtMulHighU,
    /// `swizzle`, the first's bytes chosen by the second's.
    Swizzle,
}

/// The vector instructions with one vector operand.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum VUn {
    /// `v128.not`.
    Not,
    /// `neg`, wrapping.
    Neg,
    /// `abs`, wrapping.
    Abs,
    /// `i8x16.popcnt`.
    Popcnt,
    /// `abs` of floats.
    FAbs,
    /// `neg` of floats.
    FNeg,
    /// `sqrt` of floats.
    FSqrt,
    /// `ceil` of floats.
    FCeil,
    /// `floor` of floats.
    FFloor,
    /// `trunc` of floats.
    FTrunc,
    /// `nearest` of floats, ties to even.
    FNearest,
    /// `extend_low`, signed, `size` being the source's.
    ExtendLowS,
    /// `extend_high`, signed.
    ExtendHighS,
    /// `extend_low`, unsigned.
    ExtendLowU,
    /// `extend_high`, unsigned.
    ExtendHighU,
    /// `extadd_pairwise`, signed, each pair of lanes added into one twice as wide.
    ExtAddPairwiseS,
    /// `extadd_pairwise`, unsigned.
    ExtAddPairwiseU,
    /// `i32x4.trunc_sat_f32x4_s`.
    TruncSatS,
    /// `i32x4.trunc_sat_f32x4_u`.
    TruncSatU,
    /// `f32x4.convert_i32x4_s`.
    ConvertS,
    /// `f32x4.convert_i32x4_u`.
    ConvertU,
    /// `i32x4.trunc_sat_f64x2_s_zero`.
    TruncSatZeroS,
    /// `i32x4.trunc_sat_f64x2_u_zero`.
    TruncSatZeroU,
    /// `f64x2.convert_low_i32x4_s`.
    ConvertLowS,
    /// `f64x2.convert_low_i32x4_u`.
    ConvertLowU,
    /// `f32x4.demote_f64x2_zero`.
    Demote,
    /// `f64x2.promote_low_f32x4`.
    Promote,
}
