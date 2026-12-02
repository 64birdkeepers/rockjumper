// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where placed code lives, and how it is patched and given back.

use super::memory;
use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

/// Executable memory the process wrote itself.
///
/// Mapped writable, filled, made executable, and the instruction cache told.
#[derive(Debug)]
pub struct Executable {
    pub(super) ptr: NonNull<u8>,
    pub(super) len: usize,
}

// SAFETY: the memory is only read once executable, by whichever thread runs the code, and
// unmapped once by whichever thread drops the `Code` holding this. The engine keeps a body's code
// alive while anything can run it, as `Code`'s `Drop` documents.
unsafe impl Send for Executable {}

impl Executable {
    /// The code copied into fresh executable memory, `None` where the system refuses.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        let len = bytes.len().next_multiple_of(memory::code_page());
        let ptr = memory::map_writable(len)?;
        // SAFETY: the copy writes `bytes.len() <= len` bytes into the fresh mapping while it is
        // writable. Sealing and the cache maintenance cover exactly the mapping, and a refusal
        // gives it back.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), bytes.len());
            if !memory::seal(ptr, len) {
                memory::release(ptr, len);
                return None;
            }
            memory::flush(ptr.as_ptr(), bytes.len());
        }
        // For the profiler, where this body's code is, as the other backend notes its own.
        crate::atlas::note(ptr.as_ptr() as usize, ptr.as_ptr() as usize + len, "native");
        Some(Self { ptr, len })
    }

    /// How many bytes the code takes, rounded to the pages it was given.
    #[expect(
        clippy::len_without_is_empty,
        reason = "`new` refuses empty code, so there is always at least a page"
    )]
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Where the code begins.
    #[must_use]
    pub fn entry(&self) -> *const u8 {
        self.ptr.as_ptr()
    }
}

impl Drop for Executable {
    fn drop(&mut self) {
        // Whatever the system maps at this address next is not this body.
        crate::atlas::forget(self.ptr.as_ptr() as usize);
        // SAFETY: the mapping was made by `new` with exactly this address and length.
        unsafe { memory::release(self.ptr, self.len) };
    }
}

/// Whether code given back is filled with traps.
///
/// On in debug builds and under `ROCKJUMPER_ZAP_CODE`, catching a broken free contract.
#[must_use]
pub(crate) fn zap_code() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(debug_assertions) || crate::env("ROCKJUMPER_ZAP_CODE").is_some())
}

/// Pages holding many bodies, each placed in the first gap it fits.
///
/// The pages are made writable around the copy, on Apple silicon by `MAP_JIT` without a system
/// call. Code nothing runs any more is given back ([`CodeArena::free`]).
#[derive(Debug, Default)]
pub struct CodeArena {
    pub(super) chunks: Vec<Chunk>,
    pub(super) returned: Rc<Returned>,
    /// How much a chunk maps at least, [`CHUNK`] where zero ([`CodeArena::with_chunk`]).
    pub(super) chunk: usize,
}

/// Pieces given back from where their arena cannot be reached ([`Returned::give_back`]).
///
/// For the arena to take at a moment of its own.
#[derive(Debug, Default)]
pub struct Returned(pub(super) RefCell<Vec<(usize, usize)>>);

impl Returned {
    /// Hands a piece back, `at` and `len` as [`CodeArena::place`] answered and was given.
    ///
    /// # Safety
    /// The piece is one the arena this list belongs to placed, handed back once, and nothing runs
    /// it again, no frame returns into it and nothing jumps to it.
    pub unsafe fn give_back(&self, at: *const u8, len: usize) {
        self.0.borrow_mut().push((at as usize, len));
    }
}

#[derive(Debug)]
pub(super) struct Chunk {
    pub(super) ptr: NonNull<u8>,
    pub(super) len: usize,
    /// The gaps by offset, each start and length, never two that touch.
    pub(super) free: Vec<(usize, usize)>,
    /// Bytes placed and not given back.
    pub(super) used: usize,
}

pub(super) const CHUNK: usize = 4 << 20;

/// What a piece's length is rounded to.
pub(super) const ALIGN: usize = 16;

/// The instruction freed code is filled with, `brk #0` on arm64, `int3` on x86-64.
#[cfg(target_arch = "aarch64")]
pub const TRAP: &[u8] = &0xd420_0000_u32.to_le_bytes();
/// See the arm64 definition, `int3`.
#[cfg(not(target_arch = "aarch64"))]
pub const TRAP: &[u8] = &[0xcc];

impl CodeArena {
    /// An arena whose chunks map at least `len` bytes.
    ///
    /// Code in one chunk reaches any other there by a direct branch (`Assembler::bl_word`), within
    /// 128 MiB.
    #[must_use]
    pub fn with_chunk(len: usize) -> Self {
        let mut arena = Self::default();
        arena.chunk = len;
        arena
    }

    /// Copies the code in and answers where it runs from, `None` where the system refuses.
    pub fn place(&mut self, bytes: &[u8]) -> Option<*const u8> {
        self.place_with(bytes.len(), ALIGN, |_| {
            Some(std::borrow::Cow::Borrowed(bytes))
        })
    }

    /// [`CodeArena::place`] at a multiple of the power of two `align`.
    ///
    /// For code whose loop alignment matters only where it starts aligned.
    pub fn place_aligned(&mut self, bytes: &[u8], align: usize) -> Option<*const u8> {
        self.place_with(bytes.len(), align.max(ALIGN), |_| {
            Some(std::borrow::Cow::Borrowed(bytes))
        })
    }

    /// Places `len` bytes `write` makes for their run address, at a multiple of `align`.
    ///
    /// For code with direct branches out (`Assembler::bl_word`). `None` where `write` refuses.
    pub fn place_aligned_at(
        &mut self,
        len: usize,
        align: usize,
        write: impl FnOnce(usize) -> Option<Vec<u8>>,
    ) -> Option<*const u8> {
        self.place_with(len, align.max(ALIGN), |at| {
            write(at).map(std::borrow::Cow::Owned)
        })
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn place_with<'b>(
        &mut self,
        len: usize,
        align: usize,
        write: impl FnOnce(usize) -> Option<std::borrow::Cow<'b, [u8]>>,
    ) -> Option<*const u8> {
        if len == 0 {
            return None;
        }
        let needed = len.next_multiple_of(ALIGN);
        // What a gap has to give up in front for the piece to start aligned, chunks are mapped
        // page-aligned, so an aligned offset is an aligned address.
        let pad = |offset: usize| offset.next_multiple_of(align) - offset;
        let found = self.chunks.iter().enumerate().find_map(|(at, chunk)| {
            chunk
                .free
                .iter()
                .position(|&(offset, len)| len >= pad(offset) + needed)
                .map(|gap| (at, gap))
        });
        let (at, gap) = if let Some(found) = found {
            found
        } else {
            let len = needed
                .max(if self.chunk == 0 { CHUNK } else { self.chunk })
                .next_multiple_of(memory::code_page());
            let ptr = memory::map_code(len)?;
            // Not noted for the profiler, the bodies placed in it are, one by one.
            self.chunks.push(Chunk {
                ptr,
                len,
                free: vec![(0, len)],
                used: 0,
            });
            (self.chunks.len() - 1, 0)
        };
        let (front, room) = self.chunks[at].free[gap];
        let skipped = pad(front);
        let (offset, room) = (front + skipped, room - skipped);
        let bytes = write(self.chunks[at].ptr.as_ptr() as usize + offset)?;
        if bytes.len() != len {
            return None;
        }
        let chunk = &mut self.chunks[at];
        let len = room;
        // SAFETY: the copy lands inside the mapping, in a gap nothing else is placed in. The pages
        // made writable are the ones the copy touches, and nothing on this thread runs from them
        // until they are executable again. The cache maintenance covers the copy.
        unsafe {
            let start = chunk.ptr.as_ptr().add(offset);
            memory::code_writable(start, bytes.len(), true).then_some(())?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
            memory::code_writable(start, bytes.len(), false).then_some(())?;
            memory::flush(start, bytes.len());
            if len == needed {
                chunk.free.remove(gap);
            } else {
                chunk.free[gap] = (offset + needed, len - needed);
            }
            // The gap's front, given up for the alignment, stays a gap of its own.
            if skipped > 0 {
                chunk.free.insert(gap, (front, skipped));
            }
            chunk.used += needed;
            // A gap may have held code this core ran, what the pipeline fetched of it is discarded
            // before the new code runs, as a patch's is.
            #[cfg(target_arch = "aarch64")]
            core::arch::asm!("isb", options(nostack, preserves_flags));
            Some(start)
        }
    }

    /// Gives back the `len` bytes placed at `at`, and their chunk where it empties.
    ///
    /// Filled with traps first where `zap_code` says.
    ///
    /// # Safety
    /// `at` and `len` are a piece this arena placed and has not given back, and nothing will run it
    /// again, no frame returning into it and nothing jumping to it.
    ///
    /// # Panics
    /// When the system refuses to make the trapped pages executable again.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub unsafe fn free(&mut self, at: *const u8, len: usize) {
        let needed = len.next_multiple_of(ALIGN);
        let address = at as usize;
        let Some(which) = self.chunks.iter().position(|chunk| {
            (chunk.ptr.as_ptr() as usize..chunk.ptr.as_ptr() as usize + chunk.len)
                .contains(&address)
        }) else {
            debug_assert!(false, "code given back to an arena that did not place it");
            return;
        };
        let chunk = &mut self.chunks[which];
        let offset = address - chunk.ptr.as_ptr() as usize;
        debug_assert!(offset + needed <= chunk.len, "a piece past its chunk");
        if zap_code() {
            // SAFETY: the piece is inside the mapping and nothing runs it (the caller's). The pages
            // are writable only around the fill, as for a placement.
            unsafe {
                let start = chunk.ptr.as_ptr().add(offset);
                if memory::code_writable(start, needed, true) {
                    for word in 0..needed / TRAP.len() {
                        std::ptr::copy_nonoverlapping(
                            TRAP.as_ptr(),
                            start.add(word * TRAP.len()),
                            TRAP.len(),
                        );
                    }
                    assert!(
                        memory::code_writable(start, needed, false),
                        "the code pages became executable again"
                    );
                    memory::flush(start, needed);
                }
            }
        }
        // Into the gaps by offset, joined to the one before and the one after where they touch.
        let place = chunk.free.partition_point(|&(held, _)| held < offset);
        debug_assert!(
            chunk
                .free
                .get(place)
                .is_none_or(|&(next, _)| offset + needed <= next),
            "a piece given back twice"
        );
        let joins_before = place > 0 && {
            let (before, length) = chunk.free[place - 1];
            before + length == offset
        };
        let joins_after = chunk
            .free
            .get(place)
            .is_some_and(|&(next, _)| offset + needed == next);
        match (joins_before, joins_after) {
            (true, true) => {
                let (_, after) = chunk.free.remove(place);
                chunk.free[place - 1].1 += needed + after;
            }
            (true, false) => chunk.free[place - 1].1 += needed,
            (false, true) => {
                let gap = &mut chunk.free[place];
                *gap = (offset, gap.1 + needed);
            }
            (false, false) => chunk.free.insert(place, (offset, needed)),
        }
        chunk.used -= needed;
        if chunk.used == 0 && self.chunks.len() > 1 {
            let chunk = self.chunks.swap_remove(which);
            // SAFETY: the mapping `place` made, with nothing left in it to run.
            unsafe { memory::release(chunk.ptr, chunk.len) };
        }
    }

    /// The list an owner of placed code returns it to, without the arena.
    #[must_use]
    pub fn returns(&self) -> Rc<Returned> {
        Rc::clone(&self.returned)
    }

    /// Takes back every piece handed to [`CodeArena::returns`], and answers them.
    ///
    /// Each start and length, for an owner keeping its own record.
    pub fn take_returned(&mut self) -> Vec<(usize, usize)> {
        let pieces = std::mem::take(&mut *self.returned.0.borrow_mut());
        for &(at, len) in &pieces {
            // SAFETY: handed back by its owner, once, as nothing would run it again (`give_back`'s
            // contract).
            unsafe { self.free(at as *const u8, len) };
        }
        pieces
    }

    /// The bytes the chunks hold, mapped from the system.
    #[must_use]
    pub fn mapped(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.len).sum()
    }

    /// The bytes placed and not given back, each piece rounded as it was placed.
    #[must_use]
    pub fn used(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.used).sum()
    }

    /// How many chunks there are.
    #[must_use]
    pub fn chunks(&self) -> usize {
        self.chunks.len()
    }
}

/// A jump written over a patch site of placed code.
///
/// The `len` low bytes of `bytes`, little-endian, at `at`, sending a body whose facts no longer
/// hold to its exits.
///
/// # Safety
/// `at..at + len` is a patch site of code this process placed with [`CodeArena::place`], still
/// mapped, and no thread is running that code while it is written.
///
/// # Panics
/// When the system refuses to change the site's protection.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub unsafe fn patch(at: *mut u8, bytes: u64, len: u8) {
    let len = usize::from(len);
    // SAFETY: the site is inside the arena's mapping, and nothing runs it meanwhile (the caller's).
    unsafe {
        assert!(
            memory::code_writable(at, len, true),
            "the patched site became writable"
        );
        std::ptr::copy_nonoverlapping(bytes.to_le_bytes().as_ptr(), at, len);
        assert!(
            memory::code_writable(at, len, false),
            "the patched site became executable again"
        );
        memory::flush(at, len);
    }
    // The instruction fetched next on this core is the one written, the cache maintenance above
    // reaches the point of unification, and an `isb` discards what the pipeline already holds.
    #[cfg(target_arch = "aarch64")]
    // SAFETY: a barrier, which touches no memory and no register.
    unsafe {
        core::arch::asm!("isb", options(nostack, preserves_flags));
    }
}

impl Drop for CodeArena {
    fn drop(&mut self) {
        for chunk in &self.chunks {
            // SAFETY: the mapping was made by `place` with exactly this address and length, and
            // the arena is dropped only when nothing can run the code in it.
            unsafe { memory::release(chunk.ptr, chunk.len) };
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    /// Whether `len` bytes at `at` are the trap freed code is filled with.
    fn traps(at: *const u8, len: usize) -> bool {
        // SAFETY: a piece of a chunk that is mapped still, readable as all code is.
        let bytes = unsafe { std::slice::from_raw_parts(at, len) };
        bytes.chunks(TRAP.len()).all(|word| word == TRAP)
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn gaps_that_touch_are_one_and_are_taken_again() {
        let mut arena = CodeArena::default();
        let pieces: Vec<*const u8> = [100, 200, 50, 16, 40, 30]
            .iter()
            .map(|&len| arena.place(&vec![7; len]).expect("placed"))
            .collect();
        let offsets: Vec<usize> = pieces
            .iter()
            .map(|&at| at as usize - pieces[0] as usize)
            .collect();
        assert_eq!(
            offsets,
            [0, 112, 320, 384, 400, 448],
            "each rounded to sixteen, one after another"
        );
        // SAFETY: pieces this arena placed, each given back once, run by nothing.
        unsafe {
            // Beside the gap before it, twice, 0.112, then 0.320, then 0.384.
            arena.free(pieces[0], 100);
            arena.free(pieces[1], 200);
            arena.free(pieces[2], 50);
        }
        assert!(!zap_code() || traps(pieces[0], 384));
        assert_eq!(
            arena.place(&[1; 384]).expect("placed"),
            pieces[0],
            "the gap before, joined"
        );
        // SAFETY: as above.
        unsafe {
            // Beside the gap after it, 448.480 first, then 400.480.
            arena.free(pieces[5], 30);
            arena.free(pieces[4], 40);
        }
        assert_eq!(
            arena.place(&[2; 80]).expect("placed"),
            pieces[4],
            "the gap after, joined"
        );
        // SAFETY: as above.
        unsafe {
            // Between two, 0.384 and 400.480 given back, then 384.400 between them.
            arena.free(pieces[0], 384);
            arena.free(pieces[4], 80);
            arena.free(pieces[3], 16);
        }
        assert_eq!(arena.used(), 0);
        assert!(!zap_code() || traps(pieces[0], 480));
        assert_eq!(
            arena.place(&[3; 480]).expect("placed"),
            pieces[0],
            "both, joined"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn an_empty_chunk_goes_back_unless_it_is_the_last() {
        let mut arena = CodeArena::default();
        let big = vec![0_u8; CHUNK - 1024];
        let first = arena.place(&big).expect("placed");
        let second = arena.place(&big).expect("placed");
        assert_eq!(arena.chunks(), 2, "the second did not fit beside the first");
        // SAFETY: pieces this arena placed, run by nothing.
        unsafe { arena.free(first, big.len()) };
        assert_eq!((arena.chunks(), arena.mapped()), (1, CHUNK));
        // SAFETY: as above.
        unsafe { arena.free(second, big.len()) };
        assert_eq!(
            (arena.chunks(), arena.mapped(), arena.used()),
            (1, CHUNK, 0),
            "the last stays"
        );
    }
}
