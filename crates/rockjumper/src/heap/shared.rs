// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory more than one agent can see, behind a `SharedArrayBuffer` or a shared Wasm memory.
//!
//! The bytes never move and only grow, so an address and a length once read stay true. Rust never
//! references them, since a `&[u8]` over bytes another thread writes is undefined, so the engine's
//! accesses are atomic a word at a time. Machine code uses plain loads and stores, so races may
//! tear but stay inside the bytes.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use rockjumper_jit::memory;

// Typed arrays and wasm memories are little-endian, as every target is, so no swaps are needed.
const _: () = assert!(
    cfg!(target_endian = "little"),
    "shared memory assumes a little-endian machine"
);

/// How the bytes are aligned, enough for any atomic access, and for a vector.
const ALIGN: usize = 16;

/// Bytes more than one agent can reach.
pub type SharedBytes = std::sync::Arc<SharedCells>;

/// A `SharedArrayBuffer` on its way to another agent, its memory and covered length.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SharedBuffer {
    /// The memory itself, which both agents will hold.
    pub bytes: SharedBytes,
    /// `Some(n)` for a buffer fixed at `n` bytes, `None` for a growable one.
    ///
    /// A wasm memory's buffer is fixed even as the memory grows, which hands out a new buffer. A
    /// growable one's maximum is [`SharedCells::max_len`].
    pub length: Option<usize>,
}

/// A shared memory's bytes at an address that never changes, and their count.
pub struct SharedCells {
    /// Where the bytes start.
    base: NonNull<u8>,
    /// How many there are. Only ever grows. Written under the lock in `committed`.
    length: AtomicUsize,
    /// The most there can ever be.
    max: usize,
    /// Where the memory came from, which is how it goes back.
    backing: Backing,
    /// How much of a reservation is committed, in whole pages, and the lock serializing growth.
    committed: std::sync::Mutex<usize>,
}

/// Where a shared memory's bytes came from.
#[derive(Clone, Copy, Debug)]
enum Backing {
    /// Nowhere, a memory of no bytes that can never have any.
    Empty,
    /// The allocator, at the one size the memory will ever have.
    Heap(std::alloc::Layout),
    /// Address space held for the maximum, committed as it grows.
    Reserved(usize),
    /// The same under the WebAssembly trap handler, which is told of it.
    Guarded(usize),
}

// SAFETY: the bytes are reached only through the atomic operations below (or by machine code, under
// the rules in the module's documentation), the length is an atomic, and growing takes the lock.
// Nothing in the record belongs to the thread that made it.
unsafe impl Send for SharedCells {}
// SAFETY: as `Send`. Every method takes `&self` and is safe to run from two threads at once.
unsafe impl Sync for SharedCells {}

impl std::fmt::Debug for SharedCells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedCells")
            .field("base", &self.base)
            .field("length", &self.len())
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

impl SharedCells {
    /// `length` zeroed bytes that may grow to `max`, `None` without the address space or memory.
    ///
    /// A memory that can grow reserves its maximum up front, costing only address space.
    #[must_use]
    pub fn new(length: usize, max: usize) -> Option<Self> {
        let max = max.max(length);
        let (base, backing, committed) = if max == 0 {
            (NonNull::<u128>::dangling().cast::<u8>(), Backing::Empty, 0)
        } else if max == length {
            let layout = std::alloc::Layout::from_size_align(length, ALIGN).ok()?;
            // SAFETY: the layout has a non-zero size.
            let base = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?;
            (base, Backing::Heap(layout), length)
        } else {
            let base = memory::reserve(max)?;
            let committed = length.next_multiple_of(memory::page_size());
            // SAFETY: the pages are the start of the reservation just made.
            if !unsafe { memory::commit(base.as_ptr(), committed) } {
                // SAFETY: the reservation was just made, as long as asked, and nothing points into
                // it.
                unsafe { memory::release(base, max) };
                return None;
            }
            (base, Backing::Reserved(max), committed)
        };
        Some(Self {
            base,
            length: AtomicUsize::new(length),
            max,
            backing,
            committed: std::sync::Mutex::new(committed),
        })
    }

    /// The same at the start of a `reserve`-byte reservation, for a guarded wasm memory.
    ///
    /// Accesses past the length then fault in unmapped address space.
    #[must_use]
    pub fn reserving(length: usize, max: usize, reserve: usize) -> Option<Self> {
        let max = max.max(length);
        let reserve = reserve.max(max);
        let base = memory::reserve(reserve)?;
        let committed = length.next_multiple_of(memory::page_size());
        // SAFETY: the pages are the start of the reservation just made.
        if !unsafe { memory::commit(base.as_ptr(), committed) } {
            // SAFETY: the reservation was just made, as long as asked, and nothing points into it.
            unsafe { memory::release(base, reserve) };
            return None;
        }
        crate::wasm::guard::cover(base.as_ptr() as usize, reserve);
        Some(Self {
            base,
            length: AtomicUsize::new(length),
            max,
            backing: Backing::Guarded(reserve),
            committed: std::sync::Mutex::new(committed),
        })
    }

    /// How many bytes there are now. Another agent may make it more a moment later, never less.
    #[must_use]
    pub fn len(&self) -> usize {
        self.length.load(Ordering::SeqCst)
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The most there can ever be.
    #[must_use]
    pub fn max_len(&self) -> usize {
        self.max
    }

    /// Whether the bytes lie at the start of a reservation the WebAssembly trap handler covers.
    #[must_use]
    pub(crate) fn is_guarded(&self) -> bool {
        matches!(self.backing, Backing::Guarded(_))
    }

    /// Where the length is kept for compiled code, plain loads being relaxed atomic ones.
    #[must_use]
    pub(crate) fn length_address(&self) -> *const usize {
        self.length.as_ptr()
    }

    /// Where the bytes start, the same address for as long as the memory exists.
    #[must_use]
    pub(crate) fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    /// Grows to `to` bytes, answering the old count, or `None` where it cannot.
    ///
    /// Below the length, past the maximum or uncommittable. One agent at a time, under the lock.
    pub(crate) fn grow_to(&self, to: usize) -> Option<usize> {
        self.grow(|_| Some(to))
    }

    /// Grows by `by` bytes, as `memory.grow`, answering the old length read under the lock.
    pub(crate) fn grow_by(&self, by: usize) -> Option<usize> {
        self.grow(|before| before.checked_add(by))
    }

    /// Grows to what `to` makes of the length there is, under the lock.
    fn grow(&self, to: impl FnOnce(usize) -> Option<usize>) -> Option<usize> {
        let mut committed = match self.committed.lock() {
            Ok(held) => held,
            Err(poisoned) => poisoned.into_inner(),
        };
        let before = self.length.load(Ordering::SeqCst);
        let to = to(before)?;
        if to < before || to > self.max {
            return None;
        }
        if to == before {
            return Some(before);
        }
        let (Backing::Reserved(reserved) | Backing::Guarded(reserved)) = self.backing else {
            return None;
        };
        let wanted = to.next_multiple_of(memory::page_size()).min(reserved);
        if wanted > *committed {
            // SAFETY: inside the reservation, which lives as long as `self`.
            let at = unsafe { self.base.as_ptr().add(*committed) };
            // SAFETY: the pages from `committed` to `wanted` are the reservation's own.
            if !unsafe { memory::commit(at, wanted - *committed) } {
                return None;
            }
            *committed = wanted;
        }
        // After the commit, an agent that reads the new length finds memory behind it.
        self.length.store(to, Ordering::SeqCst);
        Some(before)
    }

    /// Whether `at..at + count` is inside the bytes there are now.
    fn holds(&self, at: usize, count: usize) -> bool {
        at.checked_add(count).is_some_and(|end| end <= self.len())
    }

    /// Copies `into.len()` bytes from `at` out of the memory, `false` where the range is short.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub fn load(&self, at: usize, into: &mut [u8]) -> bool {
        if !self.holds(at, into.len()) {
            return false;
        }
        // SAFETY: the range is inside bytes that are committed and stay so while `self` lives.
        unsafe { relaxed_load(self.base.as_ptr().add(at), into) };
        true
    }

    /// Copies `from` into the memory at `at`, `false` where the range is short.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub fn store(&self, at: usize, from: &[u8]) -> bool {
        if !self.holds(at, from.len()) {
            return false;
        }
        // SAFETY: as `load`.
        unsafe { relaxed_store(self.base.as_ptr().add(at), from) };
        true
    }

    /// Moves `count` bytes within the memory, as `memmove`, the source read as before the move.
    pub(crate) fn copy_within(&self, from: usize, to: usize, count: usize) -> bool {
        self.copy_from(to, self, from, count)
    }

    /// Moves `count` bytes from `source` at `from` to `to` here, as `memmove`, `false` where short.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn copy_from(&self, to: usize, source: &Self, from: usize, count: usize) -> bool {
        if !source.holds(from, count) || !self.holds(to, count) {
            return false;
        }
        // SAFETY: both ranges were just checked.
        unsafe {
            relaxed_move(
                self.base.as_ptr().add(to),
                source.base.as_ptr().add(from),
                count,
            );
        };
        true
    }

    /// Writes `pattern` over `at..at + count` again and again, as `fill` stores.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn fill(&self, at: usize, count: usize, pattern: &[u8]) -> bool {
        if pattern.is_empty() || !self.holds(at, count) {
            return false;
        }
        // A chunk of the pattern laid end to end, so the loop stores words.
        let mut chunk = [0u8; 256];
        let run = (chunk.len() / pattern.len()) * pattern.len();
        let laid = &mut chunk[..run.min(count)];
        match *pattern {
            [byte] => laid.fill(byte),
            _ => laid
                .iter_mut()
                .zip(pattern.iter().cycle())
                .for_each(|(slot, &byte)| *slot = byte),
        }
        let mut done = 0;
        while done < count {
            let step = run.min(count - done);
            // SAFETY: inside the range checked above.
            unsafe { relaxed_store(self.base.as_ptr().add(at + done), &chunk[..step]) };
            done += step;
        }
        true
    }

    /// One element as an ordinary access reads it, `width` bytes zero-extended, `None` when absent.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn word(&self, at: usize, width: usize) -> Option<u64> {
        if width > 8 || !self.holds(at, width) {
            return None;
        }
        // SAFETY: in bounds, as `load`.
        Some(unsafe { load_word(self.base.as_ptr().add(at), width) })
    }

    /// The address of an element an atomic operation may touch, in bounds and aligned.
    ///
    /// Every typed array element is, starting on a multiple of its width.
    fn atomic_at(&self, at: usize, width: usize) -> Option<*mut u8> {
        if !matches!(width, 1 | 2 | 4 | 8) || !at.is_multiple_of(width) || !self.holds(at, width) {
            return None;
        }
        // SAFETY: in bounds.
        Some(unsafe { self.base.as_ptr().add(at) })
    }

    /// `Atomics.load`, sequentially consistent.
    pub(crate) fn atomic_load(&self, at: usize, width: usize) -> Option<u64> {
        let at = self.atomic_at(at, width)?;
        // SAFETY: aligned and in bounds.
        Some(unsafe { atomic_load(at, width) })
    }

    /// `Atomics.store`, sequentially consistent.
    pub(crate) fn atomic_store(&self, at: usize, width: usize, value: u64) -> bool {
        let Some(at) = self.atomic_at(at, width) else {
            return false;
        };
        // SAFETY: aligned and in bounds.
        unsafe { atomic_store(at, width, value) };
        true
    }

    /// A sequentially consistent read-modify-write. Answers with what was there.
    pub(crate) fn rmw(&self, at: usize, width: usize, op: Rmw, operand: u64) -> Option<u64> {
        let at = self.atomic_at(at, width)?;
        // SAFETY: aligned and in bounds.
        Some(unsafe { atomic_rmw(at, width, op, operand) })
    }

    /// A sequentially consistent compare-and-exchange, answering what was there.
    pub(crate) fn compare_exchange(
        &self,
        at: usize,
        width: usize,
        expected: u64,
        replacement: u64,
    ) -> Option<u64> {
        let at = self.atomic_at(at, width)?;
        // SAFETY: aligned and in bounds.
        Some(unsafe { atomic_compare_exchange(at, width, expected, replacement) })
    }
}

impl Drop for SharedCells {
    fn drop(&mut self) {
        match self.backing {
            Backing::Empty => {}
            // SAFETY: allocated in `new` with this layout. The last holder is gone.
            Backing::Heap(layout) => unsafe { std::alloc::dealloc(self.base.as_ptr(), layout) },
            // SAFETY: reserved in `new` at this length. The last holder is gone, and with it every
            // agent's compiled code that could have held the address.
            Backing::Reserved(reserved) => unsafe { memory::release(self.base, reserved) },
            Backing::Guarded(reserved) => {
                crate::wasm::guard::uncover(self.base.as_ptr() as usize);
                // SAFETY: as `Reserved`.
                unsafe { memory::release(self.base, reserved) };
            }
        }
    }
}

// The operations on an address, shared with the wasm interpreter's span accesses.

/// A byte as an atomic.
///
/// # Safety
/// `at` is valid for a one-byte access for as long as the operation runs.
unsafe fn byte<'a>(at: *mut u8) -> &'a AtomicU8 {
    // SAFETY: the caller's. A byte is always aligned.
    unsafe { AtomicU8::from_ptr(at) }
}

/// The widest access, eight to one bytes, that `addr` is aligned for and `left` holds.
///
/// So integer elements never tear, as ECMAScript's `[[NoTear]]` asks.
fn widest(addr: usize, left: usize) -> usize {
    let mut step = 1usize << addr.trailing_zeros().min(3);
    while step > left {
        step >>= 1;
    }
    step
}

/// Copies `into.len()` bytes out of shared memory, a [`widest`] step at a time.
///
/// # Safety
/// `from..from + into.len()` is valid for reads, and only ever accessed atomically by Rust code.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) unsafe fn relaxed_load(from: *const u8, into: &mut [u8]) {
    let from = from.cast_mut();
    let count = into.len();
    let mut done = 0;
    while done < count {
        // SAFETY: inside the caller's range.
        let at = unsafe { from.add(done) };
        // Whole words once aligned, copied without asking each width.
        if at.addr().is_multiple_of(8) && count - done >= 8 {
            let words = (count - done) / 8;
            for word in 0..words {
                // SAFETY: aligned, and inside the caller's range.
                let value =
                    unsafe { AtomicU64::from_ptr(at.add(8 * word).cast()).load(Ordering::Relaxed) };
                into[done + 8 * word..done + 8 * word + 8].copy_from_slice(&value.to_le_bytes());
            }
            done += 8 * words;
            continue;
        }
        let step = widest(at.addr(), count - done);
        // SAFETY: aligned for the step, and inside the caller's range.
        let word = unsafe { aligned_load(at, step) };
        into[done..done + step].copy_from_slice(&word.to_le_bytes()[..step]);
        done += step;
    }
}

/// Copies `from` into shared memory, the same way.
///
/// # Safety
/// `to..to + from.len()` is valid for writes, and only ever accessed atomically by Rust code.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) unsafe fn relaxed_store(to: *mut u8, from: &[u8]) {
    let count = from.len();
    let mut done = 0;
    while done < count {
        // SAFETY: inside the caller's range.
        let at = unsafe { to.add(done) };
        // Whole words once aligned, as `relaxed_load` reads them.
        if at.addr().is_multiple_of(8) && count - done >= 8 {
            let words = (count - done) / 8;
            for (word, bytes) in from[done..done + 8 * words]
                .as_chunks::<8>()
                .0
                .iter()
                .enumerate()
            {
                let value = u64::from_le_bytes(*bytes);
                // SAFETY: aligned, and inside the caller's range.
                unsafe {
                    AtomicU64::from_ptr(at.add(8 * word).cast()).store(value, Ordering::Relaxed);
                };
            }
            done += 8 * words;
            continue;
        }
        let step = widest(at.addr(), count - done);
        let mut raw = [0u8; 8];
        raw[..step].copy_from_slice(&from[done..done + step]);
        // SAFETY: aligned for the step, and inside the caller's range.
        unsafe { aligned_store(at, step, u64::from_le_bytes(raw)) };
        done += step;
    }
}

/// A relaxed load of `width` bytes at an address aligned for them.
///
/// # Safety
/// `at` is aligned for `width` (one, two, four or eight) and valid for reads.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn aligned_load(at: *mut u8, width: usize) -> u64 {
    // SAFETY: the caller's.
    unsafe {
        match width {
            1 => u64::from(byte(at).load(Ordering::Relaxed)),
            2 => u64::from(AtomicU16::from_ptr(at.cast()).load(Ordering::Relaxed)),
            4 => u64::from(AtomicU32::from_ptr(at.cast()).load(Ordering::Relaxed)),
            _ => AtomicU64::from_ptr(at.cast()).load(Ordering::Relaxed),
        }
    }
}

/// A relaxed store of `value`'s low `width` bytes at an aligned address.
///
/// # Safety
/// As [`aligned_load`], for writes.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn aligned_store(at: *mut u8, width: usize, value: u64) {
    // SAFETY: the caller's.
    unsafe {
        match width {
            1 => byte(at).store(value as u8, Ordering::Relaxed),
            2 => AtomicU16::from_ptr(at.cast()).store(value as u16, Ordering::Relaxed),
            4 => AtomicU32::from_ptr(at.cast()).store(value as u32, Ordering::Relaxed),
            _ => AtomicU64::from_ptr(at.cast()).store(value, Ordering::Relaxed),
        }
    }
}

/// Moves `count` bytes within shared memory a word at a time.
///
/// In the direction that reads no byte after it is written, however the two are aligned.
///
/// # Safety
/// Both ranges are valid, and only ever accessed atomically by Rust code.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) unsafe fn relaxed_move(to: *mut u8, from: *const u8, count: usize) {
    let from = from.cast_mut();
    let forward = to.addr() <= from.addr() || to.addr() >= from.addr() + count;
    let alike = (to.addr() ^ from.addr()).is_multiple_of(8);
    // SAFETY: the caller's ranges, aligned as each asks.
    unsafe {
        match (forward, alike) {
            (true, true) => words_forward(to, from, count),
            (false, true) => words_backward(to, from, count),
            (true, false) => shifted_forward(to, from, count),
            (false, false) => shifted_backward(to, from, count),
        }
    }
}

/// A word as an atomic.
///
/// # Safety
/// `at` is on an eight-byte boundary and valid for an eight-byte access for as long as the
/// operation runs.
unsafe fn word<'a>(at: *mut u8) -> &'a AtomicU64 {
    // SAFETY: the caller's.
    unsafe { AtomicU64::from_ptr(at.cast()) }
}

/// [`relaxed_move`] front to back where `to` and `from` are aligned differently.
///
/// Each word of `to` takes the rest of one `from` word and the start of the next via `carry`.
///
/// # Safety
/// As [`relaxed_move`].
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn shifted_forward(to: *mut u8, from: *mut u8, count: usize) {
    // SAFETY: every access below is inside the caller's ranges, and aligned for its width.
    unsafe {
        let mut done = 0;
        while done < count && !(to.addr() + done).is_multiple_of(8) {
            byte(to.add(done)).store(
                byte(from.add(done)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
            done += 1;
        }
        // How many bytes `from` is short of a word boundary where `to` is on one, one to seven.
        let held = (from.addr() + done).wrapping_neg() % 8;
        if count - done >= held + 8 {
            let mut carry = 0u64;
            for k in 0..held {
                carry |= u64::from(byte(from.add(done + k)).load(Ordering::Relaxed)) << (8 * k);
            }
            while count - done >= held + 8 {
                let next = word(from.add(done + held)).load(Ordering::Relaxed);
                word(to.add(done)).store(carry | next << (8 * held), Ordering::Relaxed);
                carry = next >> (64 - 8 * held);
                done += 8;
            }
            for k in 0..held {
                byte(to.add(done + k)).store((carry >> (8 * k)) as u8, Ordering::Relaxed);
            }
            done += held;
        }
        while done < count {
            byte(to.add(done)).store(
                byte(from.add(done)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
            done += 1;
        }
    }
}

/// [`relaxed_move`] back to front, as [`shifted_forward`], with `carry` from above.
///
/// # Safety
/// As [`relaxed_move`].
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn shifted_backward(to: *mut u8, from: *mut u8, count: usize) {
    let mut left = count;
    // SAFETY: every access below is inside the caller's ranges, and aligned for its width.
    unsafe {
        while left > 0 && !(to.addr() + left).is_multiple_of(8) {
            left -= 1;
            byte(to.add(left)).store(
                byte(from.add(left)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
        // How many bytes `from` is past a word boundary where `to` is on one, one to seven.
        let held = (from.addr() + left) % 8;
        if left >= held + 8 {
            let mut carry = 0u64;
            for k in 0..held {
                carry |=
                    u64::from(byte(from.add(left - held + k)).load(Ordering::Relaxed)) << (8 * k);
            }
            while left >= held + 8 {
                let next = word(from.add(left - held - 8)).load(Ordering::Relaxed);
                word(to.add(left - 8)).store(
                    next >> (8 * held) | carry << (64 - 8 * held),
                    Ordering::Relaxed,
                );
                // Its low `held` bytes are the ones kept, the shift above drops the rest.
                carry = next;
                left -= 8;
            }
            for k in 0..held {
                byte(to.add(left - held + k)).store((carry >> (8 * k)) as u8, Ordering::Relaxed);
            }
            left -= held;
        }
        while left > 0 {
            left -= 1;
            byte(to.add(left)).store(
                byte(from.add(left)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
    }
}

/// [`relaxed_move`] front to back, `to` and `from` aligned alike.
///
/// # Safety
/// As [`relaxed_move`].
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn words_forward(to: *mut u8, from: *mut u8, count: usize) {
    let mut done = 0;
    // SAFETY: every access below is inside the caller's ranges, and aligned for its width.
    unsafe {
        while done < count && !(to.addr() + done).is_multiple_of(8) {
            byte(to.add(done)).store(
                byte(from.add(done)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
            done += 1;
        }
        while count - done >= 8 {
            let word = AtomicU64::from_ptr(from.add(done).cast()).load(Ordering::Relaxed);
            AtomicU64::from_ptr(to.add(done).cast()).store(word, Ordering::Relaxed);
            done += 8;
        }
        while done < count {
            byte(to.add(done)).store(
                byte(from.add(done)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
            done += 1;
        }
    }
}

/// [`relaxed_move`] back to front, as [`words_forward`].
///
/// # Safety
/// As [`relaxed_move`].
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn words_backward(to: *mut u8, from: *mut u8, count: usize) {
    let mut left = count;
    // SAFETY: every access below is inside the caller's ranges, and aligned for its width.
    unsafe {
        while left > 0 && !(to.addr() + left).is_multiple_of(8) {
            left -= 1;
            byte(to.add(left)).store(
                byte(from.add(left)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
        while left >= 8 {
            left -= 8;
            let word = AtomicU64::from_ptr(from.add(left).cast()).load(Ordering::Relaxed);
            AtomicU64::from_ptr(to.add(left).cast()).store(word, Ordering::Relaxed);
        }
        while left > 0 {
            left -= 1;
            byte(to.add(left)).store(
                byte(from.add(left)).load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
    }
}

/// An ordinary access's read of one element, as one access where aligned, else smaller ones.
///
/// A misaligned wasm load may then tear.
///
/// # Safety
/// `at..at + width` is valid for reads, `width` is at most eight.
pub(crate) unsafe fn load_word(at: *mut u8, width: usize) -> u64 {
    if matches!(width, 1 | 2 | 4 | 8) && at.addr().is_multiple_of(width) {
        // SAFETY: aligned for the width, and valid.
        return unsafe { aligned_load(at, width) };
    }
    let mut raw = [0u8; 8];
    // SAFETY: the caller's range.
    unsafe { relaxed_load(at, &mut raw[..width]) };
    u64::from_le_bytes(raw)
}

/// An ordinary access's write of one element, the same way.
///
/// # Safety
/// As [`load_word`], for writes.
pub(crate) unsafe fn store_word(at: *mut u8, width: usize, value: u64) {
    if matches!(width, 1 | 2 | 4 | 8) && at.addr().is_multiple_of(width) {
        // SAFETY: aligned for the width, and valid.
        return unsafe { aligned_store(at, width, value) };
    }
    // SAFETY: the caller's range.
    unsafe { relaxed_store(at, &value.to_le_bytes()[..width]) };
}

/// Which read-modify-write an atomic instruction is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Rmw {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

impl Rmw {
    /// What the stored value becomes, on the two's-complement bit pattern.
    pub(crate) const fn apply(self, held: u64, given: u64) -> u64 {
        match self {
            Self::Add => held.wrapping_add(given),
            Self::Sub => held.wrapping_sub(given),
            Self::And => held & given,
            Self::Or => held | given,
            Self::Xor => held ^ given,
            Self::Exchange => given,
        }
    }
}

/// Runs `$body` with `$atomic` bound to the `$width` atomic at `$at`, answering zero-extended.
macro_rules! with_atomic {
    ($at:expr, $width:expr, | $atomic:ident, $narrow:ident | $body:expr) => {
        // SAFETY: the callers' contract, aligned for the width, and valid.
        unsafe {
            match $width {
                1 => {
                    let $atomic = AtomicU8::from_ptr($at);
                    let $narrow = |value: u64| value as u8;
                    u64::from($body)
                }
                2 => {
                    let $atomic = AtomicU16::from_ptr($at.cast());
                    let $narrow = |value: u64| value as u16;
                    u64::from($body)
                }
                4 => {
                    let $atomic = AtomicU32::from_ptr($at.cast());
                    let $narrow = |value: u64| value as u32;
                    u64::from($body)
                }
                _ => {
                    let $atomic = AtomicU64::from_ptr($at.cast());
                    let $narrow = |value: u64| value;
                    $body
                }
            }
        }
    };
}

/// A sequentially consistent load of `width` bytes, zero-extended.
///
/// # Safety
/// `at` is aligned for `width` (one, two, four or eight) and valid for reads.
pub(crate) unsafe fn atomic_load(at: *mut u8, width: usize) -> u64 {
    with_atomic!(at, width, |atomic, _narrow| atomic.load(Ordering::SeqCst))
}

/// A sequentially consistent store of the low `width` bytes of `value`.
///
/// # Safety
/// As [`atomic_load`], for writes.
pub(crate) unsafe fn atomic_store(at: *mut u8, width: usize, value: u64) {
    with_atomic!(at, width, |atomic, narrow| {
        atomic.store(narrow(value), Ordering::SeqCst);
        narrow(0)
    });
}

/// A sequentially consistent read-modify-write. Answers with the old value, zero-extended.
///
/// # Safety
/// As [`atomic_load`], for reads and writes.
pub(crate) unsafe fn atomic_rmw(at: *mut u8, width: usize, op: Rmw, operand: u64) -> u64 {
    with_atomic!(at, width, |atomic, narrow| {
        let given = narrow(operand);
        match op {
            Rmw::Add => atomic.fetch_add(given, Ordering::SeqCst),
            Rmw::Sub => atomic.fetch_sub(given, Ordering::SeqCst),
            Rmw::And => atomic.fetch_and(given, Ordering::SeqCst),
            Rmw::Or => atomic.fetch_or(given, Ordering::SeqCst),
            Rmw::Xor => atomic.fetch_xor(given, Ordering::SeqCst),
            Rmw::Exchange => atomic.swap(given, Ordering::SeqCst),
        }
    })
}

/// A sequentially consistent compare-and-exchange of the low `width` bytes.
///
/// Answers what was there.
///
/// # Safety
/// As [`atomic_rmw`].
pub(crate) unsafe fn atomic_compare_exchange(
    at: *mut u8,
    width: usize,
    expected: u64,
    replacement: u64,
) -> u64 {
    with_atomic!(at, width, |atomic, narrow| {
        match atomic.compare_exchange(
            narrow(expected),
            narrow(replacement),
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(held) | Err(held) => held,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_memory_is_zero_and_holds_what_is_stored() {
        let cells = SharedCells::new(64, 64).expect("sixty-four bytes");
        assert_eq!(cells.len(), 64);
        let mut out = [1u8; 64];
        assert!(cells.load(0, &mut out));
        assert!(out.iter().all(|&byte| byte == 0));
        assert!(cells.store(3, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]));
        assert_eq!(
            cells.word(3, 4),
            Some(u64::from_le_bytes([1, 2, 3, 4, 0, 0, 0, 0]))
        );
        assert!(
            !cells.store(60, &[0; 5]),
            "past the end, nothing is written"
        );
        assert_eq!(
            cells.grow_to(65),
            None,
            "a memory made at its size cannot grow"
        );
    }

    #[test]
    fn a_growing_memory_keeps_its_address_and_its_bytes() {
        let cells = SharedCells::new(10, 1 << 20).expect("a reservation of a megabyte");
        let base = cells.base();
        assert!(cells.store(8, &0xbeefu16.to_le_bytes()));
        assert_eq!(cells.grow_to(9), None, "a shared memory never shrinks");
        assert_eq!(cells.grow_to(100_000), Some(10));
        assert_eq!(cells.base(), base, "growing does not move the bytes");
        assert_eq!(cells.word(8, 2), Some(0xbeef));
        assert_eq!(cells.word(99_992, 8), Some(0), "new bytes are zero");
        assert_eq!(cells.grow_by(1000), Some(100_000));
        assert_eq!(cells.len(), 101_000);
        assert_eq!(cells.grow_to((1 << 20) + 1), None, "not past the maximum");
    }

    #[test]
    fn moves_and_fills_behave_as_memmove_and_memset() {
        let cells = SharedCells::new(64, 64).expect("sixty-four bytes");
        let ramp: Vec<u8> = (0..64).collect();
        assert!(cells.store(0, &ramp));
        assert!(cells.copy_within(0, 5, 40));
        let mut out = [0u8; 64];
        assert!(cells.load(0, &mut out));
        let mut expected = ramp;
        expected.copy_within(0..40, 5);
        assert_eq!(out.to_vec(), expected);
        assert!(cells.copy_within(9, 1, 50));
        expected.copy_within(9..59, 1);
        assert!(cells.load(0, &mut out));
        assert_eq!(out.to_vec(), expected);
        assert!(cells.fill(2, 12, &[0xaa, 0xbb, 0xcc, 0xdd]));
        assert!(cells.load(0, &mut out));
        assert_eq!(
            &out[2..14],
            &[
                0xaa, 0xbb, 0xcc, 0xdd, 0xaa, 0xbb, 0xcc, 0xdd, 0xaa, 0xbb, 0xcc, 0xdd
            ]
        );
    }

    #[test]
    fn a_fill_is_the_pattern_over_its_range_and_nothing_else() {
        for pattern in [&[0x5a][..], &[1, 2, 3][..]] {
            for count in [0, 3, 9, 255, 258, 1023] {
                let cells = SharedCells::new(1100, 1100).expect("a kilobyte and some");
                assert!(cells.fill(7, count, pattern));
                let mut out = [0u8; 1100];
                assert!(cells.load(0, &mut out));
                let mut expected = [0u8; 1100];
                expected[7..7 + count]
                    .iter_mut()
                    .zip(pattern.iter().cycle())
                    .for_each(|(slot, &byte)| *slot = byte);
                assert_eq!(out, expected, "{count} bytes of {pattern:?}");
            }
        }
    }

    #[test]
    fn a_move_is_memmove_at_every_offset_and_length() {
        let cells = SharedCells::new(256, 256).expect("a page of bytes");
        let ramp: Vec<u8> = (0..=255).collect();
        for from in 0..24 {
            for to in 0..24 {
                for count in (0..=40).chain([64, 100]) {
                    assert!(cells.store(0, &ramp));
                    assert!(cells.copy_within(from, to, count));
                    let mut out = [0u8; 256];
                    assert!(cells.load(0, &mut out));
                    let mut expected = ramp.clone();
                    expected.copy_within(from..from + count, to);
                    assert_eq!(out.to_vec(), expected, "from {from} to {to}, {count} bytes");
                }
            }
        }
    }

    #[test]
    fn a_move_out_of_another_memory_is_a_copy() {
        let (source, target) = (
            SharedCells::new(128, 128).expect("the source"),
            SharedCells::new(128, 128).expect("the target"),
        );
        let ramp: Vec<u8> = (1..=128).collect();
        assert!(source.store(0, &ramp));
        for from in 0..16 {
            for to in 0..16 {
                for count in 0..=40 {
                    assert!(target.fill(0, 128, &[0xee]));
                    assert!(target.copy_from(to, &source, from, count));
                    let mut out = [0u8; 128];
                    assert!(target.load(0, &mut out));
                    let mut expected = [0xeeu8; 128];
                    expected[to..to + count].copy_from_slice(&ramp[from..from + count]);
                    assert_eq!(out, expected, "from {from} to {to}, {count} bytes");
                }
            }
        }
        assert!(
            !target.copy_from(100, &source, 0, 29),
            "past the target's end"
        );
        assert!(
            !target.copy_from(0, &source, 100, 29),
            "past the source's end"
        );
        let mut out = [0u8; 128];
        assert!(target.load(0, &mut out));
        assert_eq!(
            out[15..55],
            ramp[15..55],
            "the last move that fit is still what is there"
        );
    }

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn atomics_are_indivisible_across_threads() {
        let cells = std::sync::Arc::new(SharedCells::new(16, 16).expect("sixteen bytes"));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let cells = std::sync::Arc::clone(&cells);
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        cells.rmw(8, 4, Rmw::Add, 1);
                        cells.compare_exchange(12, 4, 0, 7);
                        // SAFETY: eight is aligned and inside the sixteen bytes.
                        unsafe { atomic_rmw(cells.base().add(0), 8, Rmw::Add, 2) };
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("a thread finished");
        }
        assert_eq!(cells.atomic_load(8, 4), Some(4000));
        assert_eq!(
            cells.atomic_load(12, 4),
            Some(7),
            "only the first exchange found a nought"
        );
        assert_eq!(cells.atomic_load(0, 8), Some(8000));
        assert_eq!(
            cells.atomic_load(1, 4),
            None,
            "an atomic access off its boundary is refused"
        );
    }
}
