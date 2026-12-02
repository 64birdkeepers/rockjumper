// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The cage, reserved address space for collected cells, carved into Immix blocks and lines.
//!
//! A handle is a cell's offset in 8-byte granules, so an address is `base + handle * 8`, one
//! instruction for generated code. The cage is aligned to its size ([`CAGE`]) with its maps at
//! fixed offsets ([`HEADER`], [`MARKS`], [`STARTS`], [`OWNERS`], [`WRITTEN`], [`LINES`]), so one
//! mask gives the base. Cells of [`LARGE`] bytes take whole blocks, and no cell moves.
//!
//! ```text
//! base   header   the allocator's cursor and limit, which generated code bumps too
//!        marks    a bit per granule, the cell beginning there is live, sticky for old cells
//!        starts   a bit per granule, a cell begins there ([`Cage::is_cell`] walks newer holes)
//!        owners   a bit per granule, the cell owns something outside the cage
//!        written  a bit per granule, the exact write barrier, set only for old cells
//!        lines    a byte per line, a live cell touches it
//!        dirty    a byte per block, a cell in it was remembered as written
//!        blocks   32 KB each, 256 lines of 128 bytes
//! ```

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

/// Bytes a handle counts in.
pub(crate) const GRANULE: usize = 8;
/// Bytes in a line, the unit a sweep frees.
pub(crate) const LINE: usize = 128;
pub(crate) const LINE_GRANULES: u32 = (LINE / GRANULE) as u32;
/// Bytes in a block.
pub(crate) const BLOCK: usize = 32 << 10;
pub(crate) const BLOCK_LINES: u32 = (BLOCK / LINE) as u32;
pub(crate) const BLOCK_GRANULES: u32 = (BLOCK / GRANULE) as u32;
/// Cells from this many bytes on get blocks of their own.
pub(crate) const LARGE: usize = BLOCK / 4;

/// The cage's size and alignment, eight gigabytes, so every handle, a granule's index, fits the
/// thirty bits a string's forward word holds.
///
/// Sixteen megabytes under Miri, which holds a whole allocation as memory.
pub(crate) const CAGE: usize = rockjumper_jit::layout::CAGE;
/// Bytes of one bit-per-granule map.
const BITMAP: usize = CAGE / GRANULE / 8;
/// Where the header and each map begin, from the base.
pub(crate) const HEADER: usize = 0;
pub(crate) const MARKS: usize = 16 << 10;
pub(crate) const STARTS: usize = MARKS + BITMAP;
pub(crate) const OWNERS: usize = STARTS + BITMAP;
pub(crate) const WRITTEN: usize = OWNERS + BITMAP;
pub(crate) const LINES: usize = WRITTEN + BITMAP;
pub(crate) const DIRTY: usize = (LINES + CAGE / LINE).next_multiple_of(8);
/// How far a cycle's own marks and line marks lie past the cage's (`engine::cycle`).
///
/// So [`MARKS`] and [`LINES`] stay as they were when a concurrent major began.
const CYCLE: usize = (DIRTY + CAGE / BLOCK - MARKS).next_multiple_of(1 << 16);
const CYCLE_MARKS: usize = MARKS + CYCLE;
const CYCLE_LINES: usize = LINES + CYCLE;
/// Where the first block begins, past the maps.
///
/// Also past every singleton's number, so a compact WebAssembly cell's handle is never one
/// (`layout::AGGREGATE_FIRST`). Only the small cage under Miri needs the second bound.
pub(crate) const FIRST_BLOCK: usize = {
    let maps = (CYCLE_LINES + CAGE / LINE).next_multiple_of(BLOCK);
    let singletons =
        (rockjumper_jit::layout::AGGREGATE_FIRST as usize * GRANULE).next_multiple_of(BLOCK);
    if maps > singletons { maps } else { singletons }
};

const _: () = {
    use rockjumper_jit::layout as contract;
    assert!(
        MARKS == contract::CAGE_MARKS
            && WRITTEN == contract::CAGE_WRITTEN
            && DIRTY == contract::CAGE_DIRTY,
        "compiled code relies on the contract's `CAGE_MARKS`, `CAGE_WRITTEN`, `CAGE_DIRTY`"
    );
    assert!(
        1 << contract::CAGE_BLOCK_SHIFT == BLOCK_GRANULES as usize,
        "compiled code relies on the contract's `CAGE_BLOCK_SHIFT`"
    );
    assert!(
        HEADER as i32
            + (std::mem::offset_of!(Header, windows) + std::mem::offset_of!(Window, cursor)) as i32
            == contract::OBJECT_CURSOR,
        "compiled code relies on the contract's `OBJECT_CURSOR`"
    );
    assert!(
        HEADER as i32
            + (std::mem::offset_of!(Header, windows) + std::mem::offset_of!(Window, limit)) as i32
            == contract::OBJECT_LIMIT,
        "compiled code relies on the contract's `OBJECT_LIMIT`"
    );
    assert!(
        size_of::<Window>() as i32 == contract::WINDOW_BYTES,
        "compiled code relies on the contract's `WINDOW_BYTES`"
    );
    assert!(
        WINDOWS == contract::WINDOWS as usize,
        "compiled code relies on the contract's `WINDOWS`"
    );
    assert!(
        WINDOWS <= u128::BITS as usize,
        "a bit of `open_mask` for every window"
    );
    assert!(
        size_of::<Header>() < MARKS,
        "the header ends before the mark map begins"
    );
    // Read by generated code, which only a 64-bit machine has.
    #[cfg(target_pointer_width = "64")]
    assert!(
        HEADER as i32 + std::mem::offset_of!(Header, cycling) as i32 == contract::CAGE_CYCLING,
        "compiled code relies on the contract's `CAGE_CYCLING`"
    );
    #[cfg(target_pointer_width = "64")]
    assert!(
        HEADER as i32 + std::mem::offset_of!(Header, keeping) as i32 == contract::CAGE_KEEPING,
        "compiled code relies on the contract's `CAGE_KEEPING`"
    );
    assert!(
        CYCLE_MARKS >= DIRTY + CAGE / BLOCK && CYCLE.is_multiple_of(64),
        "a cycle's maps past every other, aligned as the cage's"
    );
};

/// Lines in a window's first hole, doubled at each later one ([`CHUNK_DOUBLINGS`]).
const CHUNK_FIRST: u32 = 4;
/// The fewest free lines a hole is taken with.
///
/// A line alone between survivors holds a cell or two, and the next refill would follow at once,
/// so it waits for a neighbour to die.
const HOLE_LINES_LEAST: u32 = 2;
/// How many times a window's holes double, from four lines to a whole block.
const CHUNK_DOUBLINGS: u8 = 6;

/// How many blocks the cage has room for.
const BLOCKS: u32 = ((CAGE - FIRST_BLOCK) / BLOCK) as u32;

/// The first block's first handle, and the handles in a block.
const FIRST_HANDLE: u32 = (FIRST_BLOCK / GRANULE) as u32;
const BLOCK_HANDLES: u32 = (BLOCK / GRANULE) as u32;

/// Blocks committed at a time ([`Cage::commit_to`]), one system call per step.
const COMMIT_STEP: u32 = 64;

/// How many fresh blocks are touched ahead of the allocator ([`Cage::touch_ahead`]).
///
/// A megabyte, so a program growing its heap fast does not catch up with the toucher.
const AHEAD: u32 = 32;
/// The free blocks a cage keeps however small its heap ([`Cage::discard_free`]).
const FREE_KEPT: usize = 64;
/// How many majors in a row a block must end free before release.
///
/// So a heap that fills and empties each turn keeps its blocks.
const FREE_IDLE_MAJORS: u8 = 8;

/// Whether a cell was made after a request, as the builder's thread asks.
///
/// Stamped by the line, since a hole's free lines hold no live old cell.
#[derive(Debug)]
pub(crate) struct Fresh {
    /// Shared with the cage, since a request's copies may outlive it.
    stamps: std::sync::Arc<Stamps>,
    seen: u32,
    /// The holes the windows were bumping through at the request, boxed to keep copies small.
    windows: Box<[Window; WINDOWS]>,
}

/// One block's lines' stamps.
type LineStamps = [AtomicU32; BLOCK_LINES as usize];

/// How many blocks' stamps hang off one entry of [`Stamps::groups`], eight megabytes of cells.
const STAMP_GROUP: u32 = 256;

/// One group of blocks' stamps, each block's lines' made at the block's first stamp.
type GroupStamps = [std::sync::atomic::AtomicPtr<LineStamps>; STAMP_GROUP as usize];

/// A cage's stamps, each block's lines', made at the block's first stamp.
///
/// Only blocks a hole was taken in during a request have any, and only a group with such a block
/// has a table, so the groups' pointers take four kilobytes.
#[derive(Debug)]
struct Stamps {
    groups: Box<[std::sync::atomic::AtomicPtr<GroupStamps>]>,
    under_way: AtomicU32,
}

impl Stamps {
    /// With no block stamped and no request under way.
    fn new() -> Self {
        let groups = BLOCKS.div_ceil(STAMP_GROUP) as usize;
        Self {
            // SAFETY: a null pointer is all zero bits.
            groups: unsafe {
                Box::<[std::sync::atomic::AtomicPtr<GroupStamps>]>::new_zeroed_slice(groups)
                    .assume_init()
            },
            under_way: AtomicU32::new(0),
        }
    }

    /// A block's lines' stamps, null where no line of it was stamped, as any thread asks.
    #[inline]
    fn lines_of(&self, block: u32) -> *mut LineStamps {
        let group = self.groups[(block / STAMP_GROUP) as usize].load(Ordering::Acquire);
        if group.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: a group's table once made, freed only with the last holder of the stamps.
        let group: &GroupStamps = unsafe { &*group };
        group[(block % STAMP_GROUP) as usize].load(Ordering::Acquire)
    }

    /// The same, made where there are none, as the cage's own thread alone asks.
    #[inline]
    fn lines_made(&self, block: u32) -> &LineStamps {
        let held = &self.groups[(block / STAMP_GROUP) as usize];
        let mut group = held.load(Ordering::Relaxed);
        if group.is_null() {
            // SAFETY: a null pointer is all zero bits.
            group = Box::into_raw(unsafe { Box::<GroupStamps>::new_zeroed().assume_init() });
            held.store(group, Ordering::Release);
        }
        // SAFETY: made above or before, and freed only with the stamps.
        let group: &GroupStamps = unsafe { &*group };
        let held = &group[(block % STAMP_GROUP) as usize];
        let mut lines = held.load(Ordering::Relaxed);
        if lines.is_null() {
            // SAFETY: an atomic of all zero bits is zero.
            lines = Box::into_raw(unsafe { Box::<LineStamps>::new_zeroed().assume_init() });
            held.store(lines, Ordering::Release);
        }
        // SAFETY: made above or before, and freed only with the stamps.
        unsafe { &*lines }
    }

    /// How many groups have a table and how many blocks have stamps, for the tests.
    #[cfg(test)]
    fn made(&self) -> (usize, usize) {
        let mut made = (0, 0);
        for group in &self.groups {
            let group = group.load(Ordering::Relaxed);
            if group.is_null() {
                continue;
            }
            made.0 += 1;
            // SAFETY: a group's table once made, freed only with the stamps.
            let group: &GroupStamps = unsafe { &*group };
            made.1 += group
                .iter()
                .filter(|lines| !lines.load(Ordering::Relaxed).is_null())
                .count();
        }
        made
    }
}

impl Drop for Stamps {
    fn drop(&mut self) {
        for group in &self.groups {
            let group = group.load(Ordering::Relaxed);
            if group.is_null() {
                continue;
            }
            // SAFETY: made by `Box::into_raw` in `Stamps::lines_made`, and dropped once, here.
            let group = unsafe { Box::from_raw(group) };
            for block in &*group {
                let lines = block.load(Ordering::Relaxed);
                if !lines.is_null() {
                    // SAFETY: as the group's table.
                    drop(unsafe { Box::from_raw(lines) });
                }
            }
        }
    }
}

impl Drop for Fresh {
    fn drop(&mut self) {
        self.stamps.under_way.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Fresh {
    /// Whether the cell at `handle` was made since the request, read after the reference.
    pub(crate) fn made_since(&self, handle: u32) -> bool {
        std::sync::atomic::fence(Ordering::Acquire);
        let Some(block) = Cage::block_at(handle).filter(|&block| block < BLOCKS) else {
            return true;
        };
        let lines = self.stamps.lines_of(block);
        let stamp = if lines.is_null() {
            0
        } else {
            // SAFETY: a block's lines' stamps once made, freed only with the last holder of the
            // stamps.
            unsafe {
                (&*lines)[(handle / LINE_GRANULES - Cage::block_line(block)) as usize]
                    .load(Ordering::Relaxed)
            }
        };
        stamp > self.seen
            || self
                .windows
                .iter()
                .any(|window| (window.cursor..window.limit).contains(&handle))
    }
}

/// One allocator window, the hole being bumped through in handles.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Window {
    pub cursor: u32,
    pub limit: u32,
}

/// How many windows a cage has, one per small size class.
///
/// [`rockjumper_jit::layout::WINDOWS`]. Window zero takes the rest.
pub(crate) const WINDOWS: usize = rockjumper_jit::layout::WINDOWS as usize;

/// The granules of an object record's head, counted by the field-payload audit.
#[cfg(feature = "diagnostics")]
fn record_head(head: u64) -> u32 {
    use rockjumper_jit::layout as contract;
    contract::Capacity::of_bytes(
        (head >> (8 * contract::OBJECT_FORM)) as u8,
        (head >> (8 * contract::OBJECT_CAPACITY)) as u8,
    )
    .head_granules()
}

/// The window a cell of `granules` is made in, for Rust and generated code.
#[inline]
#[must_use]
pub(crate) const fn window_of(granules: u32) -> usize {
    rockjumper_jit::layout::window_of(granules) as usize
}

/// The allocator's hot state at [`HEADER`], each window's hole in handles.
///
/// For the objects' cage, also where their runs are ([`runs::runs_of`]).
///
/// [`runs::runs_of`]: super::runs::runs_of
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Header {
    pub windows: [Window; WINDOWS],
    pub runs: *mut super::runs::Runs,
    /// And the watched objects' registry ([`watch`]), which a slot write fires.
    ///
    /// [`watch`]: super::watch
    pub watches: *mut super::watch::Watches,
    /// Nonzero while a cycle's helpers mark, read by generated code before it trims a run.
    pub cycling: u32,
    /// Nonzero while a major in part counts on the written bit of every old cell written, so
    /// generated code's barrier lets no old value through ([`Cage::set_keeping`]).
    pub keeping: u32,
    /// What the sampling heap profiler keeps here, null where none samples.
    pub sampling: *mut Sampling,
}

/// A cage's part in the sampling heap profiler.
///
/// A cell is sampled where the bytes since the last sample pass an exponential draw. A window's
/// limit is lowered to the next sample, so no bump pays when off.
pub(crate) struct Sampling {
    /// The mean distance between two samples, in granules.
    mean: f64,
    /// The generator the distances are drawn from (xorshift64*).
    state: u64,
    /// Each window's hole's own end where its limit was lowered, else zero.
    real: [u32; WINDOWS],
    /// Where in each window's hole `left` counts from.
    from: [u32; WINDOWS],
    /// The granules each window has to make before its next sample, and the large cells.
    left: [u64; WINDOWS],
    large: u64,
    /// The cells sampled since the engine last took them, handle and granules.
    taken: Vec<(u32, u32)>,
}

impl Sampling {
    /// The granules to the next sample, `-ln(u) × mean`.
    fn interval(&mut self) -> u64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let drawn = self.state.wrapping_mul(0x2545_f491_4f6c_dd1d);
        // In (0, 1], never zero, whose logarithm is not a number.
        let unit = ((drawn >> 11) + 1) as f64 / (1u64 << 53) as f64;
        (-unit.ln() * self.mean).clamp(1.0, f64::from(u32::MAX)) as u64
    }

    /// What a window made since `from`, up to `cursor`, off its distance.
    fn made(&mut self, window: usize, cursor: u32) {
        if cursor > self.from[window] {
            self.left[window] =
                self.left[window].saturating_sub(u64::from(cursor - self.from[window]));
        }
        self.from[window] = cursor;
    }
}

/// What a block is doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Block {
    /// Nothing live in it, the next fresh block the allocator takes.
    Free,
    /// Some lines live, its holes are allocated into.
    Recyclable,
    /// The block being allocated into now.
    Current,
    /// The first block of a large cell, which takes this many blocks.
    Large(u32),
    /// A block past the first of a large cell.
    LargeTail,
    /// A small-cell block a deferred major sweep has still to sweep ([`Cage::defer_sweep`]).
    ///
    /// Nothing is allocated in it until then, and its marks say which cells live.
    Unswept,
    /// The first block of a large cell the deferred sweep has still to look at.
    UnsweptLarge(u32),
}

/// What a sweep found.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Swept {
    /// Cells that died.
    pub dead: u32,
    /// Lines free after it.
    pub(crate) free_lines: u32,
    /// Blocks with nothing live, given back to the free list.
    pub(crate) free_blocks: u32,
}

/// Words of a bit-per-granule map one block covers.
const WORDS_PER_BLOCK: usize = BLOCK_GRANULES as usize / 64;
/// Map words in a cache line, of which a block's words are whole lines.
const LINE_WORDS: usize = 8;
const _: () = assert!(
    WORDS_PER_BLOCK.is_multiple_of(LINE_WORDS),
    "a written line read at once never reaches into the next block"
);

/// The marks and line marks a marking left, a block's beside the next's
/// ([`Cage::keep_marks_twice`]).
#[derive(Default)]
pub(crate) struct KeptMarks {
    marks: Vec<u64>,
    lines: Vec<u8>,
    /// Whether a block was in use when its marks were kept, the rest of the room is stale.
    held: Vec<bool>,
}

impl KeptMarks {
    /// Holds no block's marks any more, and gives the maps' room back.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }
}

/// What a marking wrote, kept for a heap verifier ([`Cage::snapshot_marks`]).
pub(crate) struct MarkSnapshot {
    marks: Vec<u64>,
    written: Vec<u64>,
    lines: Vec<u8>,
}

/// The blocks a sweep reads a word at a time ([`Cage::plan_sweep`]).
#[derive(Debug)]
pub(crate) struct SweepPlan {
    pub blocks: Vec<u32>,
    pub swept: Vec<BlockSwept>,
}

/// Marks a live cell and every line it touches, from any marking thread.
///
/// Answers whether it was marked already.
///
/// # Safety
/// `marking` is a cage's base or [`CYCLE`] past it, and `handle` one of its handles.
#[inline]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "the maps begin eight-aligned past the cage's aligned base"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn mark_at(marking: *mut u8, handle: u32, granules: u32) -> bool {
    // SAFETY: as the caller promises. The marks' words are eight-aligned and live as long as the
    // reservation, and while marking runs every access to them is atomic.
    let word =
        unsafe { AtomicU64::from_ptr(marking.add(MARKS).cast::<u64>().add(handle as usize / 64)) };
    if super::arena::claim(word, 1 << (handle % 64)) {
        return true;
    }
    // SAFETY: as above.
    unsafe { mark_cell_lines(marking, handle, granules) };
    false
}

/// Marks every line a cell of `granules` at `handle` touches, from any marking thread.
///
/// # Safety
/// As [`mark_at`].
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn mark_cell_lines(marking: *mut u8, handle: u32, granules: u32) {
    let (first, last) = (
        handle / LINE_GRANULES,
        (handle + granules - 1) / LINE_GRANULES,
    );
    // Its first and last line, one store each with no branch.
    // SAFETY: as the caller promises.
    unsafe {
        mark_line_at(marking, first);
        mark_line_at(marking, last);
        if last > first + 1 {
            mark_lines_at(marking, first + 1, last - 1);
        }
    }
}

/// The line's byte set, atomically, as marking threads share the map. A one written twice is a one.
///
/// # Safety
/// As [`mark_at`], for a line of the cage.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn mark_line_at(marking: *mut u8, line: u32) {
    // SAFETY: as the caller promises, the line map covers every line of the reservation, and a
    // line's byte is only ever written atomically while marking runs.
    unsafe { AtomicU8::from_ptr(marking.add(LINES + line as usize)) }.store(1, Ordering::Relaxed);
}

/// Sets lines `first` to `last` with atomic stores, eight at a time where aligned.
///
/// # Safety
/// As [`mark_line_at`], for every line from `first` to `last`.
#[cold]
#[inline(never)]
unsafe fn mark_lines_at(marking: *mut u8, first: u32, last: u32) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let mut line = first;
    while line <= last && !(LINES + line as usize).is_multiple_of(8) {
        // SAFETY: as the caller promises.
        unsafe { mark_line_at(marking, line) };
        line += 1;
    }
    while line + 8 <= last + 1 {
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "the loop above stopped at an eight-aligned line byte, and the base is aligned to the cage"
        )]
        let word = marking.wrapping_add(LINES + line as usize).cast::<u64>();
        // SAFETY: eight lines' bytes inside the line map, eight-aligned (checked above), only ever
        // written atomically while marking runs.
        unsafe { AtomicU64::from_ptr(word) }.store(ONES, Ordering::Relaxed);
        line += 8;
    }
    while line <= last {
        // SAFETY: as the caller promises.
        unsafe { mark_line_at(marking, line) };
        line += 1;
    }
}

/// A cage as a concurrent marking sees it (`engine::concurrent`).
///
/// With the cycle's block handles, marking into the cycle's maps.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CycleView {
    base: NonNull<u8>,
    limit: u32,
}

// SAFETY: see the type's paragraph, every access through it is atomic, to maps and cells that stay
// mapped while it is used.
unsafe impl Send for CycleView {}
// SAFETY: as above.
unsafe impl Sync for CycleView {}

impl CycleView {
    /// Whether `handle` is in a block that was handed out when the cycle began.
    #[inline]
    #[must_use]
    pub(crate) fn holds(self, handle: u32) -> bool {
        (FIRST_HANDLE..self.limit).contains(&handle)
    }

    /// The first handle past the blocks the view reaches.
    #[inline]
    #[must_use]
    pub(crate) fn limit(self) -> u32 {
        self.limit
    }

    /// The view as far as `limit`, the blocks handed out later in the cycle.
    #[inline]
    #[must_use]
    pub(crate) fn until(self, limit: u32) -> Self {
        Self { limit, ..self }
    }

    /// Where the cell `handle` begins.
    #[inline]
    #[must_use]
    pub(crate) fn address(self, handle: u32) -> *const u8 {
        self.base.as_ptr().wrapping_add(handle as usize * GRANULE)
    }

    /// The handle of the cell at `address`, in a block of the cycle's start.
    #[inline]
    #[must_use]
    pub(crate) fn handle_at(self, address: usize) -> Option<u32> {
        let handle =
            u32::try_from(address.wrapping_sub(self.base.as_ptr() as usize) / GRANULE).ok()?;
        (address >= self.base.as_ptr() as usize && self.holds(handle)).then_some(handle)
    }

    /// Whether `address` is in the cage at all.
    #[inline]
    #[must_use]
    pub(crate) fn caged(self, address: usize) -> bool {
        base_of(address) == self.base.as_ptr() as usize
    }

    /// Whether the cell was old when the cycle began ([`Cage::is_old`]).
    #[inline]
    #[must_use]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the maps begin eight-aligned past the cage's aligned base"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn is_old(self, handle: u32) -> bool {
        debug_assert!(self.holds(handle), "the handle is one of this cage's");
        // SAFETY: a handle of a block handed out, whose marks are committed.
        unsafe {
            AtomicU64::from_ptr(
                self.base
                    .as_ptr()
                    .add(MARKS)
                    .cast::<u64>()
                    .add(handle as usize / 64),
            )
        }
        .load(Ordering::Relaxed)
            & (1 << (handle % 64))
            != 0
    }

    /// Marks an old cell and its lines in the cycle's maps.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn mark(self, handle: u32, granules: u32) -> bool {
        debug_assert!(self.holds(handle), "the handle is one of this cage's");
        // SAFETY: the cycle's maps of a block handed out, committed with it.
        unsafe { mark_at(self.base.as_ptr().add(CYCLE), handle, granules) }
    }
}

impl SweepPlan {
    /// Sweeps every block of the plan on this thread, the cage's own.
    #[cfg(test)]
    pub(crate) fn sweep_alone(&mut self, sweeper: Sweeper) {
        for (&block, swept) in self.blocks.iter().zip(&mut self.swept) {
            // SAFETY: a block of the plan, swept once, on the thread that owns the cage.
            *swept = unsafe { sweeper.sweep_block(block) };
        }
    }
}

/// What sweeping one block found.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct BlockSwept {
    /// Cells left in it.
    cells: u16,
    /// Lines they touch.
    lines: u16,
    /// Cells that died.
    dead: u16,
    /// Whether one that died owned something, which [`Cage::finish_sweep`] tells of.
    owners: bool,
}

/// A cage's maps, lent to the sweeping threads, by base address.
///
/// A block's sweep writes only that block's words.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sweeper(NonNull<u8>);

// SAFETY: a sweeper is only read through, and written through at the words of the blocks a thread
// was given to sweep (`Sweeper::sweep_block`'s contract), while the cage's own thread leaves those
// words alone until the sweep is finished.
unsafe impl Send for Sweeper {}
// SAFETY: as above.
unsafe impl Sync for Sweeper {}

impl Sweeper {
    /// One block's part of [`Cage::end_cycle`], the cycle's marks made the block's own.
    ///
    /// # Safety
    /// `block` is a used block of the cage, and no other thread touches its words of these maps.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the maps begin eight-aligned past the cage's aligned base"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn end_cycle_block(&self, block: u32) {
        let (words, lines) = (
            Cage::block_handle(block) as usize / 64,
            Cage::block_line(block) as usize,
        );
        let base = self.0.as_ptr();
        let map = |offset: usize| base.wrapping_add(offset).cast::<u64>();
        // SAFETY: the block's words of each bitmap and its bytes of each line map, all committed
        // with it and apart from one another (the caller's contract).
        unsafe {
            std::ptr::copy_nonoverlapping(
                map(CYCLE_MARKS).add(words),
                map(MARKS).add(words),
                WORDS_PER_BLOCK,
            );
            map(CYCLE_MARKS).add(words).write_bytes(0, WORDS_PER_BLOCK);
            map(WRITTEN).add(words).write_bytes(0, WORDS_PER_BLOCK);
            std::ptr::copy_nonoverlapping(
                base.add(CYCLE_LINES + lines),
                base.add(LINES + lines),
                BLOCK_LINES as usize,
            );
            base.add(CYCLE_LINES + lines)
                .write_bytes(0, BLOCK_LINES as usize);
        }
    }

    /// Sweeps one block's maps, clearing the dead cells' bits and counting live lines.
    ///
    /// The owner bits are left for [`Cage::finish_sweep`].
    ///
    /// # Safety
    /// `block` is in a sweep in progress, swept by one thread, and nothing else touches the plan's
    /// blocks.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a map is eight-byte aligned, in a reservation aligned to its whole size"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn sweep_block(self, block: u32) -> BlockSwept {
        let base = self.0.as_ptr();
        let first = Cage::block_handle(block) as usize / 64;
        // SAFETY: the maps' fixed places in the reservation, which cover every block. The words of
        // this block are this thread's alone (the caller's contract).
        let (marks, starts, owners, written) = unsafe {
            (
                base.add(MARKS).cast::<u64>().add(first),
                base.add(STARTS).cast::<u64>().add(first),
                base.add(OWNERS).cast::<u64>().add(first),
                base.add(WRITTEN).cast::<u64>().add(first),
            )
        };
        let (mut cells, mut dead, mut owned) = (0, 0, 0);
        for word in 0..WORDS_PER_BLOCK {
            // SAFETY: as above, a word of the block, in each map.
            unsafe {
                // Every mark is at a cell's start, so unmarked starts are the dead.
                let mark = marks.add(word).read();
                let start = starts.add(word).read();
                let dying = start & !mark;
                cells += mark.count_ones();
                if start != mark {
                    starts.add(word).write(mark);
                }
                if dying != 0 {
                    dead += dying.count_ones();
                    let written = written.add(word);
                    written.write(written.read() & mark);
                }
                // An owner that died, started or not, generated code's cells own nothing when they
                // are made, but may come to.
                owned |= owners.add(word).read() & !mark;
            }
        }
        // SAFETY: the caller's.
        let lines = unsafe { self.live_lines(block) };
        BlockSwept {
            cells: cells as u16,
            lines: lines as u16,
            dead: dead as u16,
            owners: owned != 0,
        }
    }

    /// A block's lines a live cell touches, a byte each, read eight at a time.
    ///
    /// # Safety
    /// Nothing is writing the block's line bytes.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a block's line bytes begin on a multiple of 256 from the map's eight-aligned start"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn live_lines(self, block: u32) -> u32 {
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        // SAFETY: the line map's place in the reservation, which covers every block.
        let lines = unsafe {
            self.0
                .as_ptr()
                .add(LINES + Cage::block_line(block) as usize)
                .cast::<u64>()
        };
        (0..BLOCK_LINES as usize / 8)
            .map(|at| {
                // SAFETY: as above, eight of the block's line bytes.
                let bytes = unsafe { lines.add(at).read() };
                // The top bit of each byte that is not zero, its low seven bits carried into it,
                // or it was set.
                ((((bytes & LOW) + LOW) | bytes) & !LOW).count_ones()
            })
            .sum()
    }
}

/// Blocks a sweep reads alone before it calls helpers, which take long to wake.
const SWEPT_ALONE: usize = 128;

/// Blocks a sweeping thread takes at a time.
const SWEPT_TOGETHER: usize = 16;

/// Blocks [`Cage::end_cycle`] ends alone before calling helpers, and a thread's share.
const ENDED_ALONE: usize = 512;
const ENDED_TOGETHER: usize = 64;

/// Sweeps the planned blocks of several cages on every core.
///
/// Threads take blocks a chunk at a time, `mine` running on this thread meanwhile.
pub(crate) fn sweep_planned<R>(
    plans: &mut [(Sweeper, &mut SweepPlan)],
    mine: impl FnOnce() -> R,
) -> R {
    let blocks: usize = plans.iter().map(|(_, plan)| plan.blocks.len()).sum();
    let shared = crate::switches::gc_share();
    let together = if shared { 1 } else { SWEPT_TOGETHER };
    let mut chunks = Vec::with_capacity(blocks.div_ceil(together) + plans.len());
    for (sweeper, plan) in plans.iter_mut() {
        let SweepPlan { blocks, swept } = &mut **plan;
        for (blocks, swept) in blocks.chunks(together).zip(swept.chunks_mut(together)) {
            chunks.push((*sweeper, blocks, swept));
        }
    }
    // A chunk per index, each taken once, so no two threads want one lock.
    let chunks: Vec<_> = chunks
        .into_iter()
        .map(|chunk| std::sync::Mutex::new(Some(chunk)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = |_: usize| {
        while let Some(slot) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
            let taken = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let Some((sweeper, blocks, swept)) = taken else {
                continue;
            };
            for (&block, found) in blocks.iter().zip(swept) {
                // SAFETY: a block of a plan in progress, in a chunk only this thread took. The
                // cages' own thread is running `mine` or this, neither of which touches a plan's
                // blocks.
                *found = unsafe { sweeper.sweep_block(block) };
            }
        }
    };
    let helpers = super::helper_threads::helpers();
    let wanted = match (shared, blocks < SWEPT_ALONE) {
        (true, _) => super::helper_threads::threads(),
        (false, true) => 0,
        (false, false) => (blocks / SWEPT_TOGETHER).min(super::helper_threads::threads()),
    };
    helpers.run(wanted, &work, || {
        let mine = mine();
        work(0);
        mine
    })
}

/// Gives a major's freed memory back on a thread of its own.
mod unmapper {
    use std::sync::{Condvar, Mutex, OnceLock};

    #[derive(Default)]
    struct Queue {
        /// Address and length of each run of blocks waiting for the thread.
        ranges: Vec<(usize, usize)>,
        /// Ranges handed over and ranges done since the start, which the thread takes in order.
        handed: usize,
        done: usize,
    }

    struct Unmapper {
        queue: Mutex<Queue>,
        /// The thread's, rung when ranges are handed over.
        work: Condvar,
        /// Rung whenever the thread has done what it took.
        progress: Condvar,
        /// What the thread does with a range.
        job: unsafe fn(usize, usize),
    }

    /// A thread of its own for each job, started on first use.
    fn started(
        one: &'static OnceLock<Option<&'static Unmapper>>,
        name: &str,
        class: crate::os::class::ThreadType,
        job: unsafe fn(usize, usize),
    ) -> Option<&'static Unmapper> {
        *one.get_or_init(|| {
            let unmapper: &'static Unmapper = Box::leak(Box::new(Unmapper {
                queue: Mutex::new(Queue::default()),
                work: Condvar::new(),
                progress: Condvar::new(),
                job,
            }));
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    crate::os::class::of(class).adopt();
                    serve(unmapper);
                })
                .ok()
                .map(|_| unmapper)
        })
    }

    fn unmapper() -> Option<&'static Unmapper> {
        static ONE: OnceLock<Option<&'static Unmapper>> = OnceLock::new();
        // Nobody waits on it, at a utility level, never in a core a frame wanted.
        started(
            &ONE,
            "rockjumper-unmapper",
            crate::os::class::ThreadType::Utility,
            discard,
        )
    }

    /// The thread that touches fresh blocks ahead of a cage's allocator ([`touch`]).
    fn toucher() -> Option<&'static Unmapper> {
        static ONE: OnceLock<Option<&'static Unmapper>> = OnceLock::new();
        started(
            &ONE,
            "rockjumper-toucher",
            crate::os::class::ThreadType::Default,
            touch_pages,
        )
    }

    /// # Safety
    /// Whole free blocks of a cage, handed over by `give`, written by nothing until `wait` has seen
    /// this done, and their reservation kept until then (`Cage::drop`).
    unsafe fn discard(at: usize, bytes: usize) {
        // SAFETY: the caller's.
        unsafe {
            rockjumper_jit::memory::discard(std::ptr::with_exposed_provenance_mut(at), bytes);
        };
    }

    /// Makes each page of the range memory by an atomic add of zero.
    ///
    /// # Safety
    /// Committed blocks of a cage, which nothing else reads or writes and whose reservation is
    /// kept until `touched` has seen this done.
    unsafe fn touch_pages(at: usize, bytes: usize) {
        for page in (at..at + bytes).step_by(rockjumper_jit::memory::page_size()) {
            // SAFETY: the caller's. A byte is aligned anywhere.
            unsafe {
                std::sync::atomic::AtomicU8::from_ptr(std::ptr::with_exposed_provenance_mut(page))
            }
            .fetch_add(0, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn lock(unmapper: &Unmapper) -> std::sync::MutexGuard<'_, Queue> {
        unmapper
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn serve(unmapper: &Unmapper) {
        let mut queue = lock(unmapper);
        loop {
            while queue.ranges.is_empty() {
                queue = unmapper
                    .work
                    .wait(queue)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            let ranges = std::mem::take(&mut queue.ranges);
            drop(queue);
            for &(at, bytes) in &ranges {
                // SAFETY: what whoever handed the range over promised of it (`give`, `touch`).
                unsafe { (unmapper.job)(at, bytes) };
            }
            queue = lock(unmapper);
            queue.done += ranges.len();
            unmapper.progress.notify_all();
        }
    }

    /// Queues `ranges` for the thread, and the ticket [`finish`] takes to wait for them.
    fn hand(unmapper: &Unmapper, ranges: impl IntoIterator<Item = (usize, usize)>) -> usize {
        let mut queue = lock(unmapper);
        let before = queue.ranges.len();
        queue.ranges.extend(ranges);
        queue.handed += queue.ranges.len() - before;
        let ticket = queue.handed;
        drop(queue);
        unmapper.work.notify_one();
        ticket
    }

    /// Until the thread has done every range up to `ticket`.
    fn finish(unmapper: &Unmapper, ticket: usize) {
        let mut queue = lock(unmapper);
        while queue.done < ticket {
            queue = unmapper
                .progress
                .wait(queue)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Hands `ranges` over to be given back. Given back here where no thread could be started.
    pub(super) fn give(ranges: Vec<(usize, usize)>) {
        let Some(unmapper) = unmapper() else {
            for (at, bytes) in ranges {
                // SAFETY: as `serve`'s, on the cage's own thread.
                unsafe { discard(at, bytes) };
            }
            return;
        };
        hand(unmapper, ranges);
    }

    /// Until everything handed over is given back.
    pub(super) fn wait() {
        if let Some(unmapper) = unmapper() {
            let all = lock(unmapper).handed;
            finish(unmapper, all);
        }
    }

    /// Hands the committed range over to be touched, or leaves it to first writes.
    ///
    /// The ticket [`touched`] takes, `None` where no thread could be started.
    pub(super) fn touch(at: usize, bytes: usize) -> Option<usize> {
        toucher().map(|toucher| hand(toucher, [(at, bytes)]))
    }

    /// Until the range `ticket` stands for is touched, and with it every range before.
    pub(super) fn touched(ticket: usize) {
        if let Some(toucher) = toucher() {
            finish(toucher, ticket);
        }
    }
}

/// The cage, the reservation and the allocator's bookkeeping.
#[derive(Debug)]
pub(crate) struct Cage {
    base: NonNull<u8>,
    /// Blocks handed out at some time, everything a sweep looks at.
    used: u32,
    /// Blocks committed, with their part of every map, never fewer than [`Cage::used`].
    ///
    /// A page of the reservation is memory only once committed.
    committed: u32,
    blocks: Vec<Block>,
    /// Whether a block was allocated in since the last sweep, for minor sweeps.
    touched: Vec<bool>,
    /// Every block `touched` holds, perhaps with some it no longer does, what a minor sweeps.
    touched_blocks: Vec<u32>,
    /// The blocks a minor found free and recyclable, before they go into the lists.
    found: (Vec<u32>, Vec<u32>),
    /// Whether the sweep planned last is a minor's of the blocks `touched_blocks` lists.
    listed: bool,
    /// Blocks with nothing in them, to take whole.
    free: Vec<u32>,
    /// Whether a major sweep is deferred until [`Cage::finish_sweep`].
    unswept: bool,
    /// Which free blocks have given their memory back ([`Cage::discard_free`]).
    discarded: Vec<bool>,
    /// Whether blocks given back after a major may still be on their way ([`unmapper`]).
    discarding: bool,
    /// Whether fresh blocks are touched ahead of the allocator ([`Cage::touch_ahead`]).
    ahead: bool,
    ahead_step: u32,
    /// The toucher's ticket for the blocks handed over last, until the allocator reaches them.
    touching: Option<usize>,
    /// Whether the next major keeps the free blocks' idle counts.
    holding: bool,
    /// Whether a free block is taken before the holes of old ones, from the first realm that went.
    free_first: bool,
    /// How many majors in a row each block ended free ([`FREE_IDLE_MAJORS`]).
    idle: Vec<u8>,
    /// Blocks with holes, to allocate into before a fresh one.
    recyclable: Vec<u32>,
    /// The block holes are taken from, and the line to look from.
    current: u32,
    next_line: u32,
    /// Granules handed out since the last sweep, by Rust and generated code alike.
    allocated: u64,
    charged: u64,
    live: u64,
    /// Holes handed to windows over the cage's life, for `--dump-counters`.
    taken: (u64, u64),
    /// The cells in each block and in all, as the last sweep counted them.
    cells_in: Vec<u16>,
    population: u64,
    /// The live lines in each block as the last sweep that looked counted them.
    ///
    /// A minor sweep recounts only the blocks it looks at.
    lines_in: Vec<u16>,
    /// How big a cell is from its first word, where generated code allocates.
    sized: Option<Sizing>,
    /// Whether this cage's cells use a window per size ([`window_of`]) or window zero.
    classes: bool,
    /// Whether this is the strings' cage, whose ropes get a window of their own.
    strings: bool,
    /// How many of [`Cage::holes`] a promotion has made old already ([`Cage::promote`]).
    flushed: u32,
    /// Whether a large cell was made since the last promotion, which then looks for it.
    larges: bool,
    /// The holes allocated into since the last sweep, `[start, end)` each.
    ///
    /// Generated code's cells there have no start bit until the collector gives one.
    holes: Vec<Hole>,
    /// Where each window's open hole begins, `u32::MAX` for none.
    open: [u32; WINDOWS],
    /// Which windows have an open hole, a bit each, for [`Cage::hole_of`].
    open_mask: u128,
    /// Each block's request count at its last hole, for the builder's thread ([`Fresh`]).
    stamps: std::sync::OnceLock<std::sync::Arc<Stamps>>,
    /// Requests begun ([`Cage::fresh_since_now`]).
    requests: AtomicU32,
    /// How many holes each window has taken, which sets how big the next is.
    refills: [u8; WINDOWS],
    /// Where each block's holes end in [`Cage::holes`], each pointing back ([`Hole::before`]).
    ///
    /// `u32::MAX` for a block with none since the last sweep.
    holes_from: Vec<u32>,
    /// Where the marking reaches its maps from, the base or [`CYCLE`] past it.
    ///
    /// During a cycle it marks into [`CYCLE_MARKS`] and [`CYCLE_LINES`].
    marking: NonNull<u8>,
    #[cfg(feature = "diagnostics")]
    field_payload: Option<Box<super::field_payload::Audit>>,
}

/// A hole that was allocated into, its stride, and the previous hole in its block.
#[derive(Clone, Copy, Debug)]
struct Hole {
    start: u32,
    end: u32,
    stride: u32,
    before: u32,
}

/// The stride of a span whose cells all have start bits ([`Cage::forget_hole`]).
const NOTED: u32 = u32::MAX;

/// A hole's cells, `[start, end)`, each `stride` granules, or sized by their first word.
type Span = (u32, u32, u32);

/// The start bits of one-size cells of a hole, a map word at a time.
///
/// `each` gets every word a cell begins in and those cells' bits.
fn strided_starts((start, end, stride): Span, mut each: impl FnMut(usize, u64)) {
    debug_assert!(
        stride != 0,
        "a hole whose cells say their own size is walked"
    );
    if start >= end {
        return;
    }
    let every = EVERY[stride.min(64) as usize];
    let last = (end - 1) / 64;
    // Where the first cell of a word begins, carried by subtraction from word to word.
    let (mut word, mut from, mut back) = (start / 64, start % 64, u32::MAX);
    loop {
        let mut bits = if from < 64 { every << from } else { 0 };
        // The hole ends in this word, no cell begins past its end.
        if end / 64 == word {
            bits &= (1 << (end % 64)) - 1;
        }
        if bits != 0 {
            each(word as usize, bits);
        }
        if word == last {
            return;
        }
        if back == u32::MAX {
            back = 64 % stride;
        }
        from = if from >= 64 {
            from - 64
        } else if from >= stride {
            // The hole's first word alone, which begins wherever the hole does.
            from + (64 - from).div_ceil(stride) * stride - 64
        } else if from >= back {
            from - back
        } else {
            from + stride - back
        };
        word += 1;
    }
}

/// A bit every so many, the starts of one-size cells in a word.
const EVERY: [u64; 65] = {
    let mut every = [1u64; 65];
    let mut stride = 1;
    while stride < 64 {
        let mut at = stride;
        while at < 64 {
            every[stride] |= 1 << at;
            at += stride;
        }
        stride += 1;
    }
    every
};

/// How big a cell is, read from its first word by shifts and masks.
///
/// A rule rather than a function, since a hole's walk reads it for every cell.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sizing {
    base: u32,
    fields: [(u32, u64); 2],
    /// A bit that, set, makes the cell this many granules shorter, a compact object.
    less: (u32, u32),
}

impl Sizing {
    /// `base` granules and the field of the word at `shift`, `mask` wide.
    #[must_use]
    pub(crate) const fn field(base: u32, shift: u32, mask: u64) -> Self {
        Self {
            base,
            fields: [(shift, mask), (0, 0)],
            less: (0, 0),
        }
    }

    /// `base` granules and the larger of two fields.
    #[must_use]
    pub(crate) const fn larger_of(base: u32, first: (u32, u64), second: (u32, u64)) -> Self {
        Self {
            base,
            fields: [first, second],
            less: (0, 0),
        }
    }

    /// The same, `granules` fewer where the bit at `bit` is set.
    #[must_use]
    pub(crate) const fn less_where(self, bit: u32, granules: u32) -> Self {
        Self {
            less: (bit, granules),
            ..self
        }
    }

    /// The granules of a cell whose first word is `head`.
    #[inline]
    #[must_use]
    pub(crate) const fn of(self, head: u64) -> u32 {
        let [(first, low), (second, high)] = self.fields;
        let (a, b) = ((head >> first) & low, (head >> second) & high);
        let (bit, less) = self.less;
        // Saturated, so a field at its widest asks for more than any cell rather than wrapping to a
        // cell too small for what is written into it.
        self.base
            .saturating_add(if a > b { a } else { b } as u32)
            .saturating_sub(((head >> bit) & 1) as u32 * less)
    }
}

/// The base of the cage an address inside one belongs to.
#[inline]
#[must_use]
pub(crate) fn base_of(address: usize) -> usize {
    address & !(CAGE - 1)
}

/// How many [`CAGE`]s of the address space the registry covers.
#[cfg(target_pointer_width = "64")]
const BASES: usize = (if cfg!(miri) { 1 << 40 } else { 1 << 48 }) / CAGE;
/// See the 64-bit definition.
#[cfg(not(target_pointer_width = "64"))]
const BASES: usize = (u32::MAX as usize / CAGE) + 1;

/// The live cages by base, an entry per [`CAGE`]-aligned base of the address space.
///
/// So an address inside a cage reaches its maps through the cage's own pointer.
static CAGES: [std::sync::atomic::AtomicPtr<u8>; BASES] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; BASES];

fn register(base: NonNull<u8>) {
    let entry = CAGES
        .get(base.as_ptr().addr() / CAGE)
        .expect("a cage inside the registry's reach");
    entry.store(base.as_ptr(), Ordering::Release);
}

fn unregister(base: NonNull<u8>) {
    CAGES[base.as_ptr().addr() / CAGE].store(std::ptr::null_mut(), Ordering::Release);
}

/// The base of the live cage `address` is in, or `None`.
#[inline]
fn cage_of(address: *const u8) -> Option<NonNull<u8>> {
    // Relaxed, a thread asks only about its own cages, which it registered itself.
    NonNull::new(CAGES.get(address.addr() / CAGE)?.load(Ordering::Relaxed))
}

/// The header of the live cage `address` is in, or `None`.
#[inline]
#[must_use]
pub(crate) fn header_of(address: *const u8) -> Option<*mut Header> {
    // SAFETY: the `add` lands on the header's fixed place inside the reservation of the cage
    // `cage_of` found, which is live.
    cage_of(address).map(|base| unsafe { base.as_ptr().add(HEADER).cast() })
}

/// Notes that the cell at `address` owns something outside the cage, told at its death.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn note_owner_if_caged(address: *const u8) {
    if let Some(base) = cage_of(address) {
        let handle = ((address.addr() - base.as_ptr().addr()) / GRANULE) as u32;
        // SAFETY: the owners map of the cage the cell is in, which covers every handle, reached
        // through the cage's own pointer.
        unsafe { set_raw(base.as_ptr().add(OWNERS).cast(), handle) };
    }
}

/// Sets bit `at` of the bitmap at `bits`.
///
/// # Safety
/// `bits` is a map of the cage, eight-byte aligned, as every map in the reservation is, that covers
/// `at`, and nothing else is reading or writing its word.
#[inline]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn set_raw(bits: *mut u64, at: u32) {
    // SAFETY: the caller's, `bits` is a map covering `at`.
    unsafe { *bits.add(at as usize / 64) |= 1 << (at % 64) };
}

// SAFETY: the reservation is owned by the cage alone and unmapped once, on drop. Handing the cage
// to another thread hands it the reservation.
unsafe impl Send for Cage {}

impl Cage {
    /// A cage, [`CAGE`] aligned bytes of address space, committed as handed out.
    ///
    /// # Panics
    /// Where the system refuses the reservation or the header's page. [`Cage::try_new`] does not
    /// panic.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses it ([`Engine::try_new`]).
    ///
    /// [`Engine::try_new`]: crate::Engine::try_new
    #[must_use]
    pub(crate) fn try_new() -> Option<Self> {
        let base = reserve()?;
        register(base);
        Some(Self {
            base,
            used: 0,
            committed: 0,
            blocks: Vec::new(),
            touched: Vec::new(),
            touched_blocks: Vec::new(),
            found: (Vec::new(), Vec::new()),
            listed: false,
            free: Vec::new(),
            unswept: false,
            discarded: Vec::new(),
            discarding: false,
            ahead: false,
            ahead_step: 0,
            touching: None,
            holding: false,
            free_first: false,
            idle: Vec::new(),
            recyclable: Vec::new(),
            current: u32::MAX,
            next_line: 0,
            allocated: 0,
            taken: (0, 0),
            charged: 0,
            live: 0,
            cells_in: Vec::new(),
            population: 0,
            lines_in: Vec::new(),
            sized: None,
            classes: false,
            strings: false,
            flushed: 0,
            larges: false,
            holes: Vec::new(),
            open: [u32::MAX; WINDOWS],
            open_mask: 0,
            stamps: std::sync::OnceLock::new(),
            requests: AtomicU32::new(0),
            refills: [0; WINDOWS],
            holes_from: Vec::new(),
            marking: base,
            #[cfg(feature = "diagnostics")]
            field_payload: crate::switches::env("ROCKJUMPER_GC_FIELD_PAYLOAD")
                .filter(|value| *value != "0")
                .map(|_| {
                    Box::new(super::field_payload::Audit::new(
                        super::field_payload::Kind::Other,
                    ))
                }),
        })
    }

    /// Says that generated code makes cells here, each sized by its first word.
    pub(crate) fn set_sized_by(&mut self, size: Sizing) {
        self.sized = Some(size);
    }

    /// Says that this cage makes cells in a window per size ([`window_of`]).
    pub(crate) fn set_classes(&mut self) {
        self.classes = true;
    }

    /// Says that this is the strings' cage, where the caller names the window.
    pub(crate) fn set_string_classes(&mut self) {
        self.strings = true;
    }

    /// The next major keeps the blocks a finished realm frees for the next program.
    pub(crate) fn hold_free_blocks(&mut self) {
        self.holding = true;
        self.free_first = true;
    }

    /// The window a cell of `granules` is made in here, not the strings' cage.
    #[inline]
    fn window_for(&self, granules: u32) -> usize {
        if self.classes { window_of(granules) } else { 0 }
    }

    /// How large every cell of a hole `window` bumped through is, or zero.
    fn stride(&self, window: usize) -> u32 {
        const _: () = assert!(
            window_of(rockjumper_jit::layout::WINDOW_CLASSES)
                == rockjumper_jit::layout::WINDOW_CLASSES as usize
                && (rockjumper_jit::layout::WINDOW_CLASSES == 0 || window_of(1) == 1),
            "compiled code relies on the contract's `WINDOW_CLASSES`"
        );
        if self.classes {
            rockjumper_jit::layout::window_granules(window as u32)
        } else if self.strings && window != 0 {
            // The one window of the strings past zero is the one size's.
            rockjumper_jit::layout::STRING_WINDOW_GRANULES
        } else {
            0
        }
    }

    /// The hole `window` allocates into is done with, remembered if anything was made.
    fn close_hole(&mut self, window: usize) {
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain_window(window);
        let start = self.open[window];
        if start == u32::MAX {
            return;
        }
        // SAFETY: the header, which only this thread touches.
        let cursor = unsafe { (*self.header()).windows[window].cursor };
        if cursor > start {
            let block = Self::block_at(start).expect("a hole is in a block");
            let before = std::mem::replace(
                &mut self.holes_from[block as usize],
                self.holes.len() as u32,
            );
            let stride = self.stride(window);
            self.holes.push(Hole {
                start,
                end: cursor,
                stride,
                before,
            });
        }
        self.open[window] = u32::MAX;
        self.open_mask &= !(1u128 << window);
    }

    /// Every window's hole is done with, as a sweep finds them.
    fn close_holes(&mut self) {
        while self.open_mask != 0 {
            self.close_hole(self.open_mask.trailing_zeros() as usize);
        }
    }

    /// How many windows have room, and on how many pages they stand (`engine::census`).
    pub(crate) fn fronts(&self) -> (u64, u64) {
        // SAFETY: the header, which only this thread touches.
        let header = unsafe { &*self.header() };
        // A handle counts granules of eight bytes, 2048 of them a page.
        let mut pages: Vec<u32> = header
            .windows
            .iter()
            .filter(|window| window.cursor < window.limit)
            .map(|window| window.cursor >> 11)
            .collect();
        let open = pages.len() as u64;
        pages.sort_unstable();
        pages.dedup();
        (open, pages.len() as u64)
    }

    /// The windows with an open hole, lowest first.
    fn open_windows(&self) -> impl Iterator<Item = usize> + use<> {
        let mut left = self.open_mask;
        std::iter::from_fn(move || {
            if left == 0 {
                return None;
            }
            let window = left.trailing_zeros() as usize;
            left &= left - 1;
            Some(window)
        })
    }

    /// The closed holes whose cells are found by walking them, not the noted spans.
    fn closed_holes(&self) -> impl Iterator<Item = Span> + '_ {
        self.holes
            .iter()
            .filter(|hole| hole.stride != NOTED)
            .map(|hole| (hole.start, hole.end, hole.stride))
    }

    /// The hole since the last sweep that `handle` falls in, `[start, end)`.
    fn hole_of(&self, handle: u32) -> Option<Span> {
        // SAFETY: the header, which only this thread touches.
        let header = unsafe { &*self.header() };
        for window in self.open_windows() {
            let (start, cursor) = (self.open[window], header.windows[window].cursor);
            if (start..cursor).contains(&handle) {
                return Some((start, cursor, self.stride(window)));
            }
        }
        self.closed_hole_of(handle).map(|at| {
            (
                self.holes[at].start,
                self.holes[at].end,
                self.holes[at].stride,
            )
        })
    }

    /// Where in [`Cage::holes`] the closed hole holding `handle` is.
    fn closed_hole_of(&self, handle: u32) -> Option<usize> {
        let block = Self::block_at(handle)?;
        let mut at = *self.holes_from.get(block as usize)?;
        while at != u32::MAX {
            let hole = self.holes[at as usize];
            if hole.stride != NOTED && (hole.start..hole.end).contains(&handle) {
                return Some(at as usize);
            }
            at = hole.before;
        }
        None
    }

    /// The cells of a hole from its start, each sized by its first word.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
    )]
    fn hole_cells(&self, (start, end, stride): Span) -> impl Iterator<Item = u32> + '_ {
        let size = self
            .sized
            .expect("a hole is remembered only where cells say their size");
        let mut at = start;
        std::iter::from_fn(move || {
            if at >= end {
                return None;
            }
            let here = at;
            // SAFETY: a cell of the hole, whose first word was written as it was made.
            let read = || size.of(unsafe { self.address(here).cast::<u64>().read() });
            debug_assert!(
                stride == 0 || read() == stride,
                "a cell of {} granules in a hole of {stride}",
                read()
            );
            at += if stride != 0 { stride } else { read() };
            Some(here)
        })
    }

    /// The cell of a hole covering `granule`, by walk or division.
    fn hole_covering(&self, hole: Span, granule: u32) -> Option<u32> {
        let (start, _, stride) = hole;
        if stride != 0 {
            return Some(granule - (granule - start) % stride);
        }
        self.hole_cells(hole).take_while(|&at| at <= granule).last()
    }

    /// Gives every cell of the holes these handles fall in its start bit.
    ///
    /// Each hole walked once and forgotten, before the collector checks the machine stack.
    pub(crate) fn note_holes_of(&mut self, handles: impl IntoIterator<Item = u32>) {
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain();
        // Each hole is noted at its first handle, the rest answered by their start bits.
        for handle in handles {
            if self.in_use(handle)
                && !self.bit(STARTS, handle)
                && !self.bit(MARKS, handle)
                && let Some(hole) = self.hole_of(handle)
            {
                self.note_hole(hole);
            }
        }
    }

    /// Gives every cell of the holes these handles fall in its start bit.
    pub(crate) fn note_holes_holding(&mut self, handles: impl IntoIterator<Item = u32>) {
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain();
        // Sorted and deduplicated first, since many candidates share holes.
        let mut wanted: Vec<Span> = handles
            .into_iter()
            .filter_map(|handle| self.hole_of(handle))
            .collect();
        wanted.sort_unstable();
        wanted.dedup();
        for hole in wanted {
            self.note_hole(hole);
        }
    }

    /// [`Cage::note_holes_of`] of one handle, with no list made.
    pub(crate) fn note_hole_of(&mut self, handle: u32) {
        if !self.in_use(handle) || self.bit(STARTS, handle) || self.bit(MARKS, handle) {
            return;
        }
        if let Some(hole) = self.hole_of(handle) {
            self.note_hole(hole);
        }
    }

    /// Gives every cell of one hole its start bit, and forgets the hole.
    fn note_hole(&mut self, hole: Span) {
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain();
        self.start_cells(hole, false);
        self.forget_hole(hole.0);
    }

    /// Gives every cell of a hole its start bit, and its mark where made `old`.
    ///
    /// A word at a time for one size ([`strided_starts`]). Answers how many.
    fn start_cells(&self, hole: Span, old: bool) -> usize {
        let start = |word: usize, bits: u64| {
            *self.word(STARTS, word) |= bits;
            if old {
                *self.word(MARKS, word) |= bits;
            }
        };
        if hole.2 != 0 {
            strided_starts(hole, start);
            // Counted only for a promotion, which is all that asks, a division a hole.
            return if old {
                hole.1.saturating_sub(hole.0).div_ceil(hole.2) as usize
            } else {
                0
            };
        }
        let mut cells = 0;
        let mut bits = (hole.0 / 64, 0u64);
        for cell in self.hole_cells(hole) {
            if cell / 64 != bits.0 {
                start(bits.0 as usize, bits.1);
                bits = (cell / 64, 0);
            }
            bits.1 |= 1 << (cell % 64);
            cells += 1;
        }
        start(bits.0 as usize, bits.1);
        cells
    }

    /// Forgets the hole at `start`, its cells now having start bits.
    ///
    /// Kept as a noted span ([`NOTED`]) for a promotion.
    fn forget_hole(&mut self, start: u32) {
        // SAFETY: the header, which only this thread touches.
        let cursor_of = |window: usize| unsafe { (*self.header()).windows[window].cursor };
        // Another window's empty hole may begin at the same granule, where its last one ended, and
        // forgetting that one instead would leave this hole walked by a size its cells may lose.
        if let Some(window) = self
            .open_windows()
            .find(|&window| self.open[window] == start && cursor_of(window) > start)
        {
            // A hole being allocated into, its cells from here on start where they are bumped.
            let cursor = cursor_of(window);
            self.open[window] = cursor;
            self.keep_noted(start, cursor);
        } else if let Some(at) = self.closed_hole_of(start) {
            // Left where it is, which keeps its block's holes where the index says.
            self.holes[at].stride = NOTED;
        }
    }

    /// Remembers the cells of `[start, end)` for a promotion, merged with the span before.
    fn keep_noted(&mut self, start: u32, end: u32) {
        let block = Self::block_at(start).expect("a hole is in a block") as usize;
        let last = self.holes_from[block];
        if let Some(hole) = self
            .holes
            .get_mut(last as usize)
            .filter(|hole| hole.stride == NOTED && hole.start < hole.end && hole.end == start)
        {
            hole.end = end;
            return;
        }
        self.holes_from[block] = self.holes.len() as u32;
        self.holes.push(Hole {
            start,
            end,
            stride: NOTED,
            before: last,
        });
    }

    /// Marks every cell beginning in `[start, end)`, answering how many.
    fn mark_starts(&self, start: u32, end: u32) -> usize {
        let mut cells = 0;
        for word in start / 64..=(end - 1) / 64 {
            let mut bits = *self.word(STARTS, word as usize);
            if word == start / 64 {
                bits &= !0 << (start % 64);
            }
            if word == end / 64 {
                bits &= (1 << (end % 64)) - 1;
            }
            *self.word(MARKS, word as usize) |= bits;
            cells += bits.count_ones() as usize;
        }
        cells
    }

    /// Makes every young cell old in place (`--flush-young`).
    pub(crate) fn promote(&mut self) -> usize {
        debug_assert!(
            !self.unswept,
            "the heap walked before a deferred sweep finished"
        );
        let mut cells = 0;
        for at in self.flushed as usize..self.holes.len() {
            let hole = self.holes[at];
            if hole.start < hole.end {
                cells += if hole.stride == NOTED {
                    self.mark_starts(hole.start, hole.end)
                } else {
                    self.start_cells((hole.start, hole.end, hole.stride), true)
                };
                // Left empty where it is, which keeps its block's holes where the index says.
                self.holes[at].end = hole.start;
            }
        }
        self.flushed = self.holes.len() as u32;
        for window in self.open_windows() {
            // SAFETY: the header, which only this thread touches.
            let cursor = unsafe { (*self.header()).windows[window].cursor };
            let span = (self.open[window], cursor, self.stride(window));
            if span.0 < span.1 {
                cells += self.start_cells(span, true);
                self.open[window] = cursor;
            }
        }
        // The large cells, where one was made since the last time, a walk of every block.
        for block in 0..if std::mem::take(&mut self.larges) {
            self.used
        } else {
            0
        } {
            let handle = Self::block_handle(block);
            if matches!(self.blocks[block as usize], Block::Large(_))
                && self.bit(STARTS, handle)
                && !self.bit(MARKS, handle)
            {
                *self.word(MARKS, handle as usize / 64) |= 1 << (handle % 64);
                cells += 1;
            }
        }
        cells
    }

    /// Where the cage begins.
    #[inline]
    #[must_use]
    pub(crate) fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    /// A cell's address.
    #[inline]
    #[must_use]
    pub(crate) fn address(&self, handle: u32) -> *mut u8 {
        // SAFETY: a handle names a granule of the reservation, which `alloc` never hands out past.
        unsafe { self.base.as_ptr().add(handle as usize * GRANULE) }
    }

    /// The allocator's hot state, which generated code reads and bumps at its address.
    #[inline]
    #[must_use]
    pub(crate) fn header(&self) -> *mut Header {
        // SAFETY: the header's fixed place in the reservation.
        unsafe { self.base.as_ptr().add(HEADER).cast() }
    }

    #[inline]
    fn map(&self, offset: usize) -> *mut u64 {
        // SAFETY: a map's fixed place in the reservation.
        unsafe { self.base.as_ptr().add(offset).cast() }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn bit(&self, map: usize, at: u32) -> bool {
        // SAFETY: every map covers every handle.
        unsafe { *self.map(map).add(at as usize / 64) & (1 << (at % 64)) != 0 }
    }

    #[inline]
    fn set(&self, map: usize, at: u32) {
        // SAFETY: as in `bit`. The cage is the maps' only writer on this thread.
        unsafe { set_raw(self.map(map), at) };
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn clear(&self, map: usize, at: u32) {
        // SAFETY: as in `set`.
        unsafe { *self.map(map).add(at as usize / 64) &= !(1 << (at % 64)) };
    }

    #[inline]
    #[expect(
        clippy::mut_from_ref,
        reason = "a word of a map in the reservation, which the cage alone writes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn word(&self, map: usize, word: usize) -> &mut u64 {
        // SAFETY: a word of the map. Nothing else holds a reference into it.
        unsafe { &mut *self.map(map).add(word) }
    }

    /// The dirty byte of `block` ([`DIRTY`]), set by the write barrier.
    #[inline]
    #[expect(
        clippy::mut_from_ref,
        reason = "a byte of the dirty map, which the cage alone writes on this thread"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn dirty(&self, block: u32) -> &mut u8 {
        // SAFETY: the dirty map covers every block of the cage, a byte each by a handle's block.
        unsafe {
            &mut *self.base.as_ptr().add(
                DIRTY
                    + (Self::block_handle(block) >> rockjumper_jit::layout::CAGE_BLOCK_SHIFT)
                        as usize,
            )
        }
    }

    #[inline]
    #[expect(
        clippy::mut_from_ref,
        reason = "a byte of the line map, which the cage alone writes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn line(&self, line: u32) -> &mut u8 {
        // SAFETY: the line map covers every line of the reservation.
        unsafe { &mut *self.base.as_ptr().add(LINES + line as usize) }
    }

    /// Stamps lines about to hold new cells, for a request under way ([`Fresh`]).
    #[inline]
    fn stamp(&self, lines: std::ops::Range<u32>) {
        if let Some(stamps) = self.stamps.get()
            && stamps.under_way.load(Ordering::Relaxed) > 0
        {
            // A hole's lines are one block's.
            let Some(block) = Self::block_at(lines.start * LINE_GRANULES) else {
                return;
            };
            let lines_of = stamps.lines_made(block);
            let first = Self::block_line(block);
            let now = self.requests.load(Ordering::Relaxed);
            for stamp in &lines_of[(lines.start - first) as usize..(lines.end - first) as usize] {
                stamp.store(now, Ordering::Relaxed);
            }
            std::sync::atomic::fence(Ordering::Release);
        }
    }

    /// What tells a cell made from now on from older ones ([`Fresh`]).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn fresh_since_now(&self) -> Fresh {
        let stamps = self
            .stamps
            .get_or_init(|| std::sync::Arc::new(Stamps::new()));
        stamps.under_way.fetch_add(1, Ordering::Relaxed);
        let seen = self.requests.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the header, which only this thread writes.
        let mut windows = Box::new(unsafe { (*self.header()).windows });
        // A window lowered for a sample makes cells up to its hole's end ([`Sampling`]).
        // SAFETY: as above.
        if let Some(sampling) = unsafe { (*self.header()).sampling.as_ref() } {
            for (window, &real) in windows.iter_mut().zip(&sampling.real) {
                if real != 0 {
                    window.limit = real;
                }
            }
        }
        Fresh {
            stamps: std::sync::Arc::clone(stamps),
            seen,
            windows,
        }
    }

    /// A block's first handle.
    #[inline]
    fn block_handle(block: u32) -> u32 {
        ((FIRST_BLOCK + block as usize * BLOCK) / GRANULE) as u32
    }

    /// The large cell `handle` lies inside, its first handle and granules.
    #[inline]
    pub(crate) fn large_cell_around(&self, handle: u32) -> Option<(u32, u32)> {
        let mut block = Self::block_at(handle)?;
        loop {
            match *self.blocks.get(block as usize)? {
                Block::Large(count) | Block::UnsweptLarge(count) => {
                    let start = Self::block_handle(block);
                    return (start != handle).then_some((start, count * BLOCK_GRANULES));
                }
                Block::LargeTail if block > 0 => block -= 1,
                _ => return None,
            }
        }
    }

    /// Whether a cycle's marking is under way ([`Cage::cycle_view`]).
    #[inline]
    #[must_use]
    pub(crate) fn is_cycling(&self) -> bool {
        self.cycling()
    }

    /// The block a handle falls in, past the maps.
    #[inline]
    fn block_at(handle: u32) -> Option<u32> {
        (handle as usize * GRANULE)
            .checked_sub(FIRST_BLOCK)
            .map(|offset| (offset / BLOCK) as u32)
    }

    /// A block's first line.
    #[inline]
    fn block_line(block: u32) -> u32 {
        Self::block_handle(block) / LINE_GRANULES
    }

    /// A cell of `granules` granules, its start noted, or `None` where the cage is full.
    ///
    /// The memory is whatever it last held, and the caller writes all of it.
    #[inline]
    pub(crate) fn alloc(&mut self, granules: u32) -> Option<u32> {
        // A size that wrapped to nothing would hand out a cell its header is written past.
        assert!(granules > 0, "a cell takes at least one granule");
        if granules as usize * GRANULE >= LARGE {
            return self.alloc_large(granules);
        }
        if let Some(handle) = self.try_bump(granules) {
            return Some(handle);
        }
        if !self.next_hole(granules) {
            return None;
        }
        self.try_bump(granules)
    }

    /// The same in window `window`, which [`Cage::alloc`] takes from the size.
    #[inline]
    pub(crate) fn alloc_in(&mut self, window: usize, granules: u32) -> Option<u32> {
        // A size that wrapped to nothing would hand out a cell its header is written past.
        assert!(granules > 0, "a cell takes at least one granule");
        if granules as usize * GRANULE >= LARGE {
            return self.alloc_large(granules);
        }
        if let Some(handle) = self.try_bump_in(window, granules) {
            return Some(handle);
        }
        if !self.next_hole_in(window, granules) {
            return None;
        }
        self.try_bump_in(window, granules)
    }

    /// The bump alone, `None` where the hole lacks room, for dispatch handlers.
    #[inline]
    pub(crate) fn try_bump(&mut self, granules: u32) -> Option<u32> {
        let window = self.window_for(granules);
        // SAFETY: the header, which only this thread touches.
        let window = unsafe { &mut (*self.header()).windows[window] };
        if window.limit - window.cursor < granules {
            return None;
        }
        let handle = window.cursor;
        window.cursor += granules;
        self.set(STARTS, handle);
        Some(handle)
    }

    /// The same in window `window`.
    #[inline]
    pub(crate) fn try_bump_in(&mut self, window: usize, granules: u32) -> Option<u32> {
        // SAFETY: the header, which only this thread touches.
        let window = unsafe { &mut (*self.header()).windows[window] };
        if window.limit - window.cursor < granules {
            return None;
        }
        let handle = window.cursor;
        window.cursor += granules;
        self.set(STARTS, handle);
        Some(handle)
    }

    /// Gives back the unused end of the cell just made.
    pub(crate) fn shrink_last(&mut self, handle: u32, granules: u32, keep: u32) {
        debug_assert!(
            keep <= granules,
            "a cell keeps no more granules than it has"
        );
        // A cell given back to below where a request found the cursor would be made again there and
        // read as made before ([`Fresh`]), only the big integers trim, and no build reads them.
        debug_assert!(
            self.stamps.get().is_none(),
            "a cage the builder's thread reads trims nothing"
        );
        let index = self.window_for(granules);
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain_window(index);
        // SAFETY: the header, which only this thread touches.
        let window = unsafe { &mut (*self.header()).windows[index] };
        if window.cursor == handle + granules {
            window.cursor = handle + keep;
            #[cfg(feature = "diagnostics")]
            if let Some(audit) = &mut self.field_payload {
                audit.cursors[index] = handle + keep;
            }
        }
    }

    /// Whether the hole a cell of `granules` is bumped through has room for it.
    #[inline]
    #[must_use]
    pub(crate) fn has_room_for(&self, granules: u32) -> bool {
        self.has_room_in(self.window_for(granules), granules)
    }

    /// The same of window `window`.
    #[inline]
    #[must_use]
    pub(crate) fn has_room_in(&self, window: usize, granules: u32) -> bool {
        // SAFETY: the header, which only this thread touches.
        let window = unsafe { &(*self.header()).windows[window] };
        window.limit - window.cursor >= granules
    }

    /// A spent hole that was a sample's stop ([`Sampling`]), the window's limit given back.
    ///
    /// `true` where the cell fits before it, sampled, the hole kept.
    #[cold]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn sample_stop(&mut self, window: usize, granules: u32) -> bool {
        let header = self.header();
        // SAFETY: the header, which only this thread touches, and the sampling it points at, which
        // only `stop_sampling` frees, on this thread.
        let (held, sampling) =
            unsafe { (&mut (*header).windows[window], &mut *(*header).sampling) };
        sampling.made(window, held.cursor);
        let real = std::mem::take(&mut sampling.real[window]);
        if real == 0 {
            return false;
        }
        held.limit = real;
        if real - held.cursor < granules {
            return false;
        }
        self.sample_at(window, granules);
        true
    }

    /// Lowers the window's limit to its next sample where that falls in its hole.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn sample_at(&mut self, window: usize, granules: u32) {
        let header = self.header();
        // SAFETY: as in `sample_stop`.
        let (held, sampling) =
            unsafe { (&mut (*header).windows[window], &mut *(*header).sampling) };
        if sampling.left[window] < u64::from(granules) {
            sampling.taken.push((held.cursor, granules));
            sampling.left[window] = sampling.interval();
            sampling.from[window] = held.cursor + granules;
            self.owe_sample();
        }
        let stop = u64::from(sampling.from[window]) + sampling.left[window];
        if stop < u64::from(held.limit) {
            sampling.real[window] = held.limit;
            held.limit = stop as u32;
        }
    }

    /// Counts a large cell against the next sample, one sample however far it spans.
    #[cold]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn sample_large(&mut self, handle: u32, granules: u32) {
        // SAFETY: as in `sample_stop`.
        let sampling = unsafe { &mut *(*self.header()).sampling };
        if sampling.large <= u64::from(granules) {
            sampling.taken.push((handle, granules));
            sampling.large = sampling.interval();
            self.owe_sample();
        } else {
            sampling.large -= u64::from(granules);
        }
    }

    /// Tells the engine of a sample at its next charge ([`Cage::owes`]).
    fn owe_sample(&mut self) {
        self.charged = self.charged.min(self.allocated.saturating_sub(1));
    }

    /// Samples the cells made here, one each `mean` bytes on average ([`Sampling`]).
    pub(crate) fn start_sampling(&mut self, mean: u64, seed: u64) {
        self.stop_sampling();
        let mut sampling = Box::new(Sampling {
            mean: (mean as f64 / GRANULE as f64).max(1.0),
            state: seed | 1,
            real: [0; WINDOWS],
            from: [0; WINDOWS],
            left: [0; WINDOWS],
            large: 0,
            taken: Vec::new(),
        });
        // SAFETY: the header, which only this thread touches.
        let header = unsafe { &mut *self.header() };
        sampling.large = sampling.interval();
        for window in 0..WINDOWS {
            sampling.left[window] = sampling.interval();
            let held = &mut header.windows[window];
            sampling.from[window] = held.cursor;
            let stop = u64::from(held.cursor) + sampling.left[window];
            if stop < u64::from(held.limit) {
                sampling.real[window] = held.limit;
                held.limit = stop as u32;
            }
        }
        header.sampling = Box::into_raw(sampling);
    }

    /// Stops sampling, every window's limit its hole's again.
    pub(crate) fn stop_sampling(&mut self) {
        // SAFETY: the header, which only this thread touches.
        let header = unsafe { &mut *self.header() };
        let sampling = std::mem::replace(&mut header.sampling, std::ptr::null_mut());
        if sampling.is_null() {
            return;
        }
        // SAFETY: made by `Box::into_raw` in `start_sampling`, and taken out of the header above.
        let sampling = unsafe { Box::from_raw(sampling) };
        for (window, &real) in sampling.real.iter().enumerate() {
            if real != 0 {
                header.windows[window].limit = real;
            }
        }
    }

    /// The cells sampled since the last call, handle and granules, handed over.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn take_samples(&mut self) -> Vec<(u32, u32)> {
        // SAFETY: as in `sample_stop`.
        unsafe { (*self.header()).sampling.as_mut() }
            .map_or_else(Vec::new, |sampling| std::mem::take(&mut sampling.taken))
    }

    /// Whether a sampled cell waits for the engine to take it.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn sample_owed(&self) -> bool {
        // SAFETY: as in `sample_stop`.
        unsafe { (*self.header()).sampling.as_ref() }
            .is_some_and(|sampling| !sampling.taken.is_empty())
    }

    /// The next hole with room for `granules`, its window's cursor at its start.
    ///
    /// `false` where the cage has no room left.
    pub(crate) fn next_hole(&mut self, granules: u32) -> bool {
        self.next_hole_in(self.window_for(granules), granules)
    }

    /// The same for window `window`.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn next_hole_in(&mut self, window: usize, granules: u32) -> bool {
        // SAFETY: the header, which only this thread touches.
        let sampling = unsafe { !(*self.header()).sampling.is_null() };
        if sampling && self.sample_stop(window, granules) {
            return true;
        }
        self.close_hole(window);
        let found = self.find_hole(window, granules);
        if found && sampling {
            // SAFETY: as above. The sampling is freed only by `stop_sampling`, on this thread.
            unsafe {
                let header = self.header();
                (*(*header).sampling).from[window] = (*header).windows[window].cursor;
            }
            self.sample_at(window, granules);
        }
        if found && self.sized.is_some() {
            // SAFETY: the header, which only this thread touches.
            self.open[window] = unsafe { (*self.header()).windows[window].cursor };
            self.open_mask |= 1u128 << window;
        }
        #[cfg(feature = "diagnostics")]
        {
            let cursor = if found {
                // SAFETY: a newly opened hole, before any caller has allocated into it.
                unsafe { (*self.header()).windows[window].cursor }
            } else {
                u32::MAX
            };
            if let Some(audit) = &mut self.field_payload {
                audit.cursors[window] = cursor;
            }
        }
        found
    }

    fn find_hole(&mut self, window: usize, granules: u32) -> bool {
        loop {
            if self.current != u32::MAX && self.hole_in_current(window, granules) {
                return true;
            }
            if self.current != u32::MAX && self.blocks[self.current as usize] == Block::Current {
                self.blocks[self.current as usize] = Block::Recyclable;
            }
            // Once a realm went, a free block before the holes between the cells the realms left, so
            // what the next program makes lies together. One already given back to the system comes
            // after them, each of its pages a fault.
            let resident = self.free_first
                && self
                    .free
                    .last()
                    .is_some_and(|&block| !self.discarded[block as usize]);
            let free = if resident { self.fresh_block() } else { None };
            let Some(block) = free
                .or_else(|| self.recyclable.pop())
                .or_else(|| self.fresh_block())
            else {
                return false;
            };
            self.blocks[block as usize] = Block::Current;
            self.touch(block);
            self.current = block;
            self.next_line = 0;
        }
    }

    /// The next run of free lines in the current block with room for `granules`.
    ///
    /// The line bytes are read eight at a time, and windows' holes double from [`CHUNK_FIRST`]
    /// lines.
    fn hole_in_current(&mut self, window: usize, granules: u32) -> bool {
        let first = Self::block_line(self.current);
        let needs = granules.div_ceil(LINE_GRANULES);
        while self.next_line < BLOCK_LINES {
            let Some(start) = self.first_line(first, self.next_line, false) else {
                self.next_line = BLOCK_LINES;
                break;
            };
            let end = self.first_line(first, start, true).unwrap_or(BLOCK_LINES);
            if end - start < HOLE_LINES_LEAST {
                self.next_line = end;
                continue;
            }
            // Every line a live cell touches is marked (`mark` marks them all), so a hole is
            // exactly its free lines.
            let chunk = (CHUNK_FIRST << self.refills[window].min(CHUNK_DOUBLINGS)).max(needs);
            let take = end.min(start + chunk);
            // The rest of the run, if any, is the next to ask's.
            self.next_line = take;
            let (cursor, limit) = (
                (first + start) * LINE_GRANULES,
                (first + take) * LINE_GRANULES,
            );
            if limit - cursor >= granules {
                // SAFETY: the header, which only this thread touches.
                let held = unsafe { &mut (*self.header()).windows[window] };
                held.cursor = cursor;
                held.limit = limit;
                self.stamp(first + start..first + take);
                self.refills[window] = self.refills[window].saturating_add(1);
                self.allocated += u64::from(limit - cursor);
                self.taken = (self.taken.0 + 1, self.taken.1 + u64::from(limit - cursor));
                return true;
            }
        }
        false
    }

    /// The first line from `from` on that a live cell touches, or that none does.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a block's line bytes begin on a multiple of 256 from the map's eight-aligned start"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn first_line(&self, block_line: u32, from: u32, live: bool) -> Option<u32> {
        const LOW: u64 = 0x7f7f_7f7f_7f7f_7f7f;
        const _: () = assert!(
            cfg!(target_endian = "little"),
            "a word's first byte is its lowest"
        );
        // SAFETY: the line map's place in the reservation, which covers every block. Nothing writes
        // line bytes while the program allocates, a marking between its turns writes its own.
        let words = unsafe {
            self.base
                .as_ptr()
                .add(LINES + block_line as usize)
                .cast::<u64>()
                .cast_const()
        };
        let mut skip = from % 8;
        for word in from / 8..BLOCK_LINES / 8 {
            // SAFETY: as above, eight of the block's line bytes.
            let bytes = unsafe { words.add(word as usize).read() };
            let touched = (((bytes & LOW) + LOW) | bytes) & !LOW;
            let wanted = if live { touched } else { !touched & !LOW } & (u64::MAX << (skip * 8));
            if wanted != 0 {
                return Some(word * 8 + wanted.trailing_zeros() / 8);
            }
            skip = 0;
        }
        None
    }

    /// A block with nothing in it, swept free or new from the reservation.
    fn fresh_block(&mut self) -> Option<u32> {
        if let Some(block) = self.free.pop() {
            self.taken(block);
            return Some(block);
        }
        if self.used >= BLOCKS {
            return None;
        }
        let block = self.used;
        self.grow(1).then_some(block)
    }

    /// A free block handed out again, its memory taken back first where discarded.
    fn taken(&mut self, block: u32) {
        self.idle[block as usize] = 0;
        if std::mem::take(&mut self.discarded[block as usize]) {
            // Its advice given before anything is written in it again.
            if std::mem::take(&mut self.discarding) {
                unmapper::wait();
            }
            // SAFETY: a whole block of the cage, committed, given back by `discard_free` and not
            // written since, it was free.
            unsafe {
                rockjumper_jit::memory::reuse(self.address(Self::block_handle(block)), BLOCK);
            };
        }
    }

    /// Gives the free blocks' memory back to the system, all but `keep`, answering the bytes.
    ///
    /// The blocks stay committed and the cage's.
    pub(crate) fn discard_free(&mut self, keep: usize) -> usize {
        self.discard_free_idle(keep, 0, false)
    }

    /// [`Cage::discard_free`] of blocks free for `idle` majors in a row.
    fn discard_free_idle(&mut self, keep: usize, idle: u8, behind: bool) -> usize {
        let mut given = Vec::new();
        // The free list is the highest block first, the allocator taking from its end.
        let candidates = self.free.len().saturating_sub(keep);
        let given_back = |cage: &Self, block: u32| {
            cage.discarded[block as usize] || cage.idle[block as usize] < idle
        };
        let mut gone = 0;
        let mut at = 0;
        while at < candidates {
            let high = self.free[at];
            if given_back(self, high) {
                at += 1;
                continue;
            }
            // A run going down, of blocks not given back yet.
            let mut low = high;
            at += 1;
            while at < candidates && self.free[at] + 1 == low && !given_back(self, self.free[at]) {
                low = self.free[at];
                at += 1;
            }
            let bytes = (high - low + 1) as usize * BLOCK;
            let at = self.address(Self::block_handle(low));
            if behind {
                given.push((at.expose_provenance(), bytes));
            } else {
                // SAFETY: whole blocks of the cage, committed and free, nothing reads what they
                // hold, and `taken` asks for them back before anything is written there.
                unsafe { rockjumper_jit::memory::discard(at, bytes) };
            }
            for block in low..=high {
                self.discarded[block as usize] = true;
            }
            gone += bytes;
        }
        if !given.is_empty() {
            self.discarding = true;
            unmapper::give(given);
        }
        gone
    }

    /// Notes a block allocated in since the last sweep, for the next minor's.
    #[inline]
    fn touch(&mut self, block: u32) {
        if !std::mem::replace(&mut self.touched[block as usize], true) {
            self.touched_blocks.push(block);
        }
    }

    /// Hands out `count` more blocks, committed first, `false` where the system refuses.
    fn grow(&mut self, count: u32) -> bool {
        if !self.commit_to(self.used + count) {
            return false;
        }
        let from = self.used;
        self.used += count;
        self.touched_blocks.extend(from..self.used);
        self.touch_ahead();
        self.blocks.resize(self.used as usize, Block::Free);
        self.discarded.resize(self.used as usize, false);
        self.idle.resize(self.used as usize, 0);
        self.touched.resize(self.used as usize, true);
        self.cells_in.resize(self.used as usize, 0);
        self.lines_in.resize(self.used as usize, 0);
        self.holes_from.resize(self.used as usize, u32::MAX);
        true
    }

    /// Whether fresh blocks are touched ahead of the allocator (`host::Config::touch_ahead`).
    pub(crate) fn set_touch_ahead(&mut self, on: bool) {
        self.ahead = on;
    }

    /// Makes the blocks after the current step memory on another thread first.
    ///
    /// So the program does not take the page faults. Nothing for a cage within its first step.
    fn touch_ahead(&mut self) {
        let step = self.used / AHEAD;
        if step <= self.ahead_step {
            return;
        }
        // The blocks handed over last begin here, and are touched before anything writes them.
        if let Some(ticket) = self.touching.take() {
            unmapper::touched(ticket);
        }
        if !self.ahead {
            return;
        }
        self.ahead_step = step;
        let (from, to) = ((step + 1) * AHEAD, (step + 2) * AHEAD);
        if to > BLOCKS || !self.commit_to(to) {
            return;
        }
        // Exposed, since the toucher takes the address back as a pointer.
        let at = self
            .base
            .as_ptr()
            .wrapping_add(FIRST_BLOCK + from as usize * BLOCK);
        self.touching = unmapper::touch(at.expose_provenance(), AHEAD as usize * BLOCK);
    }

    /// Commits up to `blocks` blocks and their maps, a [`COMMIT_STEP`] at a time.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn commit_to(&mut self, blocks: u32) -> bool {
        if blocks <= self.committed {
            return true;
        }
        let to = blocks.next_multiple_of(COMMIT_STEP).min(BLOCKS);
        let (from, end) = (
            FIRST_BLOCK + self.committed as usize * BLOCK,
            FIRST_BLOCK + to as usize * BLOCK,
        );
        let base = self.base.as_ptr();
        // SAFETY: every range is inside the reservation, the blocks below `BLOCKS`, and the part of
        // each map that covers them, a bit a granule, a byte a line, at the map's fixed place.
        let committed = unsafe {
            use rockjumper_jit::memory::commit;
            commit(base.add(from), end - from)
                && [MARKS, STARTS, OWNERS, WRITTEN, CYCLE_MARKS]
                    .into_iter()
                    .all(|map| commit(base.add(map + from / 64), (end - from) / 64))
                && [LINES, CYCLE_LINES]
                    .into_iter()
                    .all(|map| commit(base.add(map + from / LINE), (end - from) / LINE))
                && commit(base.add(DIRTY + from / BLOCK), (end - from) / BLOCK)
        };
        if committed {
            self.committed = to;
        }
        committed
    }

    /// Whether `handle` falls in a handed-out block, the only committed part.
    ///
    /// A subtraction and one comparison, since every sweep asks it of the string tables.
    #[inline]
    fn in_use(&self, handle: u32) -> bool {
        handle.wrapping_sub(FIRST_HANDLE) < self.used * BLOCK_HANDLES
    }

    /// A cell of whole blocks, from the free list or past the end.
    ///
    /// Never inlined, so small cells pay no prologue.
    #[inline(never)]
    fn alloc_large(&mut self, granules: u32) -> Option<u32> {
        let count = granules.div_ceil(BLOCK_GRANULES);
        let block = match self.take_free_run(count) {
            Some(block) => block,
            None if self.used + count > BLOCKS => return None,
            None => {
                let block = self.used;
                if !self.grow(count) {
                    return None;
                }
                block
            }
        };
        self.blocks[block as usize] = Block::Large(count);
        self.larges = true;
        self.stamp(Self::block_line(block)..Self::block_line(block) + 1);
        for tail in block + 1..block + count {
            self.blocks[tail as usize] = Block::LargeTail;
        }
        // New to the next minor sweep, which counts a large cell's lines only where it is.
        for part in block..block + count {
            self.touch(part);
        }
        let handle = Self::block_handle(block);
        self.allocated += u64::from(granules);
        #[cfg(feature = "diagnostics")]
        if let Some(audit) = &mut self.field_payload {
            match audit.kind {
                super::field_payload::Kind::Runs => audit.issued.large_run(granules),
                super::field_payload::Kind::Objects => {
                    audit.issued.unclassified(u64::from(granules) * 8);
                }
                super::field_payload::Kind::Other => {
                    audit.issued.cell_bytes += u64::from(granules) * 8;
                }
            }
        }
        self.set(STARTS, handle);
        // SAFETY: the header, which only this thread touches.
        if unsafe { !(*self.header()).sampling.is_null() } {
            self.sample_large(handle, granules);
        }
        Some(handle)
    }

    /// `count` free blocks in a row, taken off the high-to-low sorted free list.
    fn take_free_run(&mut self, count: u32) -> Option<u32> {
        let count = count as usize;
        let mut run = 0;
        for at in (0..self.free.len()).rev() {
            let follows = self
                .free
                .get(at + 1)
                .is_some_and(|&below| self.free[at] == below + 1);
            run = if follows { run + 1 } else { 1 };
            if run == count {
                let first = self.free[at + count - 1];
                self.free.drain(at..at + count);
                for block in first..first + count as u32 {
                    self.taken(block);
                }
                return Some(first);
            }
        }
        None
    }

    /// The word of the marks holding `handle`'s bit, read and written atomically.
    ///
    /// The marking runs on several threads.
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the maps begin eight-aligned past the cage's aligned base"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn mark_word(&self, handle: u32) -> &AtomicU64 {
        // SAFETY: the marks cover every handle, their words are eight-aligned and live as long as
        // the reservation, and while marking runs every access to them is atomic.
        unsafe {
            AtomicU64::from_ptr(
                self.marking
                    .as_ptr()
                    .add(MARKS)
                    .cast::<u64>()
                    .add(handle as usize / 64),
            )
        }
    }

    /// A word of the marks the marking writes ([`Cage::marking`]), a cycle's own while one runs.
    #[inline]
    #[expect(
        clippy::mut_from_ref,
        reason = "a word of a map in the reservation, which the cage alone writes"
    )]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the maps begin eight-aligned past the cage's aligned base"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn marked_word(&self, word: usize) -> &mut u64 {
        // SAFETY: a word of the marks the marking reaches. Nothing else holds a reference into it.
        unsafe { &mut *self.marking.as_ptr().add(MARKS).cast::<u64>().add(word) }
    }

    /// Whether a major collection is marking between the program's turns, into maps of its own.
    #[inline]
    fn cycling(&self) -> bool {
        self.marking != self.base
    }

    /// Whether a cell was old when the cycle under way began, or outside one, marked.
    ///
    /// What the write barrier asks too.
    #[inline]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn is_old(&self, handle: u32) -> bool {
        // SAFETY: the marks cover every handle. A cycle's marking writes its own, and the marks
        // here are written only in a pause.
        unsafe { AtomicU64::from_ptr(self.map(MARKS).add(handle as usize / 64)) }
            .load(Ordering::Relaxed)
            & (1 << (handle % 64))
            != 0
    }

    /// Marks a live cell and its lines, from any marking thread.
    ///
    /// Answers whether it was marked already, so exactly one thread walks it.
    #[inline]
    pub(crate) fn mark(&self, handle: u32, granules: u32) -> bool {
        // SAFETY: the marking's maps cover every handle.
        unsafe { mark_at(self.marking.as_ptr(), handle, granules) }
    }

    /// [`Cage::mark`] of a cell whose mark [`Cage::is_marked`] just found clear, read once.
    ///
    /// Answers whether another thread marked it meanwhile.
    #[inline]
    pub(crate) fn mark_clear(&self, handle: u32, granules: u32) -> bool {
        let bit = 1 << (handle % 64);
        if self.mark_word(handle).fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            return true;
        }
        // SAFETY: the marking's maps cover every handle.
        unsafe { mark_cell_lines(self.marking.as_ptr(), handle, granules) };
        false
    }

    /// [`Cage::mark`] of a cell whose size `granules` reads only where its mark is clear.
    ///
    /// The mark's word is found once, for the test and the claim alike.
    #[inline(always)]
    pub(crate) fn mark_sized(&self, handle: u32, granules: impl FnOnce() -> u32) -> bool {
        let (word, bit) = (self.mark_word(handle), 1 << (handle % 64));
        if word.load(Ordering::Relaxed) & bit != 0 {
            return true;
        }
        let granules = granules();
        if word.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            return true;
        }
        // SAFETY: the marking's maps cover every handle.
        unsafe { mark_cell_lines(self.marking.as_ptr(), handle, granules) };
        false
    }

    /// The cage as a concurrent marking sees it for the cycle under way.
    #[must_use]
    pub(crate) fn cycle_view(&self) -> CycleView {
        debug_assert!(self.cycling(), "a view of a cycle's maps outside one");
        CycleView {
            base: self.base,
            limit: Self::block_handle(self.used),
        }
    }

    /// Whether a cell is marked.
    #[inline]
    #[must_use]
    pub(crate) fn is_marked(&self, handle: u32) -> bool {
        self.mark_word(handle).load(Ordering::Relaxed) & (1 << (handle % 64)) != 0
    }

    /// Whether a cell begins at this handle and has not been found dead.
    ///
    /// A marked cell is one, every mark is at a cell's start, and a cell generated code made since
    /// the last sweep is found by walking the hole it was made in.
    #[inline]
    #[must_use]
    pub(crate) fn is_cell(&self, handle: u32) -> bool {
        if !self.in_use(handle) {
            return false;
        }
        // In a block a deferred sweep has still to sweep, the start bits name the dead too.
        if self.unswept && self.is_unswept(handle) {
            return self.bit(MARKS, handle);
        }
        self.bit(STARTS, handle) || self.bit(MARKS, handle) || self.found_in_hole(handle)
    }

    /// Whether `handle` lies in a block a deferred sweep has still to sweep ([`Block::Unswept`]).
    #[cold]
    fn is_unswept(&self, handle: u32) -> bool {
        Self::block_at(handle).is_some_and(|block| {
            matches!(
                self.blocks[block as usize],
                Block::Unswept | Block::UnsweptLarge(_)
            )
        })
    }

    /// A cell generated code made since the last sweep, found by walking its hole.
    ///
    /// Each cell walked gets its start bit, so the next question walks from there.
    #[cold]
    fn found_in_hole(&self, handle: u32) -> bool {
        let Some((start, end, stride)) = self.hole_of(handle) else {
            return false;
        };
        let from = self.start_below(handle, start).unwrap_or(start);
        for at in self.hole_cells((from, end, stride)) {
            if at > handle {
                break;
            }
            self.set(STARTS, at);
            if at == handle {
                return true;
            }
        }
        false
    }

    /// The nearest cell start below `handle` and not below `floor`, by its start bit.
    fn start_below(&self, handle: u32, floor: u32) -> Option<u32> {
        let mut word = handle / 64;
        let mut bits = *self.word(STARTS, word as usize) & ((1u64 << (handle % 64)) - 1);
        while bits == 0 {
            if word <= floor / 64 {
                return None;
            }
            word -= 1;
            bits = *self.word(STARTS, word as usize);
        }
        Some(word * 64 + 63 - bits.leading_zeros()).filter(|&at| at >= floor)
    }

    /// Forgets one cell's mark, so that tracing it happens again.
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the maps are written through the cage's own pointer. `&mut` is what says the write is the cage's alone"
    )]
    pub(crate) fn unmark(&mut self, handle: u32) {
        *self.marked_word(handle as usize / 64) &= !(1 << (handle % 64));
    }

    /// Notes a cell as owning something outside the cage.
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the maps are written through the cage's own pointer. `&mut` is what says the write is the cage's alone"
    )]
    pub(crate) fn own(&mut self, handle: u32) {
        self.set(OWNERS, handle);
    }

    /// How many lines the marking has marked so far, counted a word at a time.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn marked_lines(&self) -> usize {
        let (first, last) = (
            Self::block_line(0) as usize,
            Self::block_line(self.used) as usize,
        );
        #[expect(
            clippy::cast_ptr_alignment,
            reason = "a block's line bytes begin on a multiple of 256 from the map's eight-aligned start"
        )]
        // SAFETY: the line map's words for the used blocks, which are committed. A block's lines
        // begin on a multiple of 256 from the map's eight-aligned start. No marking thread writes
        // while this reads, it is read between two drains of the worklist.
        let words = unsafe { self.marking.as_ptr().add(LINES + first).cast::<u64>() };
        // SAFETY: as above, `(last - first) / 8` words of them.
        (0..(last - first) / 8)
            .map(|word| unsafe { words.add(word).read() }.count_ones() as usize)
            .sum()
    }

    /// The cells that own something outside the cage ([`Cage::own`]), in handle order.
    #[must_use]
    pub(crate) fn owners(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for word in self.used_words() {
            let mut held = *self.word(OWNERS, word);
            while held != 0 {
                out.push(word as u32 * 64 + held.trailing_zeros());
                held &= held - 1;
            }
        }
        out
    }

    /// Words of a map the used blocks cover.
    fn used_words(&self) -> std::ops::Range<usize> {
        Self::block_handle(0) as usize / 64..Self::block_handle(self.used) as usize / 64
    }

    /// The map words over blocks that hold cells, skipping the free ones.
    fn cell_words(&self) -> impl Iterator<Item = usize> + use<> {
        // Only the blocks the barrier marked dirty since the last look.
        let blocks: Vec<u32> = (0..self.used)
            .filter(|&block| {
                let dirty = std::mem::take(self.dirty(block)) != 0;
                dirty
                    && matches!(
                        self.blocks[block as usize],
                        Block::Recyclable | Block::Current | Block::Large(_)
                    )
            })
            .collect();
        blocks.into_iter().flat_map(|block| {
            let first = Self::block_handle(block) as usize / 64;
            first..first + WORDS_PER_BLOCK
        })
    }

    /// The written map's words over dirty blocks that hold cells, in its lines where a bit is set.
    ///
    /// The other words are zero, which every caller passes over. Most of a dirty block's words
    /// are, and a line read at once costs an eighth of its words read one by one.
    fn written_words(&self) -> std::vec::IntoIter<usize> {
        let mut words = Vec::new();
        // A block's words are whole lines, so every eighth word begins one.
        for line in self.cell_words().step_by(LINE_WORDS) {
            let any =
                (line..line + LINE_WORDS).fold(0, |any, word| any | *self.word(WRITTEN, word));
            if any != 0 {
                words.extend(line..line + LINE_WORDS);
            }
        }
        words.into_iter()
    }

    /// The mark bits as they are, for a verifier after a minor collection.
    #[must_use]
    pub(crate) fn marks_snapshot(&self) -> Vec<u64> {
        self.used_words()
            .map(|word| *self.word(MARKS, word))
            .collect()
    }

    /// Whether `handle` was marked in `snapshot` ([`Cage::marks_snapshot`]).
    #[must_use]
    pub(crate) fn was_marked(snapshot: &[u64], handle: u32) -> bool {
        let at = (handle as usize / 64).wrapping_sub(Self::block_handle(0) as usize / 64);
        snapshot
            .get(at)
            .is_some_and(|word| word >> (handle % 64) & 1 != 0)
    }

    /// Everything a marking writes, for a heap verifier to remark and restore.
    ///
    /// [`Cage::restore_marks`].
    #[must_use]
    pub(crate) fn snapshot_marks(&self) -> MarkSnapshot {
        let words = self.used_words();
        MarkSnapshot {
            marks: words.clone().map(|word| *self.word(MARKS, word)).collect(),
            written: words.map(|word| *self.word(WRITTEN, word)).collect(),
            lines: (Self::block_line(0)..Self::block_line(self.used))
                .map(|line| *self.line(line))
                .collect(),
        }
    }

    /// Puts back what [`Cage::snapshot_marks`] took.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "writes the maps, which are reached through the base"
    )]
    pub(crate) fn restore_marks(&mut self, snapshot: &MarkSnapshot) {
        for (word, (&marks, &written)) in self
            .used_words()
            .zip(snapshot.marks.iter().zip(&snapshot.written))
        {
            *self.word(MARKS, word) = marks;
            *self.word(WRITTEN, word) = written;
        }
        // The written bits put back may be in any block.
        for block in 0..self.used {
            *self.dirty(block) = 1;
        }
        for (line, &byte) in (Self::block_line(0)..Self::block_line(self.used)).zip(&snapshot.lines)
        {
            *self.line(line) = byte;
        }
    }

    /// Keeps the marks as they are in `all`, and in `settled` those of them `all` held before.
    ///
    /// So what two markings in a row left marked, which a major in part takes as alive
    /// ([`Cage::settle_marks`]). A line is settled where both marked it. Answers how many cells
    /// are marked and how many of them are settled.
    ///
    /// Of one block in `every` alone where that is more than one, those kept side by side, which
    /// is enough to say what share is settled and is no map [`Cage::settle_marks`] could take.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn keep_marks_twice(
        &self,
        all: &mut KeptMarks,
        settled: &mut KeptMarks,
        every: u32,
    ) -> [usize; 2] {
        let blocks = (self.used as usize).div_ceil(every as usize);
        let was = all.held.len();
        let (mut cells, mut still) = (0, 0);
        for kept in [&mut *all, &mut *settled] {
            kept.marks.resize(blocks * WORDS_PER_BLOCK, 0);
            kept.lines.resize(blocks * BLOCK_LINES as usize, 0);
            kept.held.resize(blocks, false);
        }
        for block in (0..self.used).step_by(every as usize) {
            let at = (block / every) as usize;
            let free = matches!(self.blocks[block as usize], Block::Free);
            let before = at < was && all.held[at];
            all.held[at] = !free;
            settled.held[at] = !free;
            if free {
                continue;
            }
            let words = at * WORDS_PER_BLOCK..(at + 1) * WORDS_PER_BLOCK;
            let lines = at * BLOCK_LINES as usize..(at + 1) * BLOCK_LINES as usize;
            // SAFETY: a used block's words of the marks and bytes of the lines, inside the
            // reservation and read by this thread alone.
            let (marks, marked) = unsafe {
                (
                    std::slice::from_raw_parts(
                        self.map(MARKS)
                            .add(Self::block_handle(block) as usize / 64)
                            .cast_const(),
                        WORDS_PER_BLOCK,
                    ),
                    std::slice::from_raw_parts(
                        self.base
                            .as_ptr()
                            .add(LINES + Self::block_line(block) as usize)
                            .cast_const(),
                        BLOCK_LINES as usize,
                    ),
                )
            };
            // A block allocated into and holding nothing marked, as most of the young room is.
            if marks.iter().all(|&word| word == 0) {
                all.held[at] = false;
                settled.held[at] = false;
                continue;
            }
            if before {
                for ((kept, held), &now) in settled.marks[words.clone()]
                    .iter_mut()
                    .zip(&all.marks[words.clone()])
                    .zip(marks)
                {
                    *kept = held & now;
                    still += kept.count_ones() as usize;
                }
                for ((kept, &held), &now) in settled.lines[lines.clone()]
                    .iter_mut()
                    .zip(&all.lines[lines.clone()])
                    .zip(marked)
                {
                    *kept = if held == 0 { 0 } else { now };
                }
            } else {
                settled.marks[words.clone()].fill(0);
                settled.lines[lines.clone()].fill(0);
            }
            cells += marks
                .iter()
                .map(|word| word.count_ones() as usize)
                .sum::<usize>();
            all.marks[words].copy_from_slice(marks);
            all.lines[lines].copy_from_slice(marked);
        }
        [cells, still]
    }

    /// Puts back the marks and line marks `kept` holds, with nothing written and no cell made
    /// since marked, for a major that marks only what came after.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn settle_marks(&mut self, kept: &KeptMarks) {
        debug_assert!(
            !self.unswept,
            "the heap walked before a deferred sweep finished"
        );
        for block in 0..self.used {
            if matches!(self.blocks[block as usize], Block::Free) {
                continue;
            }
            let first = Self::block_handle(block) as usize / 64;
            let (words, bytes) = (
                block as usize * WORDS_PER_BLOCK,
                (block * BLOCK_LINES) as usize,
            );
            // SAFETY: a used block's words of the marks and bytes of the lines, inside the
            // reservation. What `kept` holds for the block is as long, where it holds it.
            unsafe {
                let marks = self.map(MARKS).add(first);
                let lines = self
                    .base
                    .as_ptr()
                    .add(LINES + Self::block_line(block) as usize);
                if kept.held.get(block as usize).copied().unwrap_or(false) {
                    std::ptr::copy_nonoverlapping(
                        kept.marks.as_ptr().add(words),
                        marks,
                        WORDS_PER_BLOCK,
                    );
                    std::ptr::copy_nonoverlapping(
                        kept.lines.as_ptr().add(bytes),
                        lines,
                        BLOCK_LINES as usize,
                    );
                } else {
                    // A block taken since, in which nothing was marked then.
                    marks.write_bytes(0, WORDS_PER_BLOCK);
                    lines.write_bytes(0, BLOCK_LINES as usize);
                }
            }
            if *self.dirty(block) != 0 {
                *self.dirty(block) = 0;
                for word in first..first + WORDS_PER_BLOCK {
                    *self.word(WRITTEN, word) = 0;
                }
            }
        }
    }

    /// Whether `handle` was marked when `kept` was taken.
    #[must_use]
    pub(crate) fn was_kept(kept: &KeptMarks, handle: u32) -> bool {
        Self::block_at(handle)
            .is_some_and(|block| kept.held.get(block as usize).copied().unwrap_or(false))
            && Self::was_marked(&kept.marks, handle)
    }

    /// The cells marked now but not in `snapshot`, in handle order.
    #[must_use]
    pub(crate) fn marked_since(&self, snapshot: &MarkSnapshot) -> Vec<u32> {
        let mut out = Vec::new();
        for (at, word) in self.used_words().enumerate() {
            let mut new = *self.word(MARKS, word) & !snapshot.marks.get(at).copied().unwrap_or(0);
            while new != 0 {
                out.push(word as u32 * 64 + new.trailing_zeros());
                new &= new - 1;
            }
        }
        out
    }

    /// Begins a major that marks between the program's turns (`engine::cycle`).
    ///
    /// Its marks go into the cycle's own maps, the old ones kept for the barrier.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn begin_cycle(&mut self) {
        debug_assert!(
            !self.unswept,
            "the heap walked before a deferred sweep finished"
        );
        // SAFETY: inside the reservation, which the cycle's maps are part of. The header is this
        // thread's.
        unsafe {
            self.marking = NonNull::new_unchecked(self.base.as_ptr().add(CYCLE));
            (*self.header()).cycling = 1;
        }
    }

    /// Says whether a major in part will count on the written bits ([`Header::keeping`]).
    ///
    /// Such a major takes an old cell marked by the two before as alive and does not walk it. A
    /// value it was written since is only reached where that write left the cell written.
    pub(crate) fn set_keeping(&mut self, keeping: bool) {
        // SAFETY: the header, which only this thread touches.
        unsafe { (*self.header()).keeping = u32::from(keeping) };
    }

    /// Ends the cycle's marking in a pause, its marks made the cage's.
    ///
    /// Every written bit and dirty byte is cleared as [`Cage::clear_marks`] clears them.
    pub(crate) fn end_cycle(&mut self) {
        self.marking = self.base;
        // SAFETY: the header, which only this thread touches.
        unsafe { (*self.header()).cycling = 0 };
        let mut blocks = Vec::with_capacity(self.used as usize);
        for block in 0..self.used {
            *self.dirty(block) = 0;
            if !matches!(self.blocks[block as usize], Block::Free) {
                blocks.push(block);
            }
        }
        // On every core, since each used block's maps are copied and cleared.
        let maps = Sweeper(self.base);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = |_: usize| {
            while let Some(chunk) = blocks.get(next.fetch_add(ENDED_TOGETHER, Ordering::Relaxed)..)
            {
                for &block in &chunk[..chunk.len().min(ENDED_TOGETHER)] {
                    // SAFETY: a used block of this cage, taken by this thread alone. The cage's own
                    // thread is in `work` too, and touches no block's maps but the ones it takes.
                    unsafe { maps.end_cycle_block(block) };
                }
            }
        };
        let wanted = if blocks.len() < ENDED_ALONE {
            0
        } else {
            (blocks.len() / ENDED_TOGETHER).min(super::helper_threads::threads())
        };
        super::helper_threads::helpers().run(wanted, &work, || work(0));
    }

    /// Gives a cycle up (`engine::cycle`), its maps zero and the cage's marks as they were.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn abandon_cycle(&mut self) {
        if !self.cycling() {
            return;
        }
        self.marking = self.base;
        // SAFETY: the header, which only this thread touches.
        unsafe { (*self.header()).cycling = 0 };
        for block in 0..self.used {
            if matches!(self.blocks[block as usize], Block::Free) {
                continue;
            }
            let (words, lines) = (
                Self::block_handle(block) as usize / 64,
                Self::block_line(block) as usize,
            );
            // SAFETY: as in `end_cycle`.
            unsafe {
                self.map(CYCLE_MARKS)
                    .add(words)
                    .write_bytes(0, WORDS_PER_BLOCK);
                self.base
                    .as_ptr()
                    .add(CYCLE_LINES + lines)
                    .write_bytes(0, BLOCK_LINES as usize);
            }
        }
    }

    /// Clears every mark, line mark and written bit for a major collection.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "writes the maps, which are reached through the base"
    )]
    pub(crate) fn clear_marks(&mut self) {
        debug_assert!(
            !self.unswept,
            "the heap walked before a deferred sweep finished"
        );
        for block in 0..self.used {
            *self.dirty(block) = 0;
        }
        // Only the maps over used blocks, since free blocks have nothing set.
        for block in 0..self.used {
            let first = Self::block_handle(block) as usize / 64;
            if matches!(self.blocks[block as usize], Block::Free) {
                debug_assert!(
                    (first..first + WORDS_PER_BLOCK)
                        .all(|word| *self.word(MARKS, word) == 0 && *self.word(WRITTEN, word) == 0)
                        && (Self::block_line(block)..Self::block_line(block + 1))
                            .all(|line| *self.line(line) == 0),
                    "free block {block} holds a mark, a written bit or a line"
                );
                continue;
            }
            for word in first..first + WORDS_PER_BLOCK {
                *self.word(MARKS, word) = 0;
                *self.word(WRITTEN, word) = 0;
            }
            for line in Self::block_line(block)..Self::block_line(block + 1) {
                *self.line(line) = 0;
            }
        }
    }

    /// Remembers one marked old cell as written, for Rust's write funnel.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn remember(&mut self, handle: u32) {
        if self.bit(MARKS, handle) {
            self.set(WRITTEN, handle);
            // SAFETY: the dirty map covers every handle's block.
            unsafe {
                *self
                    .base
                    .as_ptr()
                    .add(DIRTY + (handle >> rockjumper_jit::layout::CAGE_BLOCK_SHIFT) as usize) = 1;
            };
        }
    }

    /// The old cells written since the last collection, for a minor to trace again.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "writes the maps, which are reached through the base"
    )]
    pub(crate) fn dirty_cells(&mut self) -> Vec<u32> {
        debug_assert!(
            !self.unswept,
            "the heap walked before a deferred sweep finished"
        );
        let mut out = Vec::new();
        for word in self.written_words() {
            // Read, and written back only where something was written, nearly every word is zero,
            // and a store of zero to each would dirty the whole map at every collection.
            let written = *self.word(WRITTEN, word);
            if written == 0 {
                continue;
            }
            *self.word(WRITTEN, word) = 0;
            let mut left = written & *self.word(STARTS, word) & *self.word(MARKS, word);
            while left != 0 {
                out.push(word as u32 * 64 + left.trailing_zeros());
                left &= left - 1;
            }
        }
        out
    }

    /// The marked cells written since last asked, for a cycle's marking (`engine::cycle`).
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "the maps are written through the cage's own pointer. `&mut` is what says the write is the cage's alone"
    )]
    pub(crate) fn take_marked_written(&mut self) -> Vec<u32> {
        let mut out = Vec::new();
        for word in self.written_words() {
            let written = *self.word(WRITTEN, word);
            if written == 0 {
                continue;
            }
            *self.word(WRITTEN, word) = 0;
            let mut left = written & *self.marked_word(word);
            while left != 0 {
                out.push(word as u32 * 64 + left.trailing_zeros());
                left &= left - 1;
            }
        }
        out
    }

    /// How many cells the cycle marked that were not old, for `--trace-gc`.
    #[must_use]
    pub(crate) fn young_marked(&self) -> usize {
        debug_assert!(
            self.cycling(),
            "a cycle's marks are told from the cage's own only in one"
        );
        (0..self.used)
            .filter(|&block| self.touched[block as usize])
            .flat_map(|block| {
                let first = Self::block_handle(block) as usize / 64;
                first..first + WORDS_PER_BLOCK
            })
            .map(|word| (*self.marked_word(word) & !*self.word(MARKS, word)).count_ones() as usize)
            .sum()
    }

    /// The cell an address inside the cage falls in, where `granules` answers a cell's size.
    #[must_use]
    pub(crate) fn covering(&self, address: usize, granules: impl Fn(u32) -> u32) -> Option<u32> {
        let base = self.base.as_ptr() as usize;
        let (from, to) = (
            base + FIRST_BLOCK,
            base + FIRST_BLOCK + self.used as usize * BLOCK,
        );
        if !(from..to).contains(&address) {
            return None;
        }
        let granule = ((address - base) / GRANULE) as u32;
        // A cell generated code made since the last sweep, found by walking its hole.
        if let Some(hole) = self.hole_of(granule) {
            let start = self.hole_covering(hole, granule)?;
            return (start + granules(start) > granule).then_some(start);
        }
        let start = if self.bit(STARTS, granule) {
            granule
        } else {
            self.start_before(granule)?
        };
        (start + granules(start) > granule).then_some(start)
    }

    /// The last cell start before `handle` within its block.
    fn start_before(&self, handle: u32) -> Option<u32> {
        let block_start = handle - (handle - Self::block_handle(0)) % BLOCK_GRANULES;
        if handle == block_start {
            return None;
        }
        let last = handle - 1;
        let mut word = last as usize / 64;
        let mut bits = *self.word(STARTS, word) & (u64::MAX >> (63 - last % 64));
        loop {
            if bits != 0 {
                let at = word as u32 * 64 + 63 - bits.leading_zeros();
                return (at >= block_start).then_some(at);
            }
            if word as u32 * 64 <= block_start {
                return None;
            }
            word -= 1;
            bits = *self.word(STARTS, word);
        }
    }

    /// Frees what the marking did not reach, a block at a time.
    ///
    /// `dead` hears of each dead owner. The three sweep halves on this thread alone.
    #[cfg(test)]
    pub(crate) fn sweep(&mut self, minor: bool, dead: impl FnMut(u32)) -> Swept {
        let mut plan = self.plan_sweep(minor);
        plan.sweep_alone(self.sweeper());
        self.finish_sweep(minor, &plan, dead)
    }

    /// A sweep's first part, the blocks whose maps must be read, the allocator reset.
    ///
    /// Every small-cell block for a major, only touched ones for a minor.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn plan_sweep(&mut self, minor: bool) -> SweepPlan {
        #[cfg(feature = "diagnostics")]
        self.field_payload_drain();
        debug_assert!(
            !self.cycling(),
            "a sweep in a cycle: its marks are not the cage's yet"
        );
        debug_assert!(
            !self.unswept,
            "a sweep planned before the deferred one finished"
        );
        // Every cell of the holes that lives is marked by now, and the sweep gives it its start.
        self.close_holes();
        for hole in &self.holes {
            if let Some(block) = Self::block_at(hole.start) {
                self.holes_from[block as usize] = u32::MAX;
            }
        }
        self.holes.clear();
        self.flushed = 0;
        // SAFETY: the header, which only this thread touches, and the sampling it points at.
        unsafe {
            let header = &mut *self.header();
            // What each window made counts against its next sample. The holes are no more.
            if let Some(sampling) = header.sampling.as_mut() {
                for (window, held) in header.windows.iter().enumerate() {
                    sampling.made(window, held.cursor);
                }
                sampling.real = [0; WINDOWS];
                sampling.from = [0; WINDOWS];
            }
            header.windows = [Window::default(); WINDOWS];
        }
        #[cfg(feature = "diagnostics")]
        if let Some(audit) = &mut self.field_payload {
            audit.cursors.fill(u32::MAX);
        }
        self.current = u32::MAX;
        let sweepable = |cage: &Self, block: u32| {
            matches!(
                cage.blocks[block as usize],
                Block::Recyclable | Block::Current
            )
        };
        // A minor sweeps the blocks allocated in since the last sweep alone, lowest first, where
        // they are few of all. Where they are most, the walk of every block costs no more.
        self.listed = minor && self.touched_blocks.len() * 4 <= self.used as usize;
        let blocks: Vec<u32> = if self.listed {
            self.touched_blocks.sort_unstable();
            self.touched_blocks.dedup();
            self.touched_blocks
                .iter()
                .copied()
                .filter(|&block| self.touched[block as usize] && sweepable(self, block))
                .collect()
        } else {
            (0..self.used)
                .filter(|&block| sweepable(self, block) && (!minor || self.touched[block as usize]))
                .collect()
        };
        let swept = vec![BlockSwept::default(); blocks.len()];
        SweepPlan { blocks, swept }
    }

    /// The maps, for sweeping the blocks of a plan on other threads.
    #[must_use]
    pub(crate) fn sweeper(&self) -> Sweeper {
        Sweeper(self.base)
    }

    /// Plans a major sweep and leaves it for later (`Engine::finish_deferred_sweep`).
    ///
    /// The allocator takes only free blocks until [`Cage::finish_sweep`].
    pub(crate) fn defer_sweep(&mut self) {
        debug_assert!(!self.unswept, "a sweep deferred twice");
        // The holes the last sweep found are in blocks the plan holds. Its finish walks the same
        // blocks the plan does, and says so where they differ.
        self.recyclable.clear();
        for state in &mut self.blocks[..self.used as usize] {
            *state = match *state {
                Block::Recyclable | Block::Current => Block::Unswept,
                Block::Large(count) => Block::UnsweptLarge(count),
                other => other,
            };
        }
        self.unswept = true;
    }

    /// A sweep's last part, on the cage's thread once every planned block is swept.
    ///
    /// Counts updated, dead owners told, large cells swept and free blocks listed.
    pub(crate) fn finish_sweep(
        &mut self,
        minor: bool,
        plan: &SweepPlan,
        mut dead: impl FnMut(u32),
    ) -> Swept {
        // The blocks nothing was allocated in since keep what they hold, and the lists of them.
        if std::mem::take(&mut self.listed) {
            debug_assert!(minor && !self.unswept, "only a minor's plan is listed");
            return self.finish_minor_sweep(plan, dead);
        }
        let mut swept = Swept::default();
        self.free.clear();
        self.recyclable.clear();
        let mut planned = plan.blocks.iter().zip(&plan.swept);
        let mut block = 0;
        let deferred = std::mem::take(&mut self.unswept);
        debug_assert!(!deferred || !minor, "only a major sweep is deferred");
        while block < self.used {
            match self.blocks[block as usize] {
                Block::LargeTail => {
                    block += 1;
                    continue;
                }
                // What the program made since a deferred sweep was planned is not this sweep's, its
                // cells carry no mark, and the next minor sweep looks at them.
                Block::Large(count) if deferred => {
                    block += count;
                    continue;
                }
                Block::Recyclable | Block::Current if deferred => {
                    block += 1;
                    continue;
                }
                Block::Large(count) | Block::UnsweptLarge(count) => {
                    self.blocks[block as usize] = Block::Large(count);
                    self.finish_large(minor, block, count, &mut swept, &mut dead);
                    block += count;
                    continue;
                }
                // A free block holds nothing to find, in a major sweep as in a minor one.
                Block::Free => {
                    self.free.push(block);
                    self.touched[block as usize] = false;
                    block += 1;
                    continue;
                }
                Block::Recyclable | Block::Current | Block::Unswept => {}
            }
            if minor && !self.touched[block as usize] {
                self.blocks[block as usize] = Block::Recyclable;
                if u32::from(self.lines_in[block as usize]) < BLOCK_LINES {
                    self.recyclable.push(block);
                }
                block += 1;
                continue;
            }
            let (&at, found) = planned.next().expect("a block the plan looked at");
            debug_assert_eq!(at, block, "the plan and the finish walk the same blocks");
            self.touched[block as usize] = false;
            swept.dead += u32::from(found.dead);
            if found.owners {
                self.tell_dead_owners(block, &mut dead);
            }
            self.population =
                self.population - u64::from(self.cells_in[block as usize]) + u64::from(found.cells);
            self.cells_in[block as usize] = found.cells;
            let free_lines = BLOCK_LINES - self.note_lines(block, u32::from(found.lines));
            swept.free_lines += free_lines;
            if free_lines == BLOCK_LINES {
                self.blocks[block as usize] = Block::Free;
                self.free.push(block);
                swept.free_blocks += 1;
            } else {
                self.blocks[block as usize] = Block::Recyclable;
                if free_lines > 0 {
                    self.recyclable.push(block);
                }
            }
            block += 1;
        }
        debug_assert_eq!(planned.len(), 0, "every planned block finished");
        // Which blocks stood free through another major, for [`FREE_IDLE_MAJORS`], not through one
        // the host asked for as a realm went ([`Cage::hold_free_blocks`]).
        if !minor && !std::mem::take(&mut self.holding) {
            for (block, idle) in self.idle.iter_mut().enumerate() {
                *idle = if matches!(self.blocks[block], Block::Free) {
                    idle.saturating_add(1)
                } else {
                    0
                };
            }
        }
        // Lowest first, so that the heap fills from its bottom, the walk listed them highest last.
        self.free.reverse();
        self.recyclable.reverse();
        self.allocated = 0;
        self.charged = 0;
        // After a major, free blocks beyond what is in use give their memory back.
        if !minor {
            let in_use = (self.used as usize).saturating_sub(self.free.len());
            self.discard_free_idle(in_use.max(FREE_KEPT), FREE_IDLE_MAJORS, true);
        }
        // A minor's walk leaves no block touched, a major's what was made while it was deferred.
        if minor {
            self.touched_blocks.clear();
        } else {
            let touched = &self.touched;
            self.touched_blocks = (0..self.used)
                .filter(|&block| touched[block as usize])
                .collect();
        }
        swept
    }

    /// [`Cage::finish_sweep`] of a minor, over the blocks allocated in since the last sweep.
    ///
    /// The others hold old cells or none, so each is free, recyclable or full as it was, and in
    /// the lists as it was. Those swept go into the lists in their places, highest first.
    fn finish_minor_sweep(&mut self, plan: &SweepPlan, mut dead: impl FnMut(u32)) -> Swept {
        let mut swept = Swept::default();
        let mut touched = std::mem::take(&mut self.touched_blocks);
        let mut planned = plan.blocks.iter().zip(&plan.swept);
        let (mut free, mut recyclable) = std::mem::take(&mut self.found);
        free.clear();
        recyclable.clear();
        for &block in &touched {
            let at = block as usize;
            if !self.touched[at] {
                continue;
            }
            match self.blocks[at] {
                Block::LargeTail => continue,
                Block::Large(count) | Block::UnsweptLarge(count) => {
                    self.blocks[at] = Block::Large(count);
                    let listed = self.free.len();
                    self.finish_large(true, block, count, &mut swept, &mut dead);
                    free.extend(self.free.drain(listed..));
                    continue;
                }
                // Taken off the list or new, and nothing was made in it.
                Block::Free => {
                    self.touched[at] = false;
                    free.push(block);
                    continue;
                }
                Block::Recyclable | Block::Current | Block::Unswept => {}
            }
            let (&at_plan, found) = planned.next().expect("a block the plan looked at");
            debug_assert_eq!(
                at_plan, block,
                "the plan and the finish walk the same blocks"
            );
            self.touched[at] = false;
            swept.dead += u32::from(found.dead);
            if found.owners {
                self.tell_dead_owners(block, &mut dead);
            }
            self.population =
                self.population - u64::from(self.cells_in[at]) + u64::from(found.cells);
            self.cells_in[at] = found.cells;
            let free_lines = BLOCK_LINES - self.note_lines(block, u32::from(found.lines));
            swept.free_lines += free_lines;
            if free_lines == BLOCK_LINES {
                self.blocks[at] = Block::Free;
                free.push(block);
                swept.free_blocks += 1;
            } else {
                self.blocks[at] = Block::Recyclable;
                if free_lines > 0 {
                    recyclable.push(block);
                }
            }
        }
        debug_assert_eq!(planned.len(), 0, "every planned block finished");
        let still = &self.touched;
        touched.retain(|&block| still[block as usize]);
        self.touched_blocks = touched;
        merge_highest_first(&mut self.free, &mut free);
        merge_highest_first(&mut self.recyclable, &mut recyclable);
        self.found = (free, recyclable);
        self.allocated = 0;
        self.charged = 0;
        if crate::switches::verify_heap() {
            let (free, recyclable) = self.walked_lists();
            assert_eq!(self.free, free, "a minor's free list is the walk's");
            assert_eq!(
                self.recyclable, recyclable,
                "a minor's recyclable list is the walk's"
            );
        }
        swept
    }

    /// The free and the recyclable blocks, highest first, as a walk of every block lists them.
    fn walked_lists(&self) -> (Vec<u32>, Vec<u32>) {
        let free = (0..self.used)
            .rev()
            .filter(|&block| matches!(self.blocks[block as usize], Block::Free))
            .collect();
        let recyclable = (0..self.used)
            .rev()
            .filter(|&block| {
                matches!(self.blocks[block as usize], Block::Recyclable)
                    && u32::from(self.lines_in[block as usize]) < BLOCK_LINES
            })
            .collect();
        (free, recyclable)
    }

    /// A large cell's part of a sweep, its blocks given back whole where it died.
    fn finish_large(
        &mut self,
        minor: bool,
        block: u32,
        count: u32,
        swept: &mut Swept,
        dead: &mut impl FnMut(u32),
    ) {
        let handle = Self::block_handle(block);
        let alive = u16::from(self.bit(MARKS, handle));
        self.population =
            self.population - u64::from(self.cells_in[block as usize]) + u64::from(alive);
        self.cells_in[block as usize] = alive;
        // Its lines, counted again only where it is new or the marks were cleared.
        if !minor || self.touched[block as usize] {
            for part in block..block + count {
                self.count_lines(part);
                self.touched[part as usize] = false;
            }
        }
        if alive == 0 {
            if self.bit(STARTS, handle) {
                if self.bit(OWNERS, handle) {
                    dead(handle);
                    self.clear(OWNERS, handle);
                }
                swept.dead += 1;
                self.clear(STARTS, handle);
            }
            for freed in block..block + count {
                self.blocks[freed as usize] = Block::Free;
                self.free.push(freed);
                swept.free_blocks += 1;
            }
        }
    }

    /// Tells of a swept block's dead owners and lets them go.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "it writes the owner map, which `word` reaches through a shared reference"
    )]
    fn tell_dead_owners(&mut self, block: u32, dead: &mut impl FnMut(u32)) {
        let first = Self::block_handle(block) as usize / 64;
        for word in first..first + WORDS_PER_BLOCK {
            let starts = *self.word(STARTS, word);
            let owners = self.word(OWNERS, word);
            let mut told = *owners & !starts;
            *owners &= starts;
            while told != 0 {
                dead((word * 64) as u32 + told.trailing_zeros());
                told &= told - 1;
            }
        }
    }

    /// Notes a block's live lines as a sweep counted them, answering the count.
    fn note_lines(&mut self, block: u32, lines: u32) -> u32 {
        let before = u64::from(self.lines_in[block as usize]);
        self.live = self.live - before * u64::from(LINE_GRANULES)
            + u64::from(lines) * u64::from(LINE_GRANULES);
        self.lines_in[block as usize] = lines as u16;
        lines
    }

    /// Counts a block's live lines again ([`Cage::lines_in`]), answering the count.
    fn count_lines(&mut self, block: u32) -> u32 {
        // SAFETY: the maps of this cage's, read on its own thread.
        let lines = unsafe { self.sweeper().live_lines(block) };
        self.note_lines(block, lines)
    }

    /// Every cell that is there, generated code's unstarted ones last.
    pub(crate) fn cells(&self) -> impl Iterator<Item = u32> + '_ {
        self.cells_of::<false>()
    }

    /// The cells that are not old, for a host giving heap ids between collections.
    pub(crate) fn young_cells(&self) -> impl Iterator<Item = u32> + '_ {
        self.cells_of::<true>()
    }

    /// [`Cage::cells`], or only those whose start is not marked.
    fn cells_of<const YOUNG: bool>(&self) -> impl Iterator<Item = u32> + '_ {
        // SAFETY: the header, which only this thread touches.
        let header = unsafe { &*self.header() };
        let open = self.open_windows().map(|window| {
            (
                self.open[window],
                header.windows[window].cursor,
                self.stride(window),
            )
        });
        let pending = self
            .closed_holes()
            .chain(open)
            .flat_map(move |hole| self.hole_cells(hole))
            .filter(move |&cell| !self.bit(STARTS, cell));
        self.used_words()
            .flat_map(move |word| {
                let mut left = *self.word(STARTS, word)
                    & if YOUNG {
                        !*self.word(MARKS, word)
                    } else {
                        u64::MAX
                    };
                // A block a deferred sweep has still to sweep holds its marked cells and no young
                // one.
                if self.unswept && self.is_unswept(word as u32 * 64) {
                    left &= *self.word(MARKS, word);
                }
                std::iter::from_fn(move || {
                    if left == 0 {
                        return None;
                    }
                    let bit = left.trailing_zeros();
                    left &= left - 1;
                    Some(word as u32 * 64 + bit)
                })
            })
            .chain(pending)
    }

    /// Blocks handed out at some time.
    #[must_use]
    pub(crate) fn used_blocks(&self) -> u32 {
        self.used
    }

    /// Where the cage's blocks are, in bytes, handed out, free and kept, for the trace.
    #[must_use]
    pub(crate) fn block_report(&self) -> [usize; 3] {
        let resident = self.discarded.iter().filter(|&&gone| !gone).count();
        [
            self.used as usize * BLOCK,
            self.free.len() * BLOCK,
            resident * BLOCK,
        ]
    }

    /// Bytes the cage holds, live lines and what was allocated since.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        (self.live + self.allocated) as usize * GRANULE
    }

    /// Bytes in the lines live at the last sweep, what a major is paced against.
    #[must_use]
    pub(crate) fn live_bytes(&self) -> usize {
        self.live as usize * GRANULE
    }

    /// Bytes the cage has committed, less discarded free blocks.
    #[must_use]
    pub(crate) fn held_bytes(&self) -> usize {
        let given_back = self
            .discarded
            .iter()
            .take(self.committed as usize)
            .filter(|&&gone| gone)
            .count();
        (self.committed as usize).saturating_sub(given_back) * BLOCK
    }

    /// How many holes windows took over the cage's life, and how many granules they held.
    #[must_use]
    pub(crate) fn holes_taken(&self) -> (u64, u64) {
        self.taken
    }

    /// Granules allocated since the last sweep, every hole taken, whole.
    #[must_use]
    pub(crate) fn allocated(&self) -> u64 {
        self.allocated
    }

    /// The granules taken since the engine was last charged, charged now.
    #[inline]
    pub(crate) fn charge(&mut self) -> u64 {
        let owed = self.allocated - self.charged;
        self.charged = self.allocated;
        owed
    }

    /// Whether a hole has been taken since the engine was last charged.
    #[inline]
    #[must_use]
    pub(crate) fn owes(&self) -> bool {
        self.allocated != self.charged
    }

    /// Owes a granule it has not taken, so the next cell is charged at once.
    ///
    /// How a side-effect-free evaluation hears of each cell it makes (`crate::effects`).
    pub(crate) fn rearm(&mut self) {
        if self.allocated > 0 {
            self.charged = self.allocated - 1;
        }
    }

    /// The cells there are, as the last sweep counted them.
    #[must_use]
    pub(crate) fn population(&self) -> u64 {
        self.population
    }
}

impl Default for Cage {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "diagnostics")]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "cage cells and their first words are eight-byte aligned"
)]
impl Cage {
    #[cfg(test)]
    pub(crate) fn field_payload_native_pending_cells(&self) -> usize {
        self.cells()
            .filter(|&handle| !self.bit(STARTS, handle))
            .count()
    }

    pub(crate) fn set_field_payload_kind(&mut self, kind: super::field_payload::Kind) {
        if let Some(audit) = &mut self.field_payload {
            assert_eq!(
                audit.issued.cell_bytes, 0,
                "declare kind before allocating fields"
            );
            audit.kind = kind;
        }
    }

    /// Drains at the hole walks' construction boundaries, never inside generated code.
    fn field_payload_drain(&mut self) {
        if self.field_payload.is_some() {
            for window in 0..WINDOWS {
                self.field_payload_drain_window(window);
            }
        }
    }

    /// A call only where the audit is on.
    #[inline]
    fn field_payload_drain_window(&mut self, window: usize) {
        if self.field_payload.is_some() {
            self.drain_audited_window(window);
        }
    }

    #[cold]
    #[inline(never)]
    fn drain_audited_window(&mut self, window: usize) {
        use super::field_payload::Kind;
        let Some(mut audit) = self.field_payload.take() else {
            return;
        };
        let begin = audit.cursors[window];
        if begin != u32::MAX {
            // SAFETY: the current hole's numeric cursor, owned by this thread.
            let end = unsafe { (*self.header()).windows[window].cursor };
            if end < begin {
                // A cursor behind its last drain issued nothing.
            } else if audit.kind == Kind::Other {
                audit.issued.cell_bytes += u64::from(end - begin) * 8;
            } else if audit.kind == Kind::Objects && self.classes && window > 0 {
                use rockjumper_jit::layout as contract;
                let granules = contract::window_granules(window as u32);
                let head = if window as u32 >= contract::COMPACT_WINDOWS {
                    contract::COMPACT_HEAD_GRANULES
                } else {
                    contract::OBJECT_HEAD_GRANULES
                };
                if granules >= head && (end - begin).is_multiple_of(granules) {
                    audit
                        .issued
                        .object(granules, head, u64::from((end - begin) / granules));
                } else {
                    audit.issued.unclassified(u64::from(end - begin) * 8);
                }
            } else {
                let mut at = begin;
                while at < end {
                    // SAFETY: a granule in the issued interval, after a complete allocation
                    // transaction. Only the header is read, not uninitialized capacity slots.
                    let head = unsafe { self.address(at).cast::<u64>().read() };
                    let granules = match audit.kind {
                        Kind::Objects => super::object::Object::SIZING.of(head),
                        Kind::Runs => 1u32
                            .checked_add((head as u32).max((head >> 32) as u32))
                            .unwrap_or(0),
                        Kind::Other => unreachable!(),
                    };
                    if granules == 0
                        || granules > end - at
                        || (self.classes
                            && window > 0
                            && granules != rockjumper_jit::layout::window_granules(window as u32))
                    {
                        audit.issued.unclassified(u64::from(end - at) * 8);
                        break;
                    }
                    match audit.kind {
                        Kind::Objects => audit.issued.object(granules, record_head(head), 1),
                        Kind::Runs => audit.issued.run(granules, head),
                        Kind::Other => unreachable!(),
                    }
                    at += granules;
                }
            }
            audit.cursors[window] = end;
        }
        self.field_payload = Some(audit);
    }

    /// The cells this cage has issued, counted since the audit began.
    pub(crate) fn field_payload(&mut self) -> Option<super::field_payload::FieldPayload> {
        self.field_payload.as_ref()?;
        self.field_payload_drain();
        self.field_payload.as_ref().map(|audit| audit.issued)
    }
}

impl Drop for Cage {
    fn drop(&mut self) {
        self.stop_sampling();
        // No advice left to give into a reservation given back.
        if self.discarding {
            unmapper::wait();
        }
        if let Some(ticket) = self.touching {
            unmapper::touched(ticket);
        }
        unregister(self.base);
        // SAFETY: the reservation `new` made, given back once.
        unsafe { release(self.base) };
    }
}

/// Reserves [`CAGE`] aligned bytes of address space, committing only the header.
///
/// `None` where the system refuses, which [`Engine::try_new`] answers a host with.
///
/// [`Engine::try_new`]: crate::Engine::try_new
fn reserve() -> Option<NonNull<u8>> {
    if crate::switches::refuse_cage() {
        return None;
    }
    let base = rockjumper_jit::memory::reserve_aligned(CAGE, CAGE)?;
    // SAFETY: the first bytes of the reservation just made, the header's, before the first map.
    let header = unsafe { rockjumper_jit::memory::commit(base.as_ptr(), MARKS) };
    if !header {
        // SAFETY: the reservation just made, given back once, with nothing pointing into it.
        unsafe { release(base) };
        return None;
    }
    Some(base)
}

/// Gives a reservation back.
///
/// # Safety
/// `base` is a reservation [`reserve`] made, given back once, with nothing left pointing into it.
unsafe fn release(base: NonNull<u8>) {
    // SAFETY: the caller's.
    unsafe { rockjumper_jit::memory::release(base, CAGE) };
}

/// Merges `new`, any order, into `list`, which is highest first.
fn merge_highest_first(list: &mut Vec<u32>, new: &mut [u32]) {
    if new.is_empty() {
        return;
    }
    new.sort_unstable_by(|a, b| b.cmp(a));
    let mut old = list.len();
    let mut added = new.len();
    list.resize(old + added, 0);
    // From the end, the lowest of either first.
    while added > 0 {
        let taken = if old > 0 && list[old - 1] < new[added - 1] {
            old -= 1;
            list[old]
        } else {
            added -= 1;
            new[added]
        };
        list[old + added] = taken;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "a cell takes at least one granule")]
    fn a_cell_of_no_granules_is_refused() {
        let mut cage = Cage::new();
        let _ = cage.alloc(0);
    }

    #[test]
    fn the_start_pattern_of_a_hole_is_its_cells_starts() {
        for stride in (1..=70).chain([96, 128, 200]) {
            for start in [0, 1, 5, 63, 64, 65, 100, 127, 191] {
                for length in [1, 2, 7, 63, 64, 65, 130, 513] {
                    let end = start + length;
                    let mut wanted = std::collections::BTreeMap::new();
                    for cell in (start..end).step_by(stride as usize) {
                        *wanted.entry((cell / 64) as usize).or_insert(0u64) |= 1 << (cell % 64);
                    }
                    let mut found = std::collections::BTreeMap::new();
                    strided_starts((start, end, stride), |word, bits| {
                        assert!(found.insert(word, bits).is_none(), "word {word} twice");
                    });
                    assert_eq!(
                        found, wanted,
                        "a hole of {start}..{end}, a cell every {stride}"
                    );
                }
            }
        }
        strided_starts((7, 7, 3), |_, _| panic!("an empty hole has no cell"));
    }

    #[cfg(feature = "diagnostics")]
    fn payload_cage(
        kind: super::super::field_payload::Kind,
        sizing: Sizing,
        classes: bool,
    ) -> Cage {
        let mut cage = Cage::new();
        cage.set_sized_by(sizing);
        if classes {
            cage.set_classes();
        }
        cage.field_payload = Some(Box::new(super::super::field_payload::Audit::new(kind)));
        cage
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "fresh cage granules are eight-byte aligned"
    )]
    fn field_payload_counts_rust_and_native_issued_cells() {
        use super::super::field_payload::Kind;
        use super::super::object::Object;
        let mut cage = payload_cage(Kind::Objects, Object::SIZING, true);
        let mut expected = super::super::field_payload::FieldPayload::default();
        for at in 0..3000 {
            let capacity = [0u32, 1, 4, 17, 70][at % 5];
            let granules = 5 + capacity;
            let window = window_of(granules);
            let handle = if at % 2 == 0 {
                cage.alloc(granules).unwrap()
            } else {
                if !cage.has_room_for(granules) {
                    assert!(cage.next_hole(granules));
                }
                // SAFETY: the same complete bump/header transaction as native code.
                unsafe {
                    let allocation = &mut (*cage.header()).windows[window];
                    let handle = allocation.cursor;
                    allocation.cursor += granules;
                    handle
                }
            };
            // SAFETY: this complete cell's first word, before another allocation/refill.
            unsafe {
                cage.address(handle)
                    .cast::<u64>()
                    .write(u64::from(capacity) << 56);
            };
            expected.object(granules, rockjumper_jit::layout::OBJECT_HEAD_GRANULES, 1);
        }
        assert_eq!(cage.field_payload().unwrap(), expected);
        assert_eq!(
            cage.field_payload().unwrap(),
            expected,
            "export does not count twice"
        );
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "fresh cage granules are eight-byte aligned"
    )]
    fn field_payload_counts_birth_size_across_sweeps_and_recycled_cells() {
        use super::super::field_payload::Kind;
        use super::super::object::Object;
        let mut cage = payload_cage(Kind::Objects, Object::SIZING, true);
        let granules = 75;
        let handle = cage.alloc(granules).unwrap();
        // SAFETY: the complete allocated header, subsequently noted before changing size.
        unsafe { cage.address(handle).cast::<u64>().write(70u64 << 56) };
        cage.note_holes_holding([handle]);
        // SAFETY: exactly the in-place capacity update after the existing note boundary.
        unsafe { cage.address(handle).cast::<u64>().write(1u64 << 56) };
        assert_eq!(cage.field_payload().unwrap().cell_bytes, 600);
        cage.mark(handle, 6);
        cage.sweep(false, |_| {});
        assert_eq!(cage.field_payload().unwrap().cell_bytes, 600);
        cage.clear_marks();
        cage.sweep(false, |_| {});
        let again = cage.alloc(granules).unwrap();
        // SAFETY: another complete cell, even at the same recycled address.
        unsafe { cage.address(again).cast::<u64>().write(70u64 << 56) };
        assert_eq!(again, handle);
        assert_eq!(cage.field_payload().unwrap().cell_bytes, 1200);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "fresh cage granules are eight-byte aligned"
    )]
    fn field_payload_counts_trimmed_and_large_cells_at_their_birth_size() {
        use super::super::field_payload::Kind;
        let mut cage = payload_cage(Kind::Other, Sizing::field(1, 0, u64::from(u32::MAX)), false);
        let first = cage.alloc(8).unwrap();
        // SAFETY: BigInt writes its final shorter header before shrink_last too.
        unsafe { cage.address(first).cast::<u64>().write(2) };
        cage.shrink_last(first, 8, 3);
        let second = cage.alloc(4).unwrap();
        // SAFETY: complete numeric-sized cells, before any collecting boundary.
        unsafe { cage.address(second).cast::<u64>().write(3) };
        let third = cage.alloc(4).unwrap();
        // SAFETY: the complete header of the third freshly allocated cell.
        unsafe { cage.address(third).cast::<u64>().write(3) };
        cage.note_holes_holding([second]);
        // SAFETY: the shorter header after noting all cells in its original hole.
        unsafe { cage.address(second).cast::<u64>().write(1) };
        cage.shrink_last(second, 4, 2);
        let large = cage.alloc((LARGE / GRANULE) as u32 + 4).unwrap();
        // SAFETY: the full numeric sizing header of the fresh large cell.
        unsafe {
            cage.address(large)
                .cast::<u64>()
                .write((LARGE / GRANULE) as u64 + 3);
        };
        assert_eq!(
            cage.field_payload().unwrap().cell_bytes,
            (8 + 4 + 4) * 8 + LARGE as u64 + 32
        );
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "fresh cage granules are eight-byte aligned"
    )]
    fn field_payload_run_provenance_and_rounding_are_conservative() {
        use super::super::field_payload::Kind;
        let sizing = Sizing::larger_of(1, (0, u64::from(u32::MAX)), (32, u64::from(u32::MAX)));
        let mut cage = payload_cage(Kind::Runs, sizing, true);
        for head in [1, 4, 4 | (8u64 << 32), 1500] {
            let handle = cage.alloc(sizing.of(head)).unwrap();
            // SAFETY: the complete sizing header of this newly allocated run.
            unsafe { cage.address(handle).cast::<u64>().write(head) };
        }
        let issued = cage.field_payload().unwrap();
        assert_eq!(issued.fixed_run_cells, 2);
        assert_eq!(
            issued.fixed_run_saving_bound_bytes, 16,
            "one slot saves no rounded bytes"
        );
        assert_eq!(issued.dynamic_run_slot_bytes, 64);
        assert_eq!(issued.unknown_run_cells, 1);
        assert_eq!(issued.unknown_run_saving_bound_bytes, 6000);
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a granule is eight bytes of a reservation aligned to its whole size"
    )]
    fn cells_are_apart() {
        let mut cage = Cage::new();
        let cells: Vec<(u32, u32)> = (1..200)
            .map(|size| (cage.alloc(size % 40 + 1).unwrap(), size % 40 + 1))
            .collect();
        for &(handle, size) in &cells {
            for granule in 0..size {
                // SAFETY: inside the cell the cage just handed out.
                unsafe {
                    cage.address(handle + granule)
                        .cast::<u64>()
                        .write(u64::from(handle));
                };
            }
        }
        for &(handle, size) in &cells {
            for granule in 0..size {
                assert_eq!(
                    // SAFETY: as above.
                    unsafe { cage.address(handle + granule).cast::<u64>().read() },
                    u64::from(handle)
                );
            }
        }
        assert_eq!(
            base_of(cage.address(cells[7].0) as usize),
            cage.base() as usize
        );
    }

    #[test]
    fn dead_lines_are_reused_and_only_owners_are_told() {
        let mut cage = Cage::new();
        let cells: Vec<u32> = (0..2000).map(|_| cage.alloc(4).unwrap()).collect();
        for (at, &handle) in cells.iter().enumerate() {
            if at % 10 == 0 {
                cage.mark(handle, 4);
            }
            if at % 7 == 0 {
                note_owner_if_caged(cage.address(handle));
            }
        }
        let mut told = Vec::new();
        let swept = cage.sweep(false, |handle| told.push(handle));
        assert_eq!(swept.dead, 1800);
        let owners_dead = (0..2000).filter(|at| at % 7 == 0 && at % 10 != 0).count();
        assert_eq!(
            told.len(),
            owners_dead,
            "only the dead that own something are read"
        );
        for (at, &handle) in cells.iter().enumerate() {
            assert_eq!(cage.is_cell(handle), at % 10 == 0);
        }
        let high = *cells.last().unwrap();
        let again = cage.alloc(4).unwrap();
        assert!(again < high, "allocated into a hole, not past the end");
    }

    #[test]
    fn a_deferred_sweep_leaves_what_was_made_meanwhile_to_the_next_minor() {
        let mut cage = Cage::new();
        let cells: Vec<u32> = (0..2000).map(|_| cage.alloc(4).unwrap()).collect();
        let (dead_large, live_large) = (
            cage.alloc(BLOCK_GRANULES).unwrap(),
            cage.alloc(BLOCK_GRANULES).unwrap(),
        );
        cage.mark(live_large, BLOCK_GRANULES);
        for (at, &handle) in cells.iter().enumerate() {
            if at % 10 == 0 {
                cage.mark(handle, 4);
            }
            if at % 7 == 0 {
                note_owner_if_caged(cage.address(handle));
            }
        }
        let mut plan = cage.plan_sweep(false);
        cage.defer_sweep();
        for (at, &handle) in cells.iter().enumerate() {
            assert_eq!(
                cage.is_cell(handle),
                at % 10 == 0,
                "an unswept block's cells are its marked ones"
            );
        }
        assert!(!cage.is_cell(dead_large) && cage.is_cell(live_large));
        let made: Vec<u32> = (0..100).map(|_| cage.alloc(4).unwrap()).collect();
        let made_large = cage.alloc(BLOCK_GRANULES).unwrap();
        for &handle in made.iter().chain([&made_large]) {
            assert!(cage.is_cell(handle), "made meanwhile");
            let block = Cage::block_at(handle).unwrap();
            assert!(
                !plan.blocks.contains(&block),
                "nothing is made in a block the sweep has still to sweep"
            );
        }
        plan.sweep_alone(cage.sweeper());
        let mut told = Vec::new();
        let swept = cage.finish_sweep(false, &plan, |handle| told.push(handle));
        assert_eq!(
            swept.dead,
            1800 + 1,
            "the unmarked small cells and the dead large one"
        );
        assert_eq!(
            told.len(),
            (0..2000).filter(|at| at % 7 == 0 && at % 10 != 0).count()
        );
        for (at, &handle) in cells.iter().enumerate() {
            assert_eq!(cage.is_cell(handle), at % 10 == 0);
        }
        assert!(
            made.iter()
                .chain([&made_large])
                .all(|&handle| cage.is_cell(handle)),
            "what was made meanwhile is not the sweep's"
        );
        assert!(cage.is_cell(live_large) && !cage.is_cell(dead_large));
        // Unmarked and young, what was made meanwhile is the next minor sweep's to free.
        let swept = cage.sweep(true, |_| {});
        assert_eq!(swept.dead, 100 + 1);
        assert!(
            cage.alloc(4).unwrap() < *cells.last().unwrap(),
            "the holes the deferred sweep found are allocated into"
        );
    }

    #[test]
    fn the_block_being_filled_is_fresh_only_past_the_request() {
        let mut cage = Cage::new();
        let old = cage.alloc(4).unwrap();
        let fresh = cage.fresh_since_now();
        let block = Cage::block_at(old);
        let made: Vec<u32> = (0..4000).map(|_| cage.alloc(4).unwrap()).collect();
        let later = *made
            .iter()
            .find(|&&cell| Cage::block_at(cell) == block && cell >= old + 64)
            .unwrap();
        assert!(!fresh.made_since(old), "made before the request");
        assert!(
            fresh.made_since(later),
            "in a hole taken in the same block since"
        );
        assert!(
            made.iter().any(|&cell| Cage::block_at(cell) != block),
            "a block taken since"
        );
        assert!(
            made.iter().all(|&cell| fresh.made_since(cell)),
            "every cell made since"
        );
    }

    #[test]
    fn a_request_makes_stamps_only_for_the_blocks_filled_since() {
        let mut cage = Cage::new();
        let old = cage.alloc(4).unwrap();
        let fresh = cage.fresh_since_now();
        assert_eq!(
            fresh.stamps.made(),
            (0, 0),
            "a request alone stamps nothing"
        );
        assert!(
            size_of_val(&*fresh.stamps.groups) <= 8 << 10,
            "and its table is small"
        );
        // Enough for a second block, both in the cage's first group.
        let made: Vec<u32> = (0..4000).map(|_| cage.alloc(4).unwrap()).collect();
        let blocks: std::collections::BTreeSet<_> =
            made.iter().map(|&cell| Cage::block_at(cell)).collect();
        assert!(blocks.len() > 1, "a block taken since");
        let (groups, stamped) = fresh.stamps.made();
        assert_eq!(groups, 1, "one group's table for them all");
        assert!(
            (1..=blocks.len()).contains(&stamped),
            "stamps for no block but those filled, {stamped} of {}",
            blocks.len()
        );
        assert!(!fresh.made_since(old));
        assert!(made.iter().all(|&cell| fresh.made_since(cell)));
        // A block far up the cage has no group, and reads as made before any request.
        let far = Cage::block_handle(BLOCKS - 1);
        assert_eq!(fresh.stamps.lines_of(BLOCKS - 1), std::ptr::null_mut());
        assert!(!fresh.made_since(far));
    }

    #[test]
    fn a_survivor_beside_a_hole_taken_since_is_not_fresh() {
        let mut cage = Cage::new();
        let cells: Vec<u32> = (0..4000).map(|_| cage.alloc(4).unwrap()).collect();
        let first = Cage::block_at(cells[0]);
        // Every sixty-fourth survives, fifteen free lines between two survivors.
        let kept: Vec<u32> = cells.iter().copied().step_by(64).collect();
        for &cell in &kept {
            cage.mark(cell, 4);
        }
        cage.sweep(false, |_| {});
        let fresh = cage.fresh_since_now();
        let made: Vec<u32> = (0..2000).map(|_| cage.alloc(4).unwrap()).collect();
        assert!(
            made.iter().any(|&cell| Cage::block_at(cell) == first),
            "a hole of the first block taken since"
        );
        assert!(
            made.iter().all(|&cell| fresh.made_since(cell)),
            "every cell made since"
        );
        assert!(
            kept.iter().all(|&cell| !fresh.made_since(cell)),
            "no survivor is fresh"
        );
    }

    #[test]
    fn marks_are_sticky_until_cleared() {
        let mut cage = Cage::new();
        let old = cage.alloc(2).unwrap();
        assert!(!cage.mark(old, 2));
        cage.sweep(true, |_| {});
        assert!(cage.mark(old, 2), "still marked after a minor sweep");
        cage.clear_marks();
        assert!(!cage.is_marked(old));
        let swept = cage.sweep(false, |_| {});
        assert_eq!(swept.dead, 1);
        assert!(!cage.is_cell(old));
    }

    #[test]
    fn written_bits_name_their_cells() {
        let mut cage = Cage::new();
        let cells: Vec<u32> = (0..4).map(|_| cage.alloc(11).unwrap()).collect();
        for &cell in &cells[..3] {
            cage.mark(cell, 11);
        }
        cage.remember(cells[1]);
        cage.remember(cells[3]);
        assert_eq!(cage.dirty_cells(), vec![cells[1]]);
        assert!(cage.dirty_cells().is_empty(), "the bits were cleared");
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn bumped_cells_are_cells_and_only_the_marked_are_noted() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        let first = cage.alloc(11).unwrap();
        // SAFETY: the cell Rust made, and then three as generated code makes them, the cursor
        // bumped and each first word written, saying ten granules past it.
        let from = unsafe {
            cage.address(first).cast::<u64>().write(10);
            let header = &mut *cage.header();
            let from = header.windows[0].cursor;
            header.windows[0].cursor += 33;
            for at in [from, from + 11, from + 22] {
                cage.address(at).cast::<u64>().write(10);
            }
            from
        };
        assert!(
            cage.is_cell(first) && cage.is_cell(from) && cage.is_cell(from + 11),
            "recognized in their hole"
        );
        assert!(!cage.is_cell(from + 5));
        assert!(
            cage.bit(STARTS, from) && cage.bit(STARTS, from + 11),
            "noted as they were walked"
        );
        assert!(
            !cage.bit(STARTS, from + 22),
            "nothing past what was asked about"
        );
        assert_eq!(cage.cells().count(), 4);
        assert_eq!(
            cage.covering(cage.address(from + 13) as usize, |_| 11),
            Some(from + 11)
        );
        cage.mark(first, 11);
        cage.mark(from + 11, 11);
        let swept = cage.sweep(true, |_| {});
        assert_eq!(
            swept.dead, 1,
            "the one asked about died a start; the one past it was never one"
        );
        assert!(
            cage.bit(STARTS, from + 11) && !cage.bit(STARTS, from) && !cage.bit(STARTS, from + 22),
            "the marked one kept"
        );
        assert!(!cage.is_cell(from) && !cage.is_cell(from + 22));
        assert_eq!(cage.cells().count(), 2);
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn bumped_cells_asked_out_of_order() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        let first = cage.alloc(11).unwrap();
        // SAFETY: as above, two hundred cells of three granules and one of five, bumped.
        let (from, cells) = unsafe {
            cage.address(first).cast::<u64>().write(10);
            let header = &mut *cage.header();
            let from = header.windows[0].cursor;
            let mut at = from;
            let mut cells = Vec::new();
            for index in 0..200u32 {
                let size = if index % 7 == 3 { 5 } else { 3 };
                cage.address(at).cast::<u64>().write(u64::from(size - 1));
                cells.push(at);
                at += size;
            }
            header.windows[0].cursor = at;
            (from, cells)
        };
        let mut order: Vec<usize> = (0..cells.len()).collect();
        // A fixed shuffle, every seventh, then the rest backwards.
        order.sort_by_key(|&index| (index % 7 != 0, std::cmp::Reverse(index)));
        for &index in &order {
            assert!(cage.is_cell(cells[index]), "cell {index}");
            assert!(!cage.is_cell(cells[index] + 1), "inside cell {index}");
        }
        assert!(cage.is_cell(from) && cage.is_cell(first));
        assert_eq!(cage.cells().count(), cells.len() + 1);
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_hole_is_found_among_its_blocks_own() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        for at in 0..2 * BLOCK_GRANULES / 4 {
            let cell = cage.alloc(4).unwrap();
            // SAFETY: the cell just made, whose first word says its size as every cell's does.
            unsafe { cage.address(cell).cast::<u64>().write(3) };
            if at % 40 == 0 {
                cage.mark(cell, 4);
            }
        }
        cage.sweep(false, |_| {});
        let mut made = Vec::new();
        for _ in 0..3000 {
            // SAFETY: the header, which only this thread touches, and the cell the bump hands out,
            // made as generated code makes one, the cursor bumped and the first word written.
            unsafe {
                if (*cage.header()).windows[0].limit - (*cage.header()).windows[0].cursor < 11 {
                    assert!(cage.next_hole(11));
                }
                let header = &mut *cage.header();
                let cell = header.windows[0].cursor;
                header.windows[0].cursor += 11;
                cage.address(cell).cast::<u64>().write(10);
                made.push(cell);
            }
        }
        assert!(
            cage.holes.len() > 20,
            "holes between survivors, and fresh blocks"
        );
        assert!(
            made.iter()
                .all(|&cell| cage.is_cell(cell) && !cage.is_cell(cell + 5))
        );
        let noted = made[made.len() / 3];
        cage.note_holes_holding([noted]);
        assert!(cage.bit(STARTS, noted), "its hole noted");
        assert!(
            made.iter()
                .all(|&cell| cage.is_cell(cell) && !cage.is_cell(cell + 5)),
            "and the others still found"
        );
        cage.sweep(true, |_| {});
        assert!(
            cage.holes.is_empty() && cage.holes_from.iter().all(|&from| from == u32::MAX),
            "a sweep forgets them all"
        );
    }

    #[test]
    fn cells_of_one_size_lie_side_by_side() {
        let mut cage = Cage::new();
        cage.set_classes();
        let (mut small, mut middle, mut large) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..200 {
            small.push(cage.alloc(6).unwrap());
            middle.push(cage.alloc(9).unwrap());
            large.push(cage.alloc(20).unwrap());
        }
        for (cells, size) in [(&small, 6), (&middle, 9), (&large, 20)] {
            // The next of a kind is the next in its own window while the hole lasts, a size apart.
            let apart = cells
                .windows(2)
                .filter(|pair| pair[1] == pair[0] + size)
                .count();
            assert!(
                apart > cells.len() * 9 / 10,
                "{size} granules: {apart} of {} side by side",
                cells.len() - 1
            );
        }
        let ends = [&small, &middle, &large].map(|cells| (cells[0], *cells.last().unwrap()));
        assert!(
            ends[0].0 != ends[1].0 && ends[1].0 != ends[2].0,
            "three streams"
        );
    }

    #[test]
    fn a_line_alone_between_survivors_is_no_hole() {
        for (every, taken) in [(2, false), (3, true)] {
            let mut cage = Cage::new();
            cage.set_classes();
            let first = cage.alloc(LINE_GRANULES).unwrap();
            let block = Cage::block_at(first);
            cage.mark(first, LINE_GRANULES);
            for line in 1..BLOCK_LINES {
                let cell = cage.alloc(LINE_GRANULES).unwrap();
                assert_eq!(Cage::block_at(cell), block, "a block of one cell a line");
                if line % every == 0 {
                    cage.mark(cell, LINE_GRANULES);
                }
            }
            cage.sweep(false, |_| {});
            let cell = cage.alloc(2).unwrap();
            assert_eq!(
                Cage::block_at(cell) == block,
                taken,
                "survivors every {every} lines leave runs of {} free lines",
                every - 1
            );
        }
    }

    #[test]
    fn a_windows_holes_double() {
        let mut cage = Cage::new();
        cage.set_classes();
        let mut lines = Vec::new();
        let mut last = u32::MAX;
        for _ in 0..4000 {
            cage.alloc(8).unwrap();
            // SAFETY: the header, which only this thread touches.
            let window = unsafe { (*cage.header()).windows[8] };
            if window.limit != last {
                last = window.limit;
                lines.push((window.limit - window.cursor.min(window.limit) + 8) / LINE_GRANULES);
            }
        }
        assert!(lines.len() >= 5, "refilled several times: {lines:?}");
        let sizes: Vec<u32> = lines.iter().take(4).copied().collect();
        assert!(
            sizes.windows(2).all(|pair| pair[1] >= pair[0]),
            "growing: {sizes:?}"
        );
        assert!(
            lines[0] <= CHUNK_FIRST + 1,
            "the first a few lines: {lines:?}"
        );
        // Another size takes the next lines of the block being carved, not a block of its own.
        let other = cage.alloc(11).unwrap();
        assert_eq!(
            Cage::block_at(other),
            Some(cage.current),
            "one supply serves every window"
        );
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn windows_share_a_blocks_holes() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        cage.set_classes();
        // Survivors every few lines, so that the block's holes are small and many.
        for at in 0..BLOCK_GRANULES / 8 {
            let cell = cage.alloc(8).unwrap();
            // SAFETY: the cell just made, whose first word says its size as every cell's does.
            unsafe { cage.address(cell).cast::<u64>().write(7) };
            if at % 9 == 0 {
                cage.mark(cell, 8);
            }
        }
        cage.sweep(false, |_| {});
        let mut made = Vec::new();
        for round in 0..300u32 {
            for size in [5u32, 7, 12] {
                let window = window_of(size);
                // SAFETY: the header, which only this thread touches, and a cell bumped as
                // generated code bumps one, the window's cursor moved and the first word written.
                unsafe {
                    if (*cage.header()).windows[window].limit
                        - (*cage.header()).windows[window].cursor
                        < size
                    {
                        assert!(cage.next_hole(size));
                    }
                    let held = &mut (*cage.header()).windows[window];
                    let cell = held.cursor;
                    held.cursor += size;
                    cage.address(cell).cast::<u64>().write(u64::from(size - 1));
                    made.push((cell, size, round));
                }
            }
        }
        assert!(
            made.iter()
                .all(|&(cell, size, _)| cage.is_cell(cell) && !cage.is_cell(cell + size - 1)),
            "each recognized in its hole"
        );
        let blocks: std::collections::HashSet<u32> = made
            .iter()
            .filter_map(|&(cell, ..)| Cage::block_at(cell))
            .collect();
        assert!(
            blocks.len() < made.len() / 8,
            "windows took holes from the same blocks"
        );
        let (noted, _, _) = made[made.len() / 2];
        cage.note_holes_holding([noted]);
        assert!(cage.bit(STARTS, noted));
        assert!(
            made.iter().all(|&(cell, ..)| cage.is_cell(cell)),
            "the others still found"
        );
        cage.sweep(true, |_| {});
        assert!(
            cage.holes.is_empty() && cage.holes_from.iter().all(|&from| from == u32::MAX),
            "a sweep forgets them all"
        );
        assert!(
            // SAFETY: the header, which only this thread touches.
            unsafe {
                (*cage.header())
                    .windows
                    .iter()
                    .all(|window| window.cursor == 0 && window.limit == 0)
            },
            "and empties every window"
        );
    }

    #[test]
    fn a_hole_of_one_size_has_a_start_every_stride() {
        for stride in [1, 2, 3, 5, 7, 12, 16, 63, 64, 65, 200] {
            for (start, cells) in [(1024, 1), (1027, 4), (1087, 40), (1088, 1000), (4000, 64)] {
                let end = start + cells * stride;
                let mut starts = Vec::new();
                strided_starts((start, end, stride), |word, bits| {
                    assert!(bits != 0, "a word no cell begins in");
                    starts.extend(
                        (0..64)
                            .filter(|bit| bits >> bit & 1 != 0)
                            .map(|bit| word as u32 * 64 + bit),
                    );
                });
                assert_eq!(
                    starts,
                    (start..end).step_by(stride as usize).collect::<Vec<_>>(),
                    "stride {stride} from {start}"
                );
            }
        }
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a block starts on a granule, eight bytes"
    )]
    fn a_cage_past_its_first_step_has_the_next_touched() {
        let mut small = Cage::new();
        small.set_touch_ahead(true);
        assert!(small.grow(AHEAD - 1));
        assert!(small.touching.is_none() && small.committed == COMMIT_STEP);

        let mut off = Cage::new();
        assert!(off.grow(3 * AHEAD));
        assert!(off.touching.is_none());

        let mut cage = Cage::new();
        cage.set_touch_ahead(true);
        assert!(cage.grow(4 * AHEAD + 1));
        assert!(cage.touching.is_some() && cage.ahead_step == 4);
        assert!(
            cage.committed >= 6 * AHEAD,
            "the step asked for is committed: {}",
            cage.committed
        );
        // The same step asks once.
        let asked = cage.touching;
        assert!(cage.grow(1));
        assert_eq!(cage.touching, asked);

        // A page written before it is touched keeps what was written.
        unmapper::touched(asked.expect("a toucher"));
        cage.touching = None;
        let first = ((FIRST_BLOCK + 5 * AHEAD as usize * BLOCK) / GRANULE) as u32;
        // SAFETY: a committed block of the cage, which nothing else uses.
        unsafe {
            cage.address(first)
                .cast::<u64>()
                .write(0x0123_4567_89ab_cdef);
        };
        let at = cage
            .base
            .as_ptr()
            .wrapping_add(FIRST_BLOCK + 5 * AHEAD as usize * BLOCK);
        unmapper::touched(
            unmapper::touch(at.expose_provenance(), AHEAD as usize * BLOCK).expect("a toucher"),
        );
        assert_eq!(
            // SAFETY: as above.
            unsafe { cage.address(first).cast::<u64>().read() },
            0x0123_4567_89ab_cdef
        );
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_noted_hole_is_forgotten_though_an_empty_one_begins_where_it_does() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        cage.set_classes();
        let (one, two) = (window_of(1), window_of(2));
        assert_ne!(one, two, "the two sizes share a window");
        let bump = |cage: &mut Cage, size: u32| {
            // SAFETY: the header, which only this thread touches, and a cell bumped as generated
            // code bumps one, the first word written and the window's cursor moved.
            unsafe {
                let window = &mut (*cage.header()).windows[window_of(size)];
                let cell = window.cursor;
                cage.address(cell).cast::<u64>().write(u64::from(size - 1));
                (*cage.header()).windows[window_of(size)].cursor += size;
                cell
            }
        };
        // SAFETY: the header, which only this thread touches.
        let room = |cage: &Cage, window: usize| unsafe {
            let held = &(*cage.header()).windows[window];
            held.limit - held.cursor
        };
        // The one-granule window filled to its end and noted, which leaves it an empty hole there.
        assert!(cage.next_hole(1));
        let first = bump(&mut cage, 1);
        while room(&cage, one) > 0 {
            bump(&mut cage, 1);
        }
        cage.note_holes_holding([first]);
        assert!(cage.next_hole(2));
        assert_eq!(
            cage.open[one], cage.open[two],
            "the next hole begins where the noted one ended"
        );
        let cell = bump(&mut cage, 2);
        bump(&mut cage, 2);
        cage.note_holes_holding([cell]);
        assert!(
            cage.hole_of(cell).is_none(),
            "the hole holding the cell is still walked"
        );
        assert!(cage.bit(STARTS, cell));
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_promotion_makes_the_cells_of_noted_holes_old_too() {
        let mut cage = Cage::new();
        cage.set_sized_by(Sizing::field(1, 0, 0xff));
        cage.set_classes();
        let mut made = Vec::new();
        let make = |cage: &mut Cage, made: &mut Vec<u32>, rounds: usize| {
            for _ in 0..rounds {
                for size in [5u32, 7, 12] {
                    let window = window_of(size);
                    // SAFETY: the header, which only this thread touches, and a cell bumped as
                    // generated code bumps one, the window's cursor moved and the first word
                    // written.
                    unsafe {
                        if (*cage.header()).windows[window].limit
                            - (*cage.header()).windows[window].cursor
                            < size
                        {
                            assert!(cage.next_hole(size));
                        }
                        let held = &mut (*cage.header()).windows[window];
                        made.push(held.cursor);
                        cage.address(held.cursor)
                            .cast::<u64>()
                            .write(u64::from(size - 1));
                        held.cursor += size;
                    }
                }
            }
        };
        make(&mut cage, &mut made, 3000);
        // A closed hole and the three open ones noted, the open ones twice with cells between.
        let last = made.len();
        cage.note_holes_holding([made[4], made[last - 1], made[last - 2], made[last - 3]]);
        make(&mut cage, &mut made, 2);
        cage.note_holes_holding(made[made.len() - 3..].to_vec());
        make(&mut cage, &mut made, 1500);
        assert_eq!(cage.promote(), made.len());
        assert!(
            made.iter()
                .all(|&cell| cage.bit(STARTS, cell) && cage.bit(MARKS, cell)),
            "a cell left young"
        );
        assert_eq!(cage.promote(), 0);
        let before = made.len();
        make(&mut cage, &mut made, 40);
        cage.note_holes_holding([made[before + 1]]);
        make(&mut cage, &mut made, 40);
        assert_eq!(cage.promote(), made.len() - before);
        assert!(made.iter().all(|&cell| cage.bit(MARKS, cell)));
    }

    #[test]
    fn the_young_cells_a_cycle_marked_are_counted_apart_from_the_old() {
        let mut cage = Cage::new();
        let old: Vec<u32> = (0..3).map(|_| cage.alloc(11).unwrap()).collect();
        for &cell in &old {
            cage.mark(cell, 11);
        }
        cage.sweep(false, |_| {});
        cage.begin_cycle();
        let young: Vec<u32> = (0..5).map(|_| cage.alloc(11).unwrap()).collect();
        cage.mark(old[0], 11);
        assert_eq!(cage.young_marked(), 0, "an old cell marked by the cycle");
        cage.mark(young[1], 11);
        cage.mark(young[4], 11);
        assert_eq!(cage.young_marked(), 2);
        cage.end_cycle();
        assert!(
            cage.is_marked(old[0])
                && cage.is_marked(young[4])
                && !cage.is_marked(old[1])
                && !cage.is_marked(young[0])
        );
    }

    #[test]
    fn large_cells_take_blocks() {
        let mut cage = Cage::new();
        let large = cage.alloc(BLOCK_GRANULES * 3).unwrap();
        assert_eq!((large - Cage::block_handle(0)) % BLOCK_GRANULES, 0);
        let swept = cage.sweep(false, |_| {});
        assert_eq!(swept.dead, 1);
        assert_eq!(swept.free_blocks, 3);
    }

    #[test]
    fn a_free_block_comes_before_old_holes_once_a_realm_went() {
        for realm_went in [false, true] {
            let mut cage = Cage::new();
            // Old cells over many blocks, the first third kept in every other run of 32, so those
            // blocks have holes, the rest dead whole.
            let old: Vec<u32> = (0..60_000).map(|_| cage.alloc(8).unwrap()).collect();
            for (at, &handle) in old.iter().enumerate() {
                if at < 20_000 && at / 32 % 2 == 0 {
                    cage.mark(handle, 8);
                }
            }
            cage.sweep(false, |_| {});
            if realm_went {
                cage.hold_free_blocks();
            }
            let (free, recyclable) = (cage.free.clone(), cage.recyclable.clone());
            assert!(free.len() > 8 && recyclable.len() > 8);
            let block = |handle: u32| (handle - Cage::block_handle(0)) / BLOCK_GRANULES;
            // Less than the holes hold, and less than the free blocks.
            let young: Vec<u32> = (0..4000).map(|_| cage.alloc(8).unwrap()).collect();
            let in_holes = young
                .iter()
                .filter(|&&handle| recyclable.contains(&block(handle)))
                .count();
            if realm_went {
                assert_eq!(in_holes, 0, "free blocks first, once a realm went");
                assert!(young.iter().all(|&handle| free.contains(&block(handle))));
            } else {
                assert_eq!(in_holes, young.len(), "the old blocks' holes first");
            }
        }
    }

    #[test]
    fn a_minor_keeps_its_lists_as_a_walk_of_every_block_would() {
        let mut cage = Cage::new();
        // Old cells over many blocks, the first full, the next with holes of 32 cells, the rest
        // dead, and old large cells, one kept.
        let old: Vec<u32> = (0..120_000).map(|_| cage.alloc(8).unwrap()).collect();
        for (at, &handle) in old.iter().enumerate() {
            if at < 40_000 || (at < 60_000 && at / 32 % 2 == 0) {
                cage.mark(handle, 8);
            }
        }
        let large: Vec<u32> = (0..4)
            .map(|_| cage.alloc(BLOCK_GRANULES * 2).unwrap())
            .collect();
        cage.mark(large[0], BLOCK_GRANULES * 2);
        cage.sweep(false, |_| {});
        assert!(!cage.free.is_empty() && !cage.recyclable.is_empty());
        assert_eq!(
            (cage.free.clone(), cage.recyclable.clone()),
            cage.walked_lists()
        );
        for round in 0..6 {
            let young: Vec<u32> = (0..4000).map(|_| cage.alloc(8).unwrap()).collect();
            for (at, &handle) in young.iter().enumerate() {
                if at % 5 == round % 5 {
                    cage.mark(handle, 8);
                }
            }
            let big = cage.alloc(BLOCK_GRANULES).unwrap();
            if round % 2 == 0 {
                cage.mark(big, BLOCK_GRANULES);
            }
            assert!(
                cage.touched_blocks.len() * 4 <= cage.used as usize,
                "a minor of a few blocks of many, the one its list sweeps"
            );
            cage.sweep(true, |_| {});
            assert_eq!(
                (cage.free.clone(), cage.recyclable.clone()),
                cage.walked_lists(),
                "round {round}"
            );
        }
    }

    #[test]
    fn new_blocks_go_into_a_list_in_their_places_highest_first() {
        let mut list = vec![90, 70, 40, 10];
        merge_highest_first(&mut list, &mut [5, 80, 95, 41]);
        assert_eq!(list, [95, 90, 80, 70, 41, 40, 10, 5]);
        let mut empty = Vec::new();
        merge_highest_first(&mut empty, &mut [3, 1, 2]);
        assert_eq!(empty, [3, 2, 1]);
        merge_highest_first(&mut empty, &mut []);
        assert_eq!(empty, [3, 2, 1]);
    }

    #[test]
    fn large_cells_reuse_free_blocks() {
        let mut cage = Cage::new();
        let first = cage.alloc(BLOCK_GRANULES * 2).unwrap();
        let second = cage.alloc(BLOCK_GRANULES).unwrap();
        cage.mark(second, BLOCK_GRANULES);
        cage.sweep(true, |_| {});
        assert_eq!(cage.used_blocks(), 3);
        let again = cage.alloc(BLOCK_GRANULES * 2).unwrap();
        assert_eq!(
            again, first,
            "the two blocks the dead cell gave back, not two new ones"
        );
        assert_eq!(cage.used_blocks(), 3);
        let wider = cage.alloc(BLOCK_GRANULES * 3).unwrap();
        assert!(
            wider > second,
            "no three free blocks in a row: past the end"
        );
        assert_eq!(cage.used_blocks(), 6);
    }

    #[test]
    fn a_heap_that_fills_again_before_the_next_major_gives_nothing_back() {
        let mut cage = Cage::new();
        for _ in 0..6 {
            let cells: Vec<u32> = (0..200)
                .map(|_| cage.alloc(BLOCK_GRANULES).expect("a block"))
                .collect();
            assert_eq!(cells.len(), 200);
            cage.sweep(false, |_| {});
            assert!(
                cage.discarded.iter().all(|&gone| !gone),
                "blocks free at one major, and in use again at the next"
            );
        }
        assert_eq!(cage.used_blocks(), 200, "the same blocks every turn");
    }

    #[test]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, a word's alignment"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn free_blocks_give_their_memory_back_and_come_back() {
        let mut cage = Cage::new();
        let fill = |cage: &Cage, cell: u32, word: u64| {
            // SAFETY: the cell's first and last words, inside the block it takes.
            unsafe {
                cage.address(cell).cast::<u64>().write(word);
                cage.address(cell + BLOCK_GRANULES - 1)
                    .cast::<u64>()
                    .write(word);
            }
        };
        let cells: Vec<u32> = (0..200)
            .map(|_| cage.alloc(BLOCK_GRANULES).expect("a block"))
            .collect();
        for &cell in &cells {
            fill(&cage, cell, u64::MAX);
        }
        for _ in 1..FREE_IDLE_MAJORS {
            cage.sweep(false, |_| {});
            assert!(
                cage.discarded.iter().all(|&gone| !gone),
                "a block free at fewer majors than that is not given back yet"
            );
        }
        cage.sweep(false, |_| {});
        let given = cage.discarded.iter().filter(|&&gone| gone).count();
        assert_eq!(
            given,
            200 - FREE_KEPT,
            "the next major keeps the floor and gives the rest back"
        );
        assert_eq!(
            cage.discard_free(0),
            FREE_KEPT * BLOCK,
            "and asked, the floor too"
        );
        assert!(cage.discarded.iter().all(|&gone| gone));
        let again: Vec<u32> = (0..200)
            .map(|_| cage.alloc(BLOCK_GRANULES).expect("a block"))
            .collect();
        assert_eq!(
            cage.used_blocks(),
            200,
            "the blocks given back, not new ones"
        );
        assert!(
            cage.discarded.iter().all(|&gone| !gone),
            "every one taken back"
        );
        for (n, &cell) in again.iter().enumerate() {
            fill(&cage, cell, n as u64);
        }
        for (n, &cell) in again.iter().enumerate() {
            // SAFETY: as above.
            let (first, last) = unsafe {
                (
                    cage.address(cell).cast::<u64>().read(),
                    cage.address(cell + BLOCK_GRANULES - 1).cast::<u64>().read(),
                )
            };
            assert_eq!((first, last), (n as u64, n as u64));
        }
    }
}
