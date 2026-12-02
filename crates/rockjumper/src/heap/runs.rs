// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Runs of values as cells of a cage, an object's spilled slots and dense elements.
//!
//! A run is a header word, length low and capacity high, then its values, and its holder points at
//! the first value. A run belongs to one object, owns nothing and is copied when it grows, the old
//! one left to the collector. Runs are reached from the object cage's header ([`runs_of`]).

use std::ptr::NonNull;

use crate::value::Value;

use super::cage::{self, Cage, GRANULE, Sizing, SweepPlan, Sweeper};
use rockjumper_jit::layout as contract;

/// The runs of one engine's objects.
#[derive(Debug)]
pub(crate) struct Runs {
    cage: Cage,
}

/// Granules a run takes, its header and the larger of length and capacity.
///
/// The capacity without the bits a Wasm aggregate's run ([`contract::ELEMENTS_RAW`]) and a double
/// run ([`contract::ELEMENTS_DOUBLE`]) carry above it.
const GRANULES: Sizing = Sizing::larger_of(
    1,
    (0, u32::MAX as u64),
    (32, (contract::ELEMENTS_SHARED - 1) as u64),
);

/// Granules a run with this header takes ([`GRANULES`]).
#[inline]
#[must_use]
pub(crate) fn granules(header: u64) -> u32 {
    GRANULES.of(header)
}

impl Runs {
    /// What tells a new run from an older one ([`cage::Fresh`]), and the cage start.
    ///
    /// A run's handle is counted from there.
    pub(crate) fn fresh_since_now(&self) -> (cage::Fresh, *mut u8) {
        (self.cage.fresh_since_now(), self.cage.base())
    }

    /// None yet, in a cage of their own, which generated code bumps through too.
    ///
    /// Each run's header is its first word and so its size ([`granules`]).
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses the cage's address space ([`Cage::try_new`]).
    pub(crate) fn try_new() -> Option<Self> {
        let mut cage = Cage::try_new()?;
        cage.set_sized_by(GRANULES);
        cage.set_classes();
        #[cfg(feature = "diagnostics")]
        cage.set_field_payload_kind(super::field_payload::Kind::Runs);
        Some(Self { cage })
    }

    /// Where the cage begins, and its allocator's header with it, what generated code bumps.
    #[must_use]
    pub(crate) fn base(&self) -> *mut u8 {
        self.cage.base()
    }

    /// Room for a run of `granules` in generated code's bump hole.
    ///
    /// The next hole is found where this one is too small. `false` where the cage is full or
    /// generated code makes no run that big.
    pub(crate) fn refill(&mut self, granules: u32) -> bool {
        if granules as usize * GRANULE >= cage::LARGE {
            return false;
        }
        self.cage.has_room_for(granules) || self.cage.next_hole(granules)
    }

    /// A fresh run whose header says `header`, the pointer to its first value.
    ///
    /// The caller writes every value up to the header's length before any read. Past it, up to the
    /// capacity, is room nothing reads.
    ///
    /// # Panics
    /// Where the cage is full.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn alloc(&mut self, header: u64) -> NonNull<Value> {
        let handle = self
            .cage
            .alloc(GRANULES.of(header))
            .unwrap_or_else(|| crate::heap::out_of_memory("the runs' cage"));
        let at = self.cage.address(handle).cast::<u64>();
        // SAFETY: a fresh cell of the header's granules, aligned to a granule, the header, then
        // room for the values, the first of which is one word along.
        unsafe {
            at.write(header);
            NonNull::new_unchecked(at.add(1).cast::<Value>())
        }
    }

    /// [`Runs::alloc`], or `None` where the cage has no room, for a run a program asked to grow
    /// and that is refused rather than the process ended. Kept apart from it, whose every run takes
    /// that path.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn try_alloc(&mut self, header: u64) -> Option<NonNull<Value>> {
        let handle = self.cage.alloc(GRANULES.of(header))?;
        let at = self.cage.address(handle).cast::<u64>();
        // SAFETY: a fresh cell of the header's granules, aligned to a granule, the header, then
        // room for the values, the first of which is one word along.
        unsafe {
            at.write(header);
            Some(NonNull::new_unchecked(at.add(1).cast::<Value>()))
        }
    }

    /// Whether `values` is a run of this cage's rather than a static empty one.
    #[inline]
    #[must_use]
    pub(crate) fn holds(&self, values: *const Value) -> bool {
        (values as usize).wrapping_sub(self.cage.base() as usize) < cage::CAGE
    }

    /// Marks the run `values` is the first value of, where it is this cage's.
    ///
    /// It lives as long as the object that marked it.
    #[inline]
    pub(crate) fn mark(&self, values: *const Value) {
        if !self.holds(values) {
            return;
        }
        // SAFETY: a run of this cage's, held by a live object, its header is the word before.
        let header = unsafe { values.cast::<u64>().sub(1) };
        let handle = ((header as usize - self.cage.base() as usize) / GRANULE) as u32;
        // A large run trimmed at its front lives by its cell's start, which it no longer begins at.
        if let Some((start, granules)) = self.cage.large_cell_around(handle) {
            self.cage.mark(start, granules);
            return;
        }
        // SAFETY: as above.
        let size = GRANULES.of(unsafe { header.read() });
        self.cage.mark(handle, size);
    }

    /// Whether a run may be trimmed at its front now.
    ///
    /// Not while a cycle's helpers mark, which may have read its old first word as its header.
    #[must_use]
    pub(crate) fn trims(&self) -> bool {
        !self.cage.is_cycling()
    }

    /// The runs as a marking on other threads sees them ([`Cage::cycle_view`]).
    #[must_use]
    pub(crate) fn cycle_view(&self) -> cage::CycleView {
        self.cage.cycle_view()
    }

    /// For a major collection, every mark cleared.
    pub(crate) fn clear_marks(&mut self) {
        self.cage.clear_marks();
    }

    /// The lines the marking has marked so far ([`Cage::marked_lines`]).
    #[must_use]
    pub(crate) fn marked_lines(&self) -> usize {
        self.cage.marked_lines()
    }

    /// The cage itself, for a heap verifier ([`Cage::snapshot_marks`]).
    ///
    /// [`Cage::snapshot_marks`]: super::cage::Cage::snapshot_marks
    pub(crate) fn cage_mut(&mut self) -> &mut Cage {
        &mut self.cage
    }

    /// Gives the free blocks' memory back to the system, all but `keep`.
    ///
    /// Answers how many bytes went ([`Cage::discard_free`]).
    ///
    /// [`Cage::discard_free`]: super::cage::Cage::discard_free
    pub(crate) fn discard_free(&mut self, keep: usize) -> usize {
        self.cage.discard_free(keep)
    }

    /// Bytes the cage has taken from the system ([`Cage::held_bytes`]).
    ///
    /// [`Cage::held_bytes`]: super::cage::Cage::held_bytes
    #[must_use]
    pub(crate) fn held_bytes(&self) -> usize {
        self.cage.held_bytes()
    }

    /// A sweep's first part, the blocks to read ([`Cage::plan_sweep`]).
    ///
    /// A minor collection looks only at blocks allocated in since the last.
    pub(crate) fn plan_sweep(&mut self, minor: bool) -> SweepPlan {
        self.cage.plan_sweep(minor)
    }

    /// The maps, for sweeping the plan's blocks on other threads.
    #[must_use]
    pub(crate) fn sweeper(&self) -> Sweeper {
        self.cage.sweeper()
    }

    /// A sweep's last part, freeing the runs no live object marked, reading nothing.
    pub(crate) fn finish_sweep(&mut self, minor: bool, plan: &SweepPlan) {
        self.cage
            .finish_sweep(minor, plan, |_| unreachable!("a run owns nothing"));
    }

    /// Granules taken since the engine was last charged, charged now.
    ///
    /// Runs count toward the next collection as objects do.
    #[inline]
    pub(crate) fn charge(&mut self) -> u64 {
        self.cage.charge()
    }

    /// Whether [`Runs::charge`] has anything to charge.
    #[inline]
    #[must_use]
    pub(crate) fn owes(&self) -> bool {
        self.cage.owes()
    }

    /// Bytes the runs hold, lines live at the last sweep plus what came since.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        self.cage.memory()
    }

    /// Bytes in the lines live at the last sweep ([`Cage::live_bytes`]).
    #[must_use]
    pub(crate) fn live_bytes(&self) -> usize {
        self.cage.live_bytes()
    }

    /// Where the blocks are ([`Cage::block_report`]).
    #[must_use]
    pub(crate) fn block_report(&self) -> [usize; 3] {
        self.cage.block_report()
    }
}

impl Default for Runs {
    fn default() -> Self {
        Self::new()
    }
}

/// The runs of the objects in the cage `place` is in, from that cage's header.
///
/// # Panics
/// Where `place` is not in a cage that has runs, something detached from the heap, an object still
/// on the Rust stack, asking to grow a run, which must be placed first.
#[inline]
pub(crate) fn runs_of(place: *const u8) -> NonNull<Runs> {
    let header =
        cage::header_of(place).expect("a run grown for something not in the heap: place it first");
    // SAFETY: a live cage's header, written when the cage was made.
    NonNull::new(unsafe { (*header).runs }).expect("a cage without runs grew a run")
}

/// The runs, owned and made once, reached only through the object cage header's pointer.
///
/// So no reference to them is ever held across another's use.
pub(crate) struct RunsHeap(NonNull<Runs>);

impl RunsHeap {
    /// A heap of runs of its own.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses the cage's address space ([`Cage::try_new`]).
    #[must_use]
    pub(crate) fn try_new() -> Option<Self> {
        Some(Self(NonNull::from(Box::leak(Box::new(Runs::try_new()?)))))
    }

    /// The pointer an object cage's header keeps.
    #[must_use]
    pub(crate) fn pointer(&self) -> *mut Runs {
        self.0.as_ptr()
    }

    /// Marks the run `values` is the first value of, from any marking thread.
    ///
    /// The one shared use of the runs, while nothing allocates one.
    #[inline]
    pub(crate) fn mark(&self, values: *const Value) {
        // SAFETY: made from a leaked box in `new`, freed only in `drop`. While the collector marks,
        // nothing holds the runs mutably, nothing allocates, and a mark is an atomic write.
        unsafe { self.0.as_ref() }.mark(values);
    }

    /// The runs, for as long as `f` runs.
    #[inline]
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Runs) -> R) -> R {
        // SAFETY: made from a leaked box in `new`, freed only in `drop`. Every use is one of these
        // scopes or an object's growth through `runs_of`, and none of them calls the other.
        f(unsafe { &mut *self.0.as_ptr() })
    }
}

impl Default for RunsHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RunsHeap {
    fn drop(&mut self) {
        // SAFETY: the box `new` leaked, freed once, after everything that held runs is gone.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

impl std::fmt::Debug for RunsHeap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunsHeap")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_at_its_widest_asks_for_more_than_any_cell() {
        assert_eq!(granules(u64::from(u32::MAX)), u32::MAX);
        assert_eq!(granules(3 | 8 << 32), 9);
    }

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn runs_live_while_marked_and_the_empty_ones_are_not_held() {
        let heap = RunsHeap::new();
        heap.with(|runs| {
            let kept = runs.alloc(3 | 8 << 32);
            let lost = runs.alloc(5);
            assert!(runs.holds(kept.as_ptr()) && runs.holds(lost.as_ptr()));
            assert!(!runs.holds(super::super::values::Values::EMPTY.pointer.as_ptr()));
            runs.mark(kept.as_ptr());
            runs.mark(super::super::values::Values::EMPTY.pointer.as_ptr());
            let mut plan = runs.plan_sweep(false);
            plan.sweep_alone(runs.sweeper());
            runs.finish_sweep(false, &plan);
            assert_eq!(
                // SAFETY: the kept run's header, one word before its first value.
                unsafe { kept.as_ptr().cast::<u64>().sub(1).read() },
                3 | 8 << 32
            );
        });
    }
}
