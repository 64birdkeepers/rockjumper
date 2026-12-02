// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An exit's frame, the `(slot, location)` pairs a hand-back reads, packed to a few bytes each.
//!
//! A slot is a zigzag varint delta from the one before. A location is a tag byte with the variant
//! and [`Kind`], then its payload.

use super::lower::{Kind, Location};

/// One variant of [`Location`], as the low three bits of a word's tag byte.
const REG: u8 = 0;
const FREG: u8 = 1;
const WORD: u8 = 2;
const CONSTANT: u8 = 3;
const VIRTUAL: u8 = 4;
/// Where the [`Kind`] is in the tag byte.
const KIND_SHIFT: u32 = 3;

/// The words of a frame, packed by the backend and read back in order ([`Frame::iter`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    bytes: Box<[u8]>,
    count: u32,
}

/// A frame being packed a word at a time.
///
/// For a caller whose words can fail on the way, as the lowering's can.
#[derive(Debug, Default)]
pub(crate) struct Packer {
    bytes: Vec<u8>,
    count: u32,
    /// The slot the next word is numbered from, the one after the last.
    next: i64,
}

impl Packer {
    /// A packer with room for `words` words of the usual size.
    #[must_use]
    pub(crate) fn with_capacity(words: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(words * 4),
            count: 0,
            next: 0,
        }
    }

    /// The next word.
    pub(crate) fn push(&mut self, slot: u32, location: Location) {
        let bytes = &mut self.bytes;
        varint(bytes, zigzag(i64::from(slot) - self.next));
        self.next = i64::from(slot) + 1;
        match location {
            Location::Reg(register, kind) => bytes.extend([REG | kind_bits(kind), register]),
            Location::FReg(register, kind) => bytes.extend([FREG | kind_bits(kind), register]),
            Location::Word(offset, kind) => {
                bytes.push(WORD | kind_bits(kind));
                varint(bytes, zigzag(i64::from(offset)));
            }
            Location::Constant(bits) => {
                bytes.push(CONSTANT);
                bytes.extend(bits.to_le_bytes());
            }
            Location::Virtual(index) => {
                bytes.push(VIRTUAL);
                varint(bytes, u64::from(index));
            }
        }
        self.count += 1;
    }

    /// The frame, with no room to spare.
    #[must_use]
    pub(crate) fn finish(self) -> Frame {
        Frame {
            bytes: self.bytes.into_boxed_slice(),
            count: self.count,
        }
    }
}

impl Frame {
    /// The words as they come, packed.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn pack(words: impl IntoIterator<Item = (u32, Location)>) -> Self {
        let mut packer = Packer::default();
        for (slot, location) in words {
            packer.push(slot, location);
        }
        packer.finish()
    }

    /// How many words there are.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.count as usize
    }

    /// Whether there are none.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The words, in the order they were packed.
    #[must_use]
    pub fn iter(&self) -> Words<'_> {
        Words {
            bytes: &self.bytes,
            left: self.count,
            next: 0,
        }
    }
}

impl<'a> IntoIterator for &'a Frame {
    type Item = (u32, Location);
    type IntoIter = Words<'a>;

    fn into_iter(self) -> Words<'a> {
        self.iter()
    }
}

/// A frame's words, unpacked one at a time.
#[derive(Clone, Debug)]
pub struct Words<'a> {
    bytes: &'a [u8],
    left: u32,
    /// The slot a word is numbered from, the one after the last.
    next: i64,
}

impl Words<'_> {
    fn byte(&mut self) -> u8 {
        let (&first, rest) = self
            .bytes
            .split_first()
            .expect("a word whose bytes are all there");
        self.bytes = rest;
        first
    }

    fn varint(&mut self) -> u64 {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            let byte = self.byte();
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
}

impl Iterator for Words<'_> {
    type Item = (u32, Location);

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let slot = self.next + unzigzag(self.varint());
        self.next = slot + 1;
        let tag = self.byte();
        let kind = kind_of(tag >> KIND_SHIFT);
        let location = match tag & ((1 << KIND_SHIFT) - 1) {
            REG => Location::Reg(self.byte(), kind),
            FREG => Location::FReg(self.byte(), kind),
            WORD => Location::Word(unzigzag(self.varint()) as i32, kind),
            CONSTANT => {
                let mut bits = [0; 8];
                bits.fill_with(|| self.byte());
                Location::Constant(u64::from_le_bytes(bits))
            }
            _ => Location::Virtual(self.varint() as u32),
        };
        Some((slot as u32, location))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left as usize, Some(self.left as usize))
    }
}

impl ExactSizeIterator for Words<'_> {}

fn kind_bits(kind: Kind) -> u8 {
    (kind as u8) << KIND_SHIFT
}

fn kind_of(bits: u8) -> Kind {
    match bits {
        0 => Kind::Tagged,
        1 => Kind::Int32,
        2 => Kind::Float64,
        3 => Kind::Bool,
        _ => Kind::HoleyFloat64,
    }
}

/// A signed number zigzagged into a small unsigned one.
fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    (value >> 1) as i64 ^ -((value & 1) as i64)
}

/// A number in seven bits a byte, the eighth saying that there are more.
fn varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::special;

    const KINDS: [Kind; 5] = [
        Kind::Tagged,
        Kind::Int32,
        Kind::Float64,
        Kind::Bool,
        Kind::HoleyFloat64,
    ];

    /// A small generator, so that the cases are many and the same every run.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, bound: u64) -> u64 {
            self.next() % bound
        }
    }

    fn location(random: &mut Random) -> Location {
        let kind = KINDS[random.below(KINDS.len() as u64) as usize];
        match random.below(5) {
            0 => Location::Reg(random.below(32) as u8, kind),
            1 => Location::FReg(random.below(32) as u8, kind),
            2 => Location::Word(
                [0, 8, -8, 4096, i32::MIN, i32::MAX, random.next() as i32]
                    [random.below(7) as usize],
                kind,
            ),
            3 => Location::Constant(
                [0, u64::MAX, crate::layout::TAG_INT | 7, random.next()][random.below(4) as usize],
            ),
            _ => Location::Virtual(
                [0, 1, 127, 128, u32::MAX, random.next() as u32][random.below(6) as usize],
            ),
        }
    }

    #[test]
    fn a_packed_frame_reads_back_as_it_was_written() {
        let mut random = Random(0x9e37_79b9_7f4a_7c15);
        let ends = [
            0,
            1,
            2,
            100_000,
            u32::MAX,
            special::CALLEE,
            special::THIS,
            special::INLINED,
            special::SETTLES,
            special::INITIALIZER,
            special::FUSED,
            special::HALFWAY,
        ];
        for _ in 0..2_000 {
            let mut words = Vec::new();
            let mut slot = 0u32;
            for _ in 0..random.below(40) {
                slot = match random.below(8) {
                    0 => ends[random.below(ends.len() as u64) as usize],
                    1 => random.next() as u32,
                    _ => slot.wrapping_add(1),
                };
                words.push((slot, location(&mut random)));
            }
            let frame = Frame::pack(words.iter().copied());
            assert_eq!(frame.len(), words.len());
            assert_eq!(frame.is_empty(), words.is_empty());
            assert_eq!(frame.iter().len(), words.len());
            assert_eq!(frame.iter().collect::<Vec<_>>(), words);
            assert_eq!((&frame).into_iter().collect::<Vec<_>>(), words);
        }
    }

    #[test]
    fn a_frames_own_slots_cost_a_few_bytes_each() {
        let words: Vec<(u32, Location)> = (0..40)
            .map(|slot| {
                (
                    slot,
                    if slot % 2 == 0 {
                        Location::Reg(slot as u8, Kind::Tagged)
                    } else {
                        Location::Word(8 * slot as i32, Kind::Int32)
                    },
                )
            })
            .collect();
        let frame = Frame::pack(words.iter().copied());
        assert!(frame.bytes.len() <= 40 * 4, "{} bytes", frame.bytes.len());
        assert_eq!(frame.iter().collect::<Vec<_>>(), words);
        assert!(Frame::default().is_empty());
        assert_eq!(Frame::default().iter().next(), None);
    }
}
