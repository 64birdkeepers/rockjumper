// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly structs and arrays as compact cells of a cage of their own.
//!
//! An eight-byte head holds the type's canonical number and the cell's granules, then the fields at
//! natural width, a reference a four-byte handle. An array's length follows the head and its
//! elements start eight bytes later. JavaScript sees one only wrapped
//! ([`Value::aggregate`](crate::value::Value::aggregate)).

use super::arena::{Id, Vacant};
use super::cage::GRANULE;
use super::cells::{Cell, Cells};

/// One aggregate, its head and its fields as bytes, which only the type can read.
#[repr(C)]
pub(crate) struct Aggregate {
    /// The canonical number of its type, what a cast compares.
    pub(crate) canonical: u32,
    /// The granules the cell takes, its head among them.
    granules: u32,
    /// The fields, or an array's length and elements.
    pub(crate) bytes: [u8],
}

/// A handle to one.
pub(crate) type AggregateId = Id<Aggregate>;

/// Every one in an engine.
pub(crate) type Aggregates = Cells<Aggregate>;

/// The head's bytes.
pub(crate) const HEAD: usize = 8;

/// Where an array's elements begin among its bytes, past its four-byte length, eight-aligned.
pub(crate) const ELEMENTS: usize = 8;

impl Aggregate {
    /// How big a cell is, from its first word's upper half of granules.
    ///
    /// What the cage reads of a cell compiled code made ([`Cells::set_sized_by`]).
    pub(crate) const SIZING: super::cage::Sizing =
        super::cage::Sizing::field(0, 32, u32::MAX as u64);

    /// An array's length, the first four of its bytes.
    #[must_use]
    pub(crate) fn length(&self) -> u32 {
        u32::from_le_bytes([self.bytes[0], self.bytes[1], self.bytes[2], self.bytes[3]])
    }
}

impl Cell for Aggregate {
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and the head's words on four"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn granules_at(address: *const u8) -> u32 {
        // SAFETY: as the caller promises, a live aggregate's head, its second word its granules.
        unsafe { address.add(4).cast::<u32>().read() }
    }

    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, which is the head's alignment"
    )]
    unsafe fn at(address: *mut u8) -> *mut Self {
        // SAFETY: as the caller promises.
        let granules = unsafe { Self::granules_at(address) } as usize;
        // The bytes past the head are the fat pointer's length.
        std::ptr::slice_from_raw_parts_mut(address, granules * GRANULE - HEAD) as *mut Self
    }
}

/// An aggregate owns nothing outside its cell.
impl Vacant for Aggregate {
    fn vacate(&mut self) {}

    const INERT: bool = true;
}

impl Cells<Aggregate> {
    /// An aggregate of type `canonical` with `bytes` zero bytes past its head.
    ///
    /// A number's default, though the caller writes null into the references.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a fresh cell starts on a granule, eight bytes, and the head's words on four"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn make(&mut self, canonical: u32, bytes: usize) -> AggregateId {
        let granules = u32::try_from((HEAD + bytes).div_ceil(GRANULE))
            .expect("an aggregate the cage can hold");
        let (id, address) = self.alloc_raw(granules);
        // SAFETY: a fresh cell of `granules` granules, written whole before anything reads it.
        unsafe {
            std::ptr::write_bytes(address, 0, granules as usize * GRANULE);
            address.cast::<u32>().write(canonical);
            address.add(4).cast::<u32>().write(granules);
        }
        id
    }

    /// An array of type `canonical`, `length` elements of `width` bytes, every one zero.
    pub(crate) fn make_array(&mut self, canonical: u32, length: u32, width: usize) -> AggregateId {
        let id = self.make(canonical, ELEMENTS + length as usize * width);
        self.get_mut(id).bytes[..4].copy_from_slice(&length.to_le_bytes());
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_aggregate_is_its_head_and_its_fields_rounded_to_a_granule() {
        let mut cells = Aggregates::new();
        let one = cells.make(7, 12);
        assert_eq!(cells.get(one).canonical, 7);
        assert_eq!(
            cells.get(one).bytes.len(),
            16,
            "eight of head and twelve of fields, in three granules"
        );
        assert!(cells.get(one).bytes.iter().all(|&byte| byte == 0));
        let array = cells.make_array(9, 5, 4);
        assert_eq!(cells.get(array).length(), 5);
        assert_eq!(
            cells.get(array).bytes.len(),
            8 + 24,
            "the length's eight and five four-byte elements, rounded"
        );
    }
}
