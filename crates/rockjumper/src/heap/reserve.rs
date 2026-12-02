// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Room reserved, not memory taken.
//!
//! Compiled code holds the slabs' addresses for the engine's life, so each gets room it never grows
//! past, reserved through `rockjumper_jit::memory` from [`MAPPED_FROM`] up. A reservation is
//! committed as far as the block is long, and [`Allocator::grow`] commits more in place at the same
//! address.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::ptr::NonNull;

use rockjumper_jit::memory;

/// How large a block must be before it is mapped rather than allocated.
///
/// Above any growing slab, below any reservation. A megabyte under Miri, which holds every byte as
/// memory.
pub(crate) const MAPPED_FROM: usize = if cfg!(miri) { 1 << 20 } else { 32 << 20 };

/// The largest alignment a mapping is sure to have, a page, at its smallest.
const MAPPED_ALIGN: usize = 4096;

/// The allocator of the slabs and tables compiled code addresses. See the module.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Reserve {
    /// Bytes of address space a block is given from the start, committed only as asked.
    ///
    /// Zero for a block mapped only at [`MAPPED_FROM`], which moves as it grows.
    room: usize,
}

impl Reserve {
    /// The allocator of a block growing in place up to `room` bytes.
    ///
    /// Reserved that much from the first byte, committed as far as the block is long. See the
    /// module.
    #[must_use]
    pub(crate) const fn room(room: usize) -> Self {
        Self { room }
    }

    /// How many bytes a block of this allocator can grow to without moving.
    #[must_use]
    pub(crate) const fn reach(self) -> usize {
        self.room
    }

    /// Whether a block of this layout is mapped.
    ///
    /// The same answer at allocation and release, both asked with the block's layout.
    pub(crate) const fn mapped(self, layout: Layout) -> bool {
        (self.room > 0 || layout.size() >= MAPPED_FROM) && layout.align() <= MAPPED_ALIGN
    }

    /// The address space a mapped block of this layout was reserved with.
    ///
    /// What it asked for, or the room where more. A block outgrowing the room is reserved again.
    fn reserved(self, layout: Layout) -> usize {
        layout
            .size()
            .max(self.room)
            .next_multiple_of(memory::page_size())
    }
}

// SAFETY: a mapped block is the first `layout.size()` bytes of a reservation of `reserved(layout)`
// bytes, aligned to a page, which satisfies `layout.align()` by `mapped`, committed, readable,
// writable and zeroed as far as the block is long. It stays valid until `deallocate` releases the
// reservation, which it is only asked to for a block this allocator returned with the same layout.
// Growing in place commits the bytes the block grows into, inside its reservation. Every other
// block is `Global`'s, allocated and released by it with the same layout.
unsafe impl Allocator for Reserve {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if !self.mapped(layout) {
            return Global.allocate(layout);
        }
        let reserved = self.reserved(layout);
        let at = memory::reserve(reserved).ok_or(AllocError)?;
        // SAFETY: the start of the reservation just made, which is at least this long. Given back
        // whole where the system will not commit it.
        unsafe {
            if !memory::commit(at.as_ptr(), layout.size()) {
                memory::release(at, reserved);
                return Err(AllocError);
            }
        }
        Ok(NonNull::slice_from_raw_parts(at, layout.size()))
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // A fresh commit is zeroed already, and writing the zeros would touch every page of it.
        if self.mapped(layout) {
            return self.allocate(layout);
        }
        Global.allocate_zeroed(layout)
    }

    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // The global allocator's own `realloc` while both are small, which grows in place where it
        // can, unlike the trait's default copy.
        if !self.mapped(old_layout) && !self.mapped(new_layout) {
            // SAFETY: a block `Global` allocated with `old_layout`, as the caller guarantees, grown
            // to a layout of the same alignment and no smaller size.
            return unsafe { Global.grow(ptr, old_layout, new_layout) };
        }
        // In place, inside the room, the bytes it grows into committed, a page that was committed
        // already is committed once, and the block where it was.
        if self.mapped(old_layout)
            && self.mapped(new_layout)
            && new_layout.size() <= self.reserved(old_layout)
        {
            // SAFETY: `ptr..ptr + new_layout.size()` lies inside the block's reservation (just
            // checked), which this allocator made and the caller has not released.
            if unsafe { memory::commit(ptr.as_ptr(), new_layout.size()) } {
                return Ok(NonNull::slice_from_raw_parts(ptr, new_layout.size()));
            }
            return Err(AllocError);
        }
        // SAFETY: the default implementation's contract is this method's.
        unsafe { default_grow(self, ptr, old_layout, new_layout) }
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        // In place, the bytes past the old block were never part of it, so never written, a fresh
        // commit, or the zeroed tail of a page committed with it. Moved, they are a fresh block's.
        if self.mapped(old_layout)
            && self.mapped(new_layout)
            && new_layout.size() <= self.reserved(old_layout)
        {
            // SAFETY: as `grow`'s.
            return unsafe { self.grow(ptr, old_layout, new_layout) };
        }
        let fresh = self.allocate_zeroed(new_layout)?;
        // SAFETY: as `default_grow`, two distinct blocks, the old one valid for `old_layout.size()`
        // bytes, released with the layout it was made with.
        unsafe {
            std::ptr::copy_nonoverlapping(
                ptr.as_ptr(),
                fresh.cast::<u8>().as_ptr(),
                old_layout.size(),
            );
            self.deallocate(ptr, old_layout);
        };
        Ok(fresh)
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if !self.mapped(old_layout) && !self.mapped(new_layout) {
            // SAFETY: as in `grow`, for a layout no larger.
            return unsafe { Global.shrink(ptr, old_layout, new_layout) };
        }
        let fresh = self.allocate(new_layout)?;
        // SAFETY: both blocks are valid for `new_layout.size()` bytes, which is no more than
        // either, and they are distinct allocations. The old one is released with the layout it was
        // made with.
        unsafe {
            std::ptr::copy_nonoverlapping(
                ptr.as_ptr(),
                fresh.cast::<u8>().as_ptr(),
                new_layout.size(),
            );
            self.deallocate(ptr, old_layout);
        };
        Ok(fresh)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if self.mapped(layout) {
            // SAFETY: the caller hands back a block this allocator mapped with this layout, so the
            // range is exactly one reservation of `reserved(layout)` bytes.
            unsafe { memory::release(ptr, self.reserved(layout)) };
        } else {
            // SAFETY: a block `Global` allocated with this layout, as the caller guarantees.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }
}

/// The trait's default `grow`, a new block, the old bytes and the old one freed.
///
/// For a block that is or becomes a mapping.
///
/// # Safety
/// As [`Allocator::grow`].
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn default_grow(
    reserve: &Reserve,
    ptr: NonNull<u8>,
    old: Layout,
    new: Layout,
) -> Result<NonNull<[u8]>, AllocError> {
    let fresh = reserve.allocate(new)?;
    // SAFETY: the old block is valid for `old.size()` bytes, which `new` is no smaller than, and
    // the two are distinct allocations. The old one is released with the layout it was made with.
    unsafe {
        std::ptr::copy_nonoverlapping(ptr.as_ptr(), fresh.cast::<u8>().as_ptr(), old.size());
        reserve.deallocate(ptr, old);
    }
    Ok(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slab grows in place in its room, committed only as far as its length.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "Miri holds a reservation's every byte as memory, and this one is four gigabytes"
    )]
    fn a_slab_grows_in_place_inside_its_room() {
        let mut slab: Vec<u64, Reserve> = Vec::new_in(Reserve::room(4 << 30));
        slab.push(0);
        let base = slab.as_ptr();
        slab.extend(1..100_000);
        slab.push(7);
        assert_eq!(slab.as_ptr(), base, "within the room the slab never moves");
        assert!(
            slab.capacity() < 1 << 20,
            "committed as far as it grew, not the room"
        );
        assert_eq!(slab[100_000], 7);
        assert_eq!(slab.iter().take(100_000).sum::<u64>(), 4_999_950_000);
    }

    #[test]
    fn past_the_room_a_slab_moves() {
        let mut slab: Vec<u32, Reserve> = Vec::new_in(Reserve::room(1 << 20));
        slab.extend(0..(1 << 20) / 4);
        let base = slab.as_ptr();
        slab.extend(0..10);
        assert_ne!(slab.as_ptr(), base);
        assert_eq!(slab[12345], 12345);
        assert_eq!(slab.len(), (1 << 20) / 4 + 10);
    }

    #[test]
    fn a_small_block_is_the_global_allocators() {
        let mut small: Vec<u8, Reserve> = Vec::with_capacity_in(64, Reserve::default());
        small.extend_from_slice(b"small");
        small.shrink_to_fit();
        assert_eq!(&*small, b"small");
    }

    #[test]
    fn growing_across_the_threshold_keeps_the_contents() {
        let mut grown: Vec<u32, Reserve> = Vec::new_in(Reserve::default());
        grown.extend(0..(MAPPED_FROM as u32 / 4 + 10));
        assert_eq!(grown[12345], 12345);
        grown.truncate(100);
        grown.shrink_to_fit();
        assert_eq!(grown[99], 99);
    }
}
