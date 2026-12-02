// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The vector instructions.
//!
//! A `v128` is two words on the numeric stack, low half first, a `u128` here. Most operations are
//! one line over a lane helper, and only those moving data between lanes are written out. The
//! interpreter loops over lanes, since it cannot keep vector registers between instructions.

use super::runtime::Trap;

/// Takes a vector off the numeric stack.
#[inline]
pub(crate) fn pop(nums: &mut Vec<u64>) -> u128 {
    let high = nums.pop().unwrap_or(0);
    let low = nums.pop().unwrap_or(0);
    (u128::from(high) << 64) | u128::from(low)
}

/// Puts one on.
#[inline]
pub(crate) fn push(nums: &mut Vec<u64>, value: u128) {
    nums.push(value as u64);
    nums.push((value >> 64) as u64);
}

macro_rules! lanes {
    ($read:ident, $write:ident, $kind:ty, $count:expr, $width:expr) => {
        #[inline]
        fn $read(value: u128) -> [$kind; $count] {
            let bytes = value.to_le_bytes();
            let mut out = [<$kind>::default(); $count];
            for (at, lane) in out.iter_mut().enumerate() {
                let mut piece = [0u8; $width];
                piece.copy_from_slice(&bytes[at * $width..(at + 1) * $width]);
                *lane = <$kind>::from_le_bytes(piece);
            }
            out
        }

        #[inline]
        fn $write(lanes: [$kind; $count]) -> u128 {
            let mut bytes = [0u8; 16];
            for (at, lane) in lanes.iter().enumerate() {
                bytes[at * $width..(at + 1) * $width].copy_from_slice(&lane.to_le_bytes());
            }
            u128::from_le_bytes(bytes)
        }
    };
}

lanes!(i8s, put_i8s, i8, 16, 1);
lanes!(u8s, put_u8s, u8, 16, 1);
lanes!(i16s, put_i16s, i16, 8, 2);
lanes!(u16s, put_u16s, u16, 8, 2);
lanes!(i32s, put_i32s, i32, 4, 4);
lanes!(u32s, put_u32s, u32, 4, 4);
lanes!(i64s, put_i64s, i64, 2, 8);
lanes!(u64s, put_u64s, u64, 2, 8);
lanes!(f32s, put_f32s, f32, 4, 4);
lanes!(f64s, put_f64s, f64, 2, 8);

macro_rules! define_unary {
    ($name:ident, $read:ident, $write:ident, $kind:ty, $count:expr) => {
        #[inline]
        fn $name(value: u128, f: impl Fn($kind) -> $kind) -> u128 {
            let mut lanes = $read(value);
            for lane in &mut lanes {
                *lane = f(*lane);
            }
            $write(lanes)
        }
    };
}

macro_rules! define_binary {
    ($name:ident, $read:ident, $write:ident, $kind:ty, $count:expr) => {
        #[inline]
        fn $name(first: u128, second: u128, f: impl Fn($kind, $kind) -> $kind) -> u128 {
            let (a, b) = ($read(first), $read(second));
            let mut out = [<$kind>::default(); $count];
            for at in 0..$count {
                out[at] = f(a[at], b[at]);
            }
            $write(out)
        }
    };
}

macro_rules! define_compare {
    ($name:ident, $read:ident, $write:ident, $kind:ty, $mask:ty, $count:expr) => {
        /// A comparison leaves all ones where it held and all zeros where it did not.
        #[inline]
        fn $name(first: u128, second: u128, f: impl Fn($kind, $kind) -> bool) -> u128 {
            let (a, b) = ($read(first), $read(second));
            let mut out = [<$mask>::default(); $count];
            for at in 0..$count {
                out[at] = if f(a[at], b[at]) { !0 } else { 0 };
            }
            $write(out)
        }
    };
}

define_unary!(un_i8, i8s, put_i8s, i8, 16);
define_unary!(un_i16, i16s, put_i16s, i16, 8);
define_unary!(un_i32, i32s, put_i32s, i32, 4);
define_unary!(un_i64, i64s, put_i64s, i64, 2);
define_unary!(un_f32, f32s, put_f32s, f32, 4);
define_unary!(un_f64, f64s, put_f64s, f64, 2);

define_binary!(bin_i8, i8s, put_i8s, i8, 16);
define_binary!(bin_u8, u8s, put_u8s, u8, 16);
define_binary!(bin_i16, i16s, put_i16s, i16, 8);
define_binary!(bin_u16, u16s, put_u16s, u16, 8);
define_binary!(bin_i32, i32s, put_i32s, i32, 4);
define_binary!(bin_u32, u32s, put_u32s, u32, 4);
define_binary!(bin_i64, i64s, put_i64s, i64, 2);
define_binary!(bin_f32, f32s, put_f32s, f32, 4);
define_binary!(bin_f64, f64s, put_f64s, f64, 2);

define_compare!(cmp_i8, i8s, put_i8s, i8, i8, 16);
define_compare!(cmp_u8, u8s, put_u8s, u8, u8, 16);
define_compare!(cmp_i16, i16s, put_i16s, i16, i16, 8);
define_compare!(cmp_u16, u16s, put_u16s, u16, u16, 8);
define_compare!(cmp_i32, i32s, put_i32s, i32, i32, 4);
define_compare!(cmp_u32, u32s, put_u32s, u32, u32, 4);
define_compare!(cmp_i64, i64s, put_i64s, i64, i64, 2);
define_compare!(cmp_f32, f32s, put_i32s, f32, i32, 4);
define_compare!(cmp_f64, f64s, put_i64s, f64, i64, 2);

/// A shift's count is taken modulo the lane width, as every wasm shift is.
#[inline]
fn shift(count: u64, width: u32) -> u32 {
    (count % u64::from(width)) as u32
}

/// Every vector instruction but loads, stores and lane-naming ones.
///
/// # Errors
/// None of them can trap. The result keeps the caller's dispatch uniform.
pub(crate) fn run(code: u16, nums: &mut Vec<u64>) -> Result<(), Trap> {
    match code {
        15 => {
            let value = nums.pop().unwrap_or(0) as u8;
            push(nums, put_u8s([value; 16]));
        }
        16 => {
            let value = nums.pop().unwrap_or(0) as u16;
            push(nums, put_u16s([value; 8]));
        }
        17 => {
            let value = nums.pop().unwrap_or(0) as u32;
            push(nums, put_u32s([value; 4]));
        }
        18 => {
            let value = nums.pop().unwrap_or(0);
            push(nums, put_u64s([value; 2]));
        }
        19 => {
            let value = f32::from_bits(nums.pop().unwrap_or(0) as u32);
            push(nums, put_f32s([value; 4]));
        }
        20 => {
            let value = f64::from_bits(nums.pop().unwrap_or(0));
            push(nums, put_f64s([value; 2]));
        }

        14 | 256 => {
            let picks = pop(nums);
            let source = pop(nums);
            let (from, indices) = (u8s(source), u8s(picks));
            let mut out = [0u8; 16];
            for at in 0..16 {
                let index = indices[at];
                out[at] = if index < 16 { from[index as usize] } else { 0 };
            }
            push(nums, put_u8s(out));
        }

        35 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x == y)),
        36 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x != y)),
        37 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x < y)),
        38 => binary(nums, |a, b| cmp_u8(a, b, |x, y| x < y)),
        39 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x > y)),
        40 => binary(nums, |a, b| cmp_u8(a, b, |x, y| x > y)),
        41 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x <= y)),
        42 => binary(nums, |a, b| cmp_u8(a, b, |x, y| x <= y)),
        43 => binary(nums, |a, b| cmp_i8(a, b, |x, y| x >= y)),
        44 => binary(nums, |a, b| cmp_u8(a, b, |x, y| x >= y)),
        45 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x == y)),
        46 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x != y)),
        47 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x < y)),
        48 => binary(nums, |a, b| cmp_u16(a, b, |x, y| x < y)),
        49 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x > y)),
        50 => binary(nums, |a, b| cmp_u16(a, b, |x, y| x > y)),
        51 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x <= y)),
        52 => binary(nums, |a, b| cmp_u16(a, b, |x, y| x <= y)),
        53 => binary(nums, |a, b| cmp_i16(a, b, |x, y| x >= y)),
        54 => binary(nums, |a, b| cmp_u16(a, b, |x, y| x >= y)),
        55 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x == y)),
        56 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x != y)),
        57 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x < y)),
        58 => binary(nums, |a, b| cmp_u32(a, b, |x, y| x < y)),
        59 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x > y)),
        60 => binary(nums, |a, b| cmp_u32(a, b, |x, y| x > y)),
        61 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x <= y)),
        62 => binary(nums, |a, b| cmp_u32(a, b, |x, y| x <= y)),
        63 => binary(nums, |a, b| cmp_i32(a, b, |x, y| x >= y)),
        64 => binary(nums, |a, b| cmp_u32(a, b, |x, y| x >= y)),
        65 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x == y)),
        66 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x != y)),
        67 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x < y)),
        68 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x > y)),
        69 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x <= y)),
        70 => binary(nums, |a, b| cmp_f32(a, b, |x, y| x >= y)),
        71 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x == y)),
        72 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x != y)),
        73 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x < y)),
        74 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x > y)),
        75 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x <= y)),
        76 => binary(nums, |a, b| cmp_f64(a, b, |x, y| x >= y)),
        214 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x == y)),
        215 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x != y)),
        216 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x < y)),
        217 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x > y)),
        218 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x <= y)),
        219 => binary(nums, |a, b| cmp_i64(a, b, |x, y| x >= y)),

        77 => unary(nums, |a| !a),
        78 => binary(nums, |a, b| a & b),
        79 => binary(nums, |a, b| a & !b),
        80 => binary(nums, |a, b| a | b),
        81 => binary(nums, |a, b| a ^ b),
        82 | 265..=268 => {
            let mask = pop(nums);
            let second = pop(nums);
            let first = pop(nums);
            push(nums, (first & mask) | (second & !mask));
        }
        83 => {
            let value = pop(nums);
            nums.push(u64::from(value != 0));
        }

        99 => all_true(nums, |value| i8s(value).iter().all(|&lane| lane != 0)),
        131 => all_true(nums, |value| i16s(value).iter().all(|&lane| lane != 0)),
        163 => all_true(nums, |value| i32s(value).iter().all(|&lane| lane != 0)),
        195 => all_true(nums, |value| i64s(value).iter().all(|&lane| lane != 0)),
        100 => bitmask(nums, |value| {
            i8s(value).iter().map(|&lane| u32::from(lane < 0)).collect()
        }),
        132 => bitmask(nums, |value| {
            i16s(value)
                .iter()
                .map(|&lane| u32::from(lane < 0))
                .collect()
        }),
        164 => bitmask(nums, |value| {
            i32s(value)
                .iter()
                .map(|&lane| u32::from(lane < 0))
                .collect()
        }),
        196 => bitmask(nums, |value| {
            i64s(value)
                .iter()
                .map(|&lane| u32::from(lane < 0))
                .collect()
        }),

        96 => unary(nums, |a| un_i8(a, i8::wrapping_abs)),
        97 => unary(nums, |a| un_i8(a, i8::wrapping_neg)),
        98 => unary(nums, |a| un_i8(a, |x| x.count_ones() as i8)),
        107 => shifted(nums, |a, count| {
            un_i8(a, |x| x.wrapping_shl(shift(count, 8)))
        }),
        108 => shifted(nums, |a, count| {
            un_i8(a, |x| x.wrapping_shr(shift(count, 8)))
        }),
        109 => shifted(nums, |a, count| {
            let by = shift(count, 8);
            bin_u8(a, a, move |x, _| x.wrapping_shr(by))
        }),
        110 => binary(nums, |a, b| bin_i8(a, b, i8::wrapping_add)),
        111 => binary(nums, |a, b| bin_i8(a, b, i8::saturating_add)),
        112 => binary(nums, |a, b| bin_u8(a, b, u8::saturating_add)),
        113 => binary(nums, |a, b| bin_i8(a, b, i8::wrapping_sub)),
        114 => binary(nums, |a, b| bin_i8(a, b, i8::saturating_sub)),
        115 => binary(nums, |a, b| bin_u8(a, b, u8::saturating_sub)),
        118 => binary(nums, |a, b| bin_i8(a, b, i8::min)),
        119 => binary(nums, |a, b| bin_u8(a, b, u8::min)),
        120 => binary(nums, |a, b| bin_i8(a, b, i8::max)),
        121 => binary(nums, |a, b| bin_u8(a, b, u8::max)),
        123 => binary(nums, |a, b| {
            bin_u8(a, b, |x, y| (u16::from(x) + u16::from(y)).div_ceil(2) as u8)
        }),

        128 => unary(nums, |a| un_i16(a, i16::wrapping_abs)),
        129 => unary(nums, |a| un_i16(a, i16::wrapping_neg)),
        130 | 273 => binary(nums, |a, b| {
            bin_i16(a, b, |x, y| {
                let product = (i32::from(x) * i32::from(y) + 0x4000) >> 15;
                product.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
            })
        }),
        139 => shifted(nums, |a, count| {
            un_i16(a, |x| x.wrapping_shl(shift(count, 16)))
        }),
        140 => shifted(nums, |a, count| {
            un_i16(a, |x| x.wrapping_shr(shift(count, 16)))
        }),
        141 => shifted(nums, |a, count| {
            let by = shift(count, 16);
            bin_u16(a, a, move |x, _| x.wrapping_shr(by))
        }),
        142 => binary(nums, |a, b| bin_i16(a, b, i16::wrapping_add)),
        143 => binary(nums, |a, b| bin_i16(a, b, i16::saturating_add)),
        144 => binary(nums, |a, b| bin_u16(a, b, u16::saturating_add)),
        145 => binary(nums, |a, b| bin_i16(a, b, i16::wrapping_sub)),
        146 => binary(nums, |a, b| bin_i16(a, b, i16::saturating_sub)),
        147 => binary(nums, |a, b| bin_u16(a, b, u16::saturating_sub)),
        149 => binary(nums, |a, b| bin_i16(a, b, i16::wrapping_mul)),
        150 => binary(nums, |a, b| bin_i16(a, b, i16::min)),
        151 => binary(nums, |a, b| bin_u16(a, b, u16::min)),
        152 => binary(nums, |a, b| bin_i16(a, b, i16::max)),
        153 => binary(nums, |a, b| bin_u16(a, b, u16::max)),
        155 => binary(nums, |a, b| {
            bin_u16(a, b, |x, y| {
                (u32::from(x) + u32::from(y)).div_ceil(2) as u16
            })
        }),

        160 => unary(nums, |a| un_i32(a, i32::wrapping_abs)),
        161 => unary(nums, |a| un_i32(a, i32::wrapping_neg)),
        171 => shifted(nums, |a, count| {
            un_i32(a, |x| x.wrapping_shl(shift(count, 32)))
        }),
        172 => shifted(nums, |a, count| {
            un_i32(a, |x| x.wrapping_shr(shift(count, 32)))
        }),
        173 => shifted(nums, |a, count| {
            let by = shift(count, 32);
            bin_u32(a, a, move |x, _| x.wrapping_shr(by))
        }),
        174 => binary(nums, |a, b| bin_i32(a, b, i32::wrapping_add)),
        177 => binary(nums, |a, b| bin_i32(a, b, i32::wrapping_sub)),
        181 => binary(nums, |a, b| bin_i32(a, b, i32::wrapping_mul)),
        182 => binary(nums, |a, b| bin_i32(a, b, i32::min)),
        183 => binary(nums, |a, b| bin_u32(a, b, u32::min)),
        184 => binary(nums, |a, b| bin_i32(a, b, i32::max)),
        185 => binary(nums, |a, b| bin_u32(a, b, u32::max)),

        192 => unary(nums, |a| un_i64(a, i64::wrapping_abs)),
        193 => unary(nums, |a| un_i64(a, i64::wrapping_neg)),
        203 => shifted(nums, |a, count| {
            un_i64(a, |x| x.wrapping_shl(shift(count, 64)))
        }),
        204 => shifted(nums, |a, count| {
            un_i64(a, |x| x.wrapping_shr(shift(count, 64)))
        }),
        205 => shifted(nums, |a, count| {
            let by = shift(count, 64);
            let mut lanes = u64s(a);
            for lane in &mut lanes {
                *lane = lane.wrapping_shr(by);
            }
            put_u64s(lanes)
        }),
        206 => binary(nums, |a, b| bin_i64(a, b, i64::wrapping_add)),
        209 => binary(nums, |a, b| bin_i64(a, b, i64::wrapping_sub)),
        213 => binary(nums, |a, b| bin_i64(a, b, i64::wrapping_mul)),

        103 => unary(nums, |a| un_f32(a, f32::ceil)),
        104 => unary(nums, |a| un_f32(a, f32::floor)),
        105 => unary(nums, |a| un_f32(a, f32::trunc)),
        106 => unary(nums, |a| un_f32(a, f32::round_ties_even)),
        116 => unary(nums, |a| un_f64(a, f64::ceil)),
        117 => unary(nums, |a| un_f64(a, f64::floor)),
        122 => unary(nums, |a| un_f64(a, f64::trunc)),
        148 => unary(nums, |a| un_f64(a, f64::round_ties_even)),
        224 => unary(nums, |a| un_f32(a, f32::abs)),
        225 => unary(nums, |a| un_f32(a, |x| -x)),
        227 => unary(nums, |a| un_f32(a, f32::sqrt)),
        228 => binary(nums, |a, b| bin_f32(a, b, |x, y| x + y)),
        229 => binary(nums, |a, b| bin_f32(a, b, |x, y| x - y)),
        230 => binary(nums, |a, b| bin_f32(a, b, |x, y| x * y)),
        231 => binary(nums, |a, b| bin_f32(a, b, |x, y| x / y)),
        232 | 269 => binary(nums, |a, b| bin_f32(a, b, super::exec::min32)),
        233 | 270 => binary(nums, |a, b| bin_f32(a, b, super::exec::max32)),
        234 => binary(nums, |a, b| bin_f32(a, b, |x, y| if y < x { y } else { x })),
        235 => binary(nums, |a, b| bin_f32(a, b, |x, y| if x < y { y } else { x })),
        236 => unary(nums, |a| un_f64(a, f64::abs)),
        237 => unary(nums, |a| un_f64(a, |x| -x)),
        239 => unary(nums, |a| un_f64(a, f64::sqrt)),
        240 => binary(nums, |a, b| bin_f64(a, b, |x, y| x + y)),
        241 => binary(nums, |a, b| bin_f64(a, b, |x, y| x - y)),
        242 => binary(nums, |a, b| bin_f64(a, b, |x, y| x * y)),
        243 => binary(nums, |a, b| bin_f64(a, b, |x, y| x / y)),
        244 | 271 => binary(nums, |a, b| bin_f64(a, b, super::exec::min64)),
        245 | 272 => binary(nums, |a, b| bin_f64(a, b, super::exec::max64)),
        246 => binary(nums, |a, b| bin_f64(a, b, |x, y| if y < x { y } else { x })),
        247 => binary(nums, |a, b| bin_f64(a, b, |x, y| if x < y { y } else { x })),

        101 => narrow(nums, true, true),
        102 => narrow(nums, true, false),
        133 => narrow(nums, false, true),
        134 => narrow(nums, false, false),
        135..=138 => extend(nums, 8, code == 136 || code == 138, code >= 137),
        167..=170 => extend(nums, 16, code == 168 || code == 170, code >= 169),
        199..=202 => extend(nums, 32, code == 200 || code == 202, code >= 201),
        124 | 125 => extadd(nums, 8, code == 125),
        126 | 127 => extadd(nums, 16, code == 127),
        156..=159 => extmul(nums, 8, code == 157 || code == 159, code >= 158),
        188..=191 => extmul(nums, 16, code == 189 || code == 191, code >= 190),
        220..=223 => extmul(nums, 32, code == 221 || code == 223, code >= 222),
        186 => {
            let second = pop(nums);
            let first = pop(nums);
            let (a, b) = (i16s(first), i16s(second));
            let mut out = [0i32; 4];
            // Two products of the most negative lanes sum past the lane, which wraps.
            for at in 0..4 {
                out[at] = (i32::from(a[at * 2]) * i32::from(b[at * 2]))
                    .wrapping_add(i32::from(a[at * 2 + 1]) * i32::from(b[at * 2 + 1]));
            }
            push(nums, put_i32s(out));
        }
        274 => {
            let second = pop(nums);
            let first = pop(nums);
            let (a, b) = (i8s(first), i8s(second));
            let mut out = [0i16; 8];
            for at in 0..8 {
                // Signed products with their sum wrapped, one answer relaxed semantics allow, as
                // ARM's `smull` and `addp`.
                let low = i32::from(a[at * 2]) * i32::from(b[at * 2]);
                let high = i32::from(a[at * 2 + 1]) * i32::from(b[at * 2 + 1]);
                out[at] = (low + high) as i16;
            }
            push(nums, put_i16s(out));
        }
        275 => {
            let third = pop(nums);
            let second = pop(nums);
            let first = pop(nums);
            let (a, b, c) = (i8s(first), i8s(second), i32s(third));
            let mut out = [0i32; 4];
            for at in 0..4 {
                let mut sum = c[at];
                for step in 0..4 {
                    let lane = at * 4 + step;
                    sum = sum.wrapping_add(i32::from(a[lane]) * i32::from(b[lane]));
                }
                out[at] = sum;
            }
            push(nums, put_i32s(out));
        }

        94 => {
            let value = pop(nums);
            let wide = f64s(value);
            push(nums, put_f32s([wide[0] as f32, wide[1] as f32, 0.0, 0.0]));
        }
        95 => {
            let value = pop(nums);
            let narrow = f32s(value);
            push(nums, put_f64s([f64::from(narrow[0]), f64::from(narrow[1])]));
        }
        248 | 257 => {
            let value = pop(nums);
            let floats = f32s(value);
            let mut out = [0i32; 4];
            for at in 0..4 {
                out[at] = floats[at] as i32;
            }
            push(nums, put_i32s(out));
        }
        249 | 258 => {
            let value = pop(nums);
            let floats = f32s(value);
            let mut out = [0u32; 4];
            for at in 0..4 {
                out[at] = floats[at] as u32;
            }
            push(nums, put_u32s(out));
        }
        250 => {
            let value = pop(nums);
            let whole = i32s(value);
            let mut out = [0f32; 4];
            for at in 0..4 {
                out[at] = whole[at] as f32;
            }
            push(nums, put_f32s(out));
        }
        251 => {
            let value = pop(nums);
            let whole = u32s(value);
            let mut out = [0f32; 4];
            for at in 0..4 {
                out[at] = whole[at] as f32;
            }
            push(nums, put_f32s(out));
        }
        252 | 259 => {
            let value = pop(nums);
            let wide = f64s(value);
            push(nums, put_i32s([wide[0] as i32, wide[1] as i32, 0, 0]));
        }
        253 | 260 => {
            let value = pop(nums);
            let wide = f64s(value);
            push(nums, put_u32s([wide[0] as u32, wide[1] as u32, 0, 0]));
        }
        254 => {
            let value = pop(nums);
            let whole = i32s(value);
            push(nums, put_f64s([f64::from(whole[0]), f64::from(whole[1])]));
        }
        255 => {
            let value = pop(nums);
            let whole = u32s(value);
            push(nums, put_f64s([f64::from(whole[0]), f64::from(whole[1])]));
        }

        261 | 262 => {
            let third = pop(nums);
            let second = pop(nums);
            let first = pop(nums);
            let (a, b, c) = (f32s(first), f32s(second), f32s(third));
            let mut out = [0f32; 4];
            for at in 0..4 {
                let product = if code == 262 {
                    -(a[at] * b[at])
                } else {
                    a[at] * b[at]
                };
                out[at] = product + c[at];
            }
            push(nums, put_f32s(out));
        }
        263 | 264 => {
            let third = pop(nums);
            let second = pop(nums);
            let first = pop(nums);
            let (a, b, c) = (f64s(first), f64s(second), f64s(third));
            let mut out = [0f64; 2];
            for at in 0..2 {
                let product = if code == 264 {
                    -(a[at] * b[at])
                } else {
                    a[at] * b[at]
                };
                out[at] = product + c[at];
            }
            push(nums, put_f64s(out));
        }

        _ => return Err(Trap::Unreachable),
    }
    Ok(())
}

/// `extract_lane` and `replace_lane`, which are the two that name one.
pub(crate) fn lane_op(code: u16, lane: u8, nums: &mut Vec<u64>) {
    let at = lane as usize;
    match code {
        21 => {
            let value = pop(nums);
            nums.push(u64::from(i32::from(i8s(value)[at]) as u32));
        }
        22 => {
            let value = pop(nums);
            nums.push(u64::from(u32::from(u8s(value)[at])));
        }
        23 => {
            let scalar = nums.pop().unwrap_or(0) as u8;
            let value = pop(nums);
            let mut lanes = u8s(value);
            lanes[at] = scalar;
            push(nums, put_u8s(lanes));
        }
        24 => {
            let value = pop(nums);
            nums.push(u64::from(i32::from(i16s(value)[at]) as u32));
        }
        25 => {
            let value = pop(nums);
            nums.push(u64::from(u32::from(u16s(value)[at])));
        }
        26 => {
            let scalar = nums.pop().unwrap_or(0) as u16;
            let value = pop(nums);
            let mut lanes = u16s(value);
            lanes[at] = scalar;
            push(nums, put_u16s(lanes));
        }
        27 | 31 => {
            let value = pop(nums);
            nums.push(u64::from(u32s(value)[at]));
        }
        28 | 32 => {
            let scalar = nums.pop().unwrap_or(0) as u32;
            let value = pop(nums);
            let mut lanes = u32s(value);
            lanes[at] = scalar;
            push(nums, put_u32s(lanes));
        }
        29 | 33 => {
            let value = pop(nums);
            nums.push(u64s(value)[at]);
        }
        30 | 34 => {
            let scalar = nums.pop().unwrap_or(0);
            let value = pop(nums);
            let mut lanes = u64s(value);
            lanes[at] = scalar;
            push(nums, put_u64s(lanes));
        }
        _ => {}
    }
}

/// `i8x16.shuffle`, sixteen lanes chosen from the two operands laid end to end.
pub(crate) fn shuffle(mask: [u8; 16], nums: &mut Vec<u64>) {
    let second = pop(nums);
    let first = pop(nums);
    let (a, b) = (u8s(first), u8s(second));
    let mut out = [0u8; 16];
    for at in 0..16 {
        let pick = mask[at] as usize;
        out[at] = if pick < 16 { a[pick] } else { b[pick - 16] };
    }
    push(nums, put_u8s(out));
}

// The shapes the dispatch above is written in terms of

fn unary(nums: &mut Vec<u64>, f: impl Fn(u128) -> u128) {
    let value = pop(nums);
    push(nums, f(value));
}

fn binary(nums: &mut Vec<u64>, f: impl Fn(u128, u128) -> u128) {
    let second = pop(nums);
    let first = pop(nums);
    push(nums, f(first, second));
}

/// A shift, whose count is an `i32` under the vector.
fn shifted(nums: &mut Vec<u64>, f: impl Fn(u128, u64) -> u128) {
    let count = nums.pop().unwrap_or(0);
    let value = pop(nums);
    push(nums, f(value, count));
}

fn all_true(nums: &mut Vec<u64>, f: impl Fn(u128) -> bool) {
    let value = pop(nums);
    nums.push(u64::from(f(value)));
}

fn bitmask(nums: &mut Vec<u64>, f: impl Fn(u128) -> Vec<u32>) {
    let value = pop(nums);
    let bits = f(value);
    let mut out = 0u32;
    for (at, bit) in bits.iter().enumerate() {
        out |= bit << at;
    }
    nums.push(u64::from(out));
}

/// `narrow`, two vectors of wide lanes become one of narrow ones, saturating.
fn narrow(nums: &mut Vec<u64>, from_16: bool, signed: bool) {
    let second = pop(nums);
    let first = pop(nums);
    if from_16 {
        let (a, b) = (i16s(first), i16s(second));
        let mut out = [0u8; 16];
        for at in 0..16 {
            let lane = if at < 8 { a[at] } else { b[at - 8] };
            out[at] = if signed {
                lane.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8 as u8
            } else {
                lane.clamp(0, i16::from(u8::MAX)) as u8
            };
        }
        push(nums, put_u8s(out));
    } else {
        let (a, b) = (i32s(first), i32s(second));
        let mut out = [0u16; 8];
        for at in 0..8 {
            let lane = if at < 4 { a[at] } else { b[at - 4] };
            out[at] = if signed {
                lane.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16
            } else {
                lane.clamp(0, i32::from(u16::MAX)) as u16
            };
        }
        push(nums, put_u16s(out));
    }
}

/// `extend`, half a vector's lanes, widened.
fn extend(nums: &mut Vec<u64>, width: u32, high: bool, unsigned: bool) {
    let value = pop(nums);
    match width {
        8 => {
            let lanes = i8s(value);
            let bytes = u8s(value);
            let mut out = [0i16; 8];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 8 } else { at };
                *lane = if unsigned {
                    i16::from(bytes[from])
                } else {
                    i16::from(lanes[from])
                };
            }
            push(nums, put_i16s(out));
        }
        16 => {
            let lanes = i16s(value);
            let shorts = u16s(value);
            let mut out = [0i32; 4];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 4 } else { at };
                *lane = if unsigned {
                    i32::from(shorts[from])
                } else {
                    i32::from(lanes[from])
                };
            }
            push(nums, put_i32s(out));
        }
        _ => {
            let lanes = i32s(value);
            let words = u32s(value);
            let mut out = [0i64; 2];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 2 } else { at };
                *lane = if unsigned {
                    i64::from(words[from])
                } else {
                    i64::from(lanes[from])
                };
            }
            push(nums, put_i64s(out));
        }
    }
}

/// `extadd_pairwise`, adjacent lanes added into lanes twice as wide.
fn extadd(nums: &mut Vec<u64>, width: u32, unsigned: bool) {
    let value = pop(nums);
    if width == 8 {
        let (signed, bytes) = (i8s(value), u8s(value));
        let mut out = [0i16; 8];
        for (at, lane) in out.iter_mut().enumerate() {
            *lane = if unsigned {
                i16::from(bytes[at * 2]).wrapping_add(i16::from(bytes[at * 2 + 1]))
            } else {
                i16::from(signed[at * 2]) + i16::from(signed[at * 2 + 1])
            };
        }
        push(nums, put_i16s(out));
    } else {
        let (signed, shorts) = (i16s(value), u16s(value));
        let mut out = [0i32; 4];
        for (at, lane) in out.iter_mut().enumerate() {
            *lane = if unsigned {
                i32::from(shorts[at * 2]) + i32::from(shorts[at * 2 + 1])
            } else {
                i32::from(signed[at * 2]) + i32::from(signed[at * 2 + 1])
            };
        }
        push(nums, put_i32s(out));
    }
}

/// `extmul`, half of each vector's lanes multiplied into lanes twice as wide.
///
/// An unsigned product may fill every bit of its lane, so it is formed unsigned and the lane takes
/// its bits.
fn extmul(nums: &mut Vec<u64>, width: u32, high: bool, unsigned: bool) {
    let second = pop(nums);
    let first = pop(nums);
    match width {
        8 => {
            let mut out = [0i16; 8];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 8 } else { at };
                *lane = if unsigned {
                    (u16::from(u8s(first)[from]) * u16::from(u8s(second)[from])).cast_signed()
                } else {
                    i16::from(i8s(first)[from]) * i16::from(i8s(second)[from])
                };
            }
            push(nums, put_i16s(out));
        }
        16 => {
            let mut out = [0i32; 4];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 4 } else { at };
                *lane = if unsigned {
                    (u32::from(u16s(first)[from]) * u32::from(u16s(second)[from])).cast_signed()
                } else {
                    i32::from(i16s(first)[from]) * i32::from(i16s(second)[from])
                };
            }
            push(nums, put_i32s(out));
        }
        _ => {
            let mut out = [0i64; 2];
            for (at, lane) in out.iter_mut().enumerate() {
                let from = if high { at + 2 } else { at };
                *lane = if unsigned {
                    (u64::from(u32s(first)[from]) * u64::from(u32s(second)[from])).cast_signed()
                } else {
                    i64::from(i32s(first)[from]) * i64::from(i32s(second)[from])
                };
            }
            push(nums, put_i64s(out));
        }
    }
}

// What the loads and stores need

/// The widening loads, eight bytes read as eight, four or two lanes.
///
/// Extended to twice the width, signed or not.
#[must_use]
pub(crate) fn widen(word: u64, code: u16) -> u128 {
    let bytes = word.to_le_bytes();
    match code {
        1 | 2 => {
            let mut out = [0i16; 8];
            for at in 0..8 {
                out[at] = if code == 1 {
                    i16::from(bytes[at] as i8)
                } else {
                    i16::from(bytes[at])
                };
            }
            put_i16s(out)
        }
        3 | 4 => {
            let mut out = [0i32; 4];
            for at in 0..4 {
                let lane = u16::from_le_bytes([bytes[at * 2], bytes[at * 2 + 1]]);
                out[at] = if code == 3 {
                    i32::from(lane as i16)
                } else {
                    i32::from(lane)
                };
            }
            put_i32s(out)
        }
        _ => {
            let mut out = [0i64; 2];
            for at in 0..2 {
                let mut four = [0u8; 4];
                four.copy_from_slice(&bytes[at * 4..at * 4 + 4]);
                let lane = u32::from_le_bytes(four);
                out[at] = if code == 5 {
                    i64::from(lane as i32)
                } else {
                    i64::from(lane)
                };
            }
            put_i64s(out)
        }
    }
}

/// The splatting loads, one lane, repeated.
#[must_use]
pub(crate) fn splat_bits(word: u64, width: u64) -> u128 {
    match width {
        1 => put_u8s([word as u8; 16]),
        2 => put_u16s([word as u16; 8]),
        4 => put_u32s([word as u32; 4]),
        _ => put_u64s([word; 2]),
    }
}

/// Writes one lane of a vector, for `v128.load8_lane` and its relatives.
#[must_use]
pub(crate) fn put_lane(value: u128, lane: u8, word: u64, width: u64) -> u128 {
    let at = lane as usize;
    match width {
        1 => {
            let mut lanes = u8s(value);
            lanes[at] = word as u8;
            put_u8s(lanes)
        }
        2 => {
            let mut lanes = u16s(value);
            lanes[at] = word as u16;
            put_u16s(lanes)
        }
        4 => {
            let mut lanes = u32s(value);
            lanes[at] = word as u32;
            put_u32s(lanes)
        }
        _ => {
            let mut lanes = u64s(value);
            lanes[at] = word;
            put_u64s(lanes)
        }
    }
}

/// Reads one, for the storing half.
#[must_use]
pub(crate) fn take_lane(value: u128, lane: u8, width: u64) -> u64 {
    let at = lane as usize;
    match width {
        1 => u64::from(u8s(value)[at]),
        2 => u64::from(u16s(value)[at]),
        4 => u64::from(u32s(value)[at]),
        _ => u64s(value)[at],
    }
}

#[cfg(test)]
mod tests {
    use super::{extmul, pop, push, run};

    #[test]
    fn an_unsigned_extmul_of_the_largest_lanes_fills_the_wide_lane() {
        let repeat =
            |lane: u128, bits: u32| (0..128 / bits).fold(0, |all, at| all | lane << (at * bits));
        for (width, product) in [(8, 0xfe01), (16, 0xfffe_0001), (32, 0xffff_fffe_0000_0001)] {
            for high in [false, true] {
                for (unsigned, wanted) in [(true, product), (false, 1)] {
                    let mut nums = Vec::new();
                    push(&mut nums, u128::MAX);
                    push(&mut nums, u128::MAX);
                    extmul(&mut nums, width, high, unsigned);
                    assert_eq!(
                        pop(&mut nums),
                        repeat(wanted, width * 2),
                        "{width} bits, high {high}, unsigned {unsigned}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_dot_of_the_most_negative_lanes_wraps() {
        // `i32x4.dot_i16x8_s` of lanes all -32768, two products of 2^30 a lane.
        let lanes = (0..8).fold(0u128, |all, at| all | 0x8000 << (at * 16));
        let mut nums = Vec::new();
        push(&mut nums, lanes);
        push(&mut nums, lanes);
        run(186, &mut nums).expect("no trap");
        let wrapped = (0..4).fold(0u128, |all, at| all | 0x8000_0000 << (at * 32));
        assert_eq!(pop(&mut nums), wrapped);
    }
}
