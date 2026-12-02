// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Default typed-array sorting, without allocating JavaScript values or running callbacks.
//!
//! Fixed-width byte records retain the buffer representation without requiring aligned pointers
//! or unsafe casts. Integers with equal keys have identical bytes. Floating-point sorting is
//! stable so even distinct NaN payloads retain their relative order.

use crate::engine::Engine;
use crate::heap::table::{ElementKind, View};

/// The caller has validated a writable view. No JavaScript runs between validation and writing.
pub(super) fn in_place(engine: &mut Engine, view: View) {
    let end = view.offset + engine.view_byte_length(view);
    let buffer = engine
        .buffer_mut(view.buffer)
        .expect("a validated typed-array buffer");
    // In place over owned bytes, while shared bytes are sorted as a copy written back whole, not
    // reaching elements another agent adds.
    buffer
        .bytes
        .write_range(view.offset, end, |bytes| order(bytes, view.kind));
}

/// A sorted copy for `toSorted`, including immutable and shared source buffers.
pub(super) fn copy(engine: &Engine, view: View) -> Vec<u8> {
    let end = view.offset + engine.view_byte_length(view);
    let buffer = engine
        .buffer(view.buffer)
        .expect("a validated typed-array buffer");
    let mut bytes = buffer.bytes.slice(view.offset, end);
    order(&mut bytes, view.kind);
    bytes
}

fn order(bytes: &mut [u8], kind: ElementKind) {
    debug_assert_eq!(
        bytes.len() % kind.width(),
        0,
        "the bytes hold whole elements"
    );
    if bytes.len() < 2 * kind.width() {
        return;
    }
    match kind {
        ElementKind::Int8 => bytes.sort_unstable_by_key(|&byte| byte as i8),
        ElementKind::Uint8 | ElementKind::Uint8Clamped => bytes.sort_unstable(),
        ElementKind::Int16 => words(bytes, |word| i16::from_le_bytes(*word), false),
        ElementKind::Uint16 => words(bytes, |word| u16::from_le_bytes(*word), false),
        ElementKind::Int32 => words(bytes, |word| i32::from_le_bytes(*word), false),
        ElementKind::Uint32 => words(bytes, |word| u32::from_le_bytes(*word), false),
        ElementKind::BigInt64 => words(bytes, |word| i64::from_le_bytes(*word), false),
        ElementKind::BigUint64 => words(bytes, |word| u64::from_le_bytes(*word), false),
        ElementKind::Float16 => {
            words(
                bytes,
                |word| float_key(u64::from(u16::from_le_bytes(*word)), 0x8000),
                true,
            );
        }
        ElementKind::Float32 => {
            words(
                bytes,
                |word| float_key(u64::from(u32::from_le_bytes(*word)), 0x8000_0000),
                true,
            );
        }
        ElementKind::Float64 => {
            words(
                bytes,
                |word| float_key(u64::from_le_bytes(*word), 0x8000_0000_0000_0000),
                true,
            );
        }
        ElementKind::Raw => unreachable!("DataView is not a typed array"),
    }
}

fn words<const N: usize, K: Ord>(bytes: &mut [u8], key: impl Fn(&[u8; N]) -> K, stable: bool) {
    // Byte arrays have alignment one, so these are views onto the buffer, not converted
    // integers or copied records. Each key decodes exactly one little-endian element.
    let (values, remainder) = bytes.as_chunks_mut::<N>();
    debug_assert_eq!(remainder, [], "the chunks cover the bytes exactly");
    if stable {
        values.sort_by_key(key);
    } else {
        values.sort_unstable_by_key(key);
    }
}

/// An integer key for IEEE binary16, 32 and 64.
///
/// Negatives, `-0`, `+0`, positives, then every NaN as one key. The bytes stay unchanged.
fn float_key(bits: u64, sign: u64) -> u64 {
    let infinity = match sign {
        0x8000 => 0x7c00,
        0x8000_0000 => 0x7f80_0000,
        _ => 0x7ff0_0000_0000_0000,
    };
    if bits & !sign > infinity {
        u64::MAX
    } else if bits & sign != 0 {
        bits ^ (sign | (sign - 1))
    } else {
        bits ^ sign
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    fn compare_numbers(left: f64, right: f64) -> Ordering {
        if left.is_nan() {
            return if right.is_nan() {
                Ordering::Equal
            } else {
                Ordering::Greater
            };
        }
        if right.is_nan() {
            return Ordering::Less;
        }
        left.partial_cmp(&right)
            .unwrap()
            .then_with(|| right.is_sign_negative().cmp(&left.is_sign_negative()))
    }

    #[test]
    fn typed_sort_orders_every_half_encoding_and_keeps_nan_payload_order() {
        // An odd multiplier permutes all binary16 encodings. Compare the integer-key sort
        // against decoded numeric comparisons, retaining the original bytes for equal NaNs.
        let mut values: Vec<_> = (0..=u16::MAX)
            .map(|n| n.wrapping_mul(40503).to_le_bytes())
            .collect();
        let mut bytes: Vec<_> = values.iter().flatten().copied().collect();
        values.sort_by(|left, right| {
            let left = crate::ops::typed::read_at(left, 0, ElementKind::Float16, true).as_number();
            let right =
                crate::ops::typed::read_at(right, 0, ElementKind::Float16, true).as_number();
            compare_numbers(left, right)
        });
        order(&mut bytes, ElementKind::Float16);
        assert_eq!(bytes, values.into_iter().flatten().collect::<Vec<_>>());
    }

    #[test]
    fn typed_sort_orders_wide_floats_infinities_zeroes_and_subnormals() {
        for (kind, bits) in [
            (
                ElementKind::Float32,
                vec![
                    0xffc0_0001,
                    0x8000_0000,
                    1,
                    0x7fc0_0002,
                    0,
                    0xff80_0000,
                    0x7f80_0000,
                    0x8000_0001,
                    0xbf80_0000,
                    0x3f80_0000,
                ],
            ),
            (
                ElementKind::Float64,
                vec![
                    0xfff8_0000_0000_0001,
                    0x8000_0000_0000_0000,
                    1,
                    0x7ff8_0000_0000_0002,
                    0,
                    0xfff0_0000_0000_0000,
                    0x7ff0_0000_0000_0000,
                    0x8000_0000_0000_0001,
                    0xbff0_0000_0000_0000,
                    0x3ff0_0000_0000_0000,
                ],
            ),
        ] {
            let mut values: Vec<_> = bits.into_iter().map(u64::to_le_bytes).collect();
            let mut bytes: Vec<_> = values
                .iter()
                .flat_map(|value| value[..kind.width()].iter().copied())
                .collect();
            values.sort_by(|left, right| {
                compare_numbers(
                    crate::ops::typed::read_at(left, 0, kind, true).as_number(),
                    crate::ops::typed::read_at(right, 0, kind, true).as_number(),
                )
            });
            order(&mut bytes, kind);
            let expected: Vec<_> = values
                .iter()
                .flat_map(|value| value[..kind.width()].iter().copied())
                .collect();
            assert_eq!(bytes, expected, "{}", kind.name());
        }
    }

    #[test]
    fn typed_sort_preserves_views_copies_and_custom_comparators() {
        let source = r"
            function check(value) { if (!value) throw new Error('sort failed'); }
            for (const Kind of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array,
                    Uint16Array, Int32Array, Uint32Array, Float16Array, Float32Array, Float64Array]) {
                const whole = new Kind([99, 4, 1, 3, 2, 98]);
                const view = new Kind(whole.buffer, Kind.BYTES_PER_ELEMENT, 4);
                const copied = view.toSorted();
                check(copied.join() === '1,2,3,4' && view.join() === '4,1,3,2');
                check(view.sort() === view && whole.join() === '99,1,2,3,4,98');
                let calls = 0;
                check(view.toSorted((a, b) => { calls++; return b - a; }).join() === '4,3,2,1');
                check(calls > 0 && view.join() === '1,2,3,4');
            }
            for (const Kind of [BigInt64Array, BigUint64Array]) {
                const values = new Kind([9007199254740993n, 3n, 9007199254740992n, 2n]);
                check(values.toSorted().join() === '2,3,9007199254740992,9007199254740993');
                values.sort();
                check(values.join() === '2,3,9007199254740992,9007199254740993');
            }
            check(new BigInt64Array([-1n, 9223372036854775807n, -9223372036854775808n, 0n]).sort().join()
                === '-9223372036854775808,-1,0,9223372036854775807');
            const shared = new SharedArrayBuffer(32, { maxByteLength: 64 });
            const tracking = new Int32Array(shared);
            tracking.set([8, 7, 6, 5, 4, 3, 2, 1]);
            check(tracking.toSorted().join() === '1,2,3,4,5,6,7,8');
            shared.grow(40);
            tracking.sort();
            check(tracking.join() === '0,0,1,2,3,4,5,6,7,8');
            const input = new Float64Array([NaN, 0, -0, Infinity, -Infinity]);
            Object.defineProperty(input, 'constructor', { get() { throw new Error('species read'); } });
            const output = input.toSorted();
            check(output[0] === -Infinity && Object.is(output[1], -0) && Object.is(output[2], 0));
            check(output[3] === Infinity && Number.isNaN(output[4]));
            'ok';
        ";
        for stress in [0, 1] {
            let mut engine = Engine::new();
            engine.stress_gc(stress);
            assert_eq!(engine.eval_to_string(source).unwrap(), "'ok'");
        }
    }
}
