// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cells of one kind in a cage, the [`Arena`] interface over [`Cage`].
//!
//! Allocation bumps a cursor through a hole, and the sweep reads a dead cell only where it owns
//! something outside the cage ([`Cells::own`]), leaving it its vacant form ([`Vacant`]). A kind may
//! be unsized ([`Cell`]), and one generated code allocates states its size in its first word
//! ([`Cells::set_sized_by`]).
//!
//! [`Arena`]: super::arena::Arena

use std::marker::PhantomData;

use super::arena::{Id, Vacant, Where};
use super::cage::{Cage, GRANULE, SweepPlan, Sweeper};

/// A kind of cell, its size in granules, and how to reach it.
///
/// A sized kind is a thin pointer. A kind with a tail, a scope's values, reads the tail's length
/// from its header, so its fat pointer covers the cell and nothing past it.
pub(crate) trait Cell: Vacant {
    /// Granules the cell beginning at `address` takes.
    ///
    /// # Safety
    /// `address` is where a live cell of this kind begins.
    unsafe fn granules_at(address: *const u8) -> u32;

    /// The cell beginning at `address`.
    ///
    /// # Safety
    /// As [`Cell::granules_at`].
    unsafe fn at(address: *mut u8) -> *mut Self;
}

/// Cells of `T`, see the module.
pub(crate) struct Cells<T: ?Sized + Cell> {
    cage: Cage,
    /// How many cells hold something, marked at the last sweep, or made since.
    live: u32,
    /// The marks before a minor collection marked, where the remembered set's verifier asked.
    old_marks: Option<Vec<u64>>,
    kind: PhantomData<T>,
}

/// What a guard checks where anything is watching, as the arena's does.
macro_rules! guard {
    ($cells:expr, $id:expr) => {
        #[cfg(any(debug_assertions, feature = "arena-guard"))]
        assert!(
            $cells.holds($id),
            "{:?} does not point at a live {}",
            $id,
            std::any::type_name::<T>()
        );
    };
}

impl<T: ?Sized + Cell> Cells<T> {
    /// Cells in a cage of their own, allocated only by Rust at first.
    ///
    /// Until [`Cells::set_sized_by`] says how generated code's cells give their size.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses the cage's address space ([`Cage::try_new`]).
    pub(crate) fn try_new() -> Option<Self> {
        Some(Self {
            cage: Cage::try_new()?,
            live: 0,
            old_marks: None,
            kind: PhantomData,
        })
    }

    #[inline]
    /// What tells a cell made from now on from one made before ([`Fresh`]).
    ///
    /// [`Fresh`]: super::cage::Fresh
    pub(crate) fn fresh_since_now(&self) -> super::cage::Fresh {
        self.cage.fresh_since_now()
    }

    /// Where the cage begins, a cell's address is this and its handle ([`Cells::at_in`]).
    pub(crate) fn base(&self) -> *mut u8 {
        self.cage.base()
    }

    /// The cell `id` names in the cage at `base`, for the builder's thread.
    ///
    /// # Safety
    /// `base` is a cage's of `T` and `id` a live cell's in it.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) unsafe fn at_in(base: *mut u8, id: Id<T>) -> *mut T {
        // SAFETY: the caller's. Every handle names a granule of the reservation.
        unsafe { T::at(base.add(id.raw() as usize * GRANULE)) }
    }

    fn at(&self, id: Id<T>) -> *mut T {
        // SAFETY: every caller has a live cell's handle (a guard, `holds`, or the allocation that
        // just made it).
        unsafe { T::at(self.cage.address(id.raw())) }
    }

    /// A fresh cell of `granules` for a kind that writes itself in place.
    ///
    /// Answers its handle and address. The caller writes the whole cell before any read, and calls
    /// [`Cells::own`] if it owns something outside the cage.
    ///
    /// # Panics
    /// Where the cage is full.
    #[inline]
    pub(crate) fn alloc_raw(&mut self, granules: u32) -> (Id<T>, *mut u8) {
        let handle = self
            .cage
            .alloc(granules)
            .unwrap_or_else(|| crate::heap::out_of_memory("the objects' cage"));
        self.live += 1;
        (Id::from_raw(handle), self.cage.address(handle))
    }

    /// The same in window `window` ([`Cage::alloc_in`]), a compact record's.
    pub(crate) fn alloc_raw_in(&mut self, window: usize, granules: u32) -> (Id<T>, *mut u8) {
        let handle = self
            .cage
            .alloc_in(window, granules)
            .unwrap_or_else(|| crate::heap::out_of_memory("the objects' cage"));
        self.live += 1;
        (Id::from_raw(handle), self.cage.address(handle))
    }

    /// Whether there is anything to charge ([`Cells::charge_granules`]).
    #[inline]
    #[must_use]
    pub(crate) fn owes(&self) -> bool {
        self.cage.owes()
    }

    /// See [`Cage::rearm`].
    ///
    /// [`Cage::rearm`]: super::cage::Cage::rearm
    pub(crate) fn rearm(&mut self) {
        self.cage.rearm();
    }

    /// Tells the cells where their runs are, see [`runs::runs_of`].
    ///
    /// [`runs::runs_of`]: super::runs::runs_of
    pub(crate) fn set_runs(&mut self, runs: *mut super::runs::Runs) {
        // SAFETY: the header, which only this thread touches.
        unsafe { (*self.cage.header()).runs = runs };
    }

    /// Says where the watched objects' registry is, for a slot write to fire.
    pub(crate) fn set_watches(&mut self, watches: *mut super::watch::Watches) {
        // SAFETY: the header, which only this thread touches.
        unsafe { (*self.cage.header()).watches = watches };
    }

    /// A fresh cell of `granules` by the bump alone, for a dispatch chain handler.
    ///
    /// `None` where the hole is spent. As [`Cells::alloc_raw`] otherwise.
    #[inline]
    pub(crate) fn alloc_raw_reused(&mut self, granules: u32) -> Option<(Id<T>, *mut u8)> {
        let handle = self.cage.try_bump(granules)?;
        self.live += 1;
        Some((Id::from_raw(handle), self.cage.address(handle)))
    }

    /// Says that cells here are made in a window per size ([`Cage::set_classes`]).
    ///
    /// As generated code allocates, by the window of the size it writes.
    pub(crate) fn set_classes(&mut self) {
        self.cage.set_classes();
    }

    /// Says how big a cell generated code makes here is, from its first word.
    ///
    /// Generated code's unsized cells are as long as their header says ([`Cage::set_sized_by`]).
    pub(crate) fn set_sized_by(&mut self, size: super::cage::Sizing) {
        self.cage.set_sized_by(size);
    }

    /// The granules taken since the engine was last charged, whole holes ([`Cage::charge`]).
    #[inline]
    pub(crate) fn charge_granules(&mut self) -> u64 {
        self.cage.charge()
    }

    /// Whether the hole generated code bumps through has room for a cell of `granules`.
    #[must_use]
    pub(crate) fn has_room_for(&self, granules: u32) -> bool {
        self.cage.has_room_for(granules)
    }

    /// The same of window `window`.
    pub(crate) fn has_room_in(&self, window: usize, granules: u32) -> bool {
        self.cage.has_room_in(window, granules)
    }

    /// A new hole with room for a cell of `granules`, for generated code.
    ///
    /// Asked when its hole is spent, the cursor at the start. `false` where the cage is full.
    pub(crate) fn refill_for(&mut self, granules: u32) -> bool {
        self.cage.next_hole(granules)
    }

    /// The same for window `window`.
    pub(crate) fn refill_in(&mut self, window: usize, granules: u32) -> bool {
        self.cage.next_hole_in(window, granules)
    }

    /// How many holes the cells' windows took, and their granules.
    #[must_use]
    pub(crate) fn holes_taken(&self) -> (u64, u64) {
        self.cage.holes_taken()
    }

    /// How many granules the blocks in use hold.
    #[must_use]
    pub(crate) fn room_granules(&self) -> u64 {
        u64::from(self.cage.used_blocks()) * u64::from(super::cage::BLOCK_GRANULES)
    }

    /// Gives cells generated code made since the last collection their start bits.
    ///
    /// See [`Cage::note_holes_of`]. An address is one inside a cell, as [`Cells::containing`] takes
    /// it.
    pub(crate) fn note_holes_of(
        &mut self,
        handles: impl IntoIterator<Item = u32>,
        addresses: impl IntoIterator<Item = usize>,
    ) {
        let base = self.cage.base() as usize;
        let from_addresses = addresses
            .into_iter()
            .filter(|&address| address.wrapping_sub(base) < super::cage::CAGE)
            .map(|address| ((address - base) / GRANULE) as u32);
        let handles: Vec<u32> = handles.into_iter().chain(from_addresses).collect();
        self.cage.note_holes_of(handles);
    }

    /// Gives every cell in these cells' holes its start bit.
    ///
    /// Before any of them changes its size in place, see [`Cage::note_holes_holding`].
    pub(crate) fn note_holes_holding(&mut self, cells: impl IntoIterator<Item = Id<T>>) {
        self.cage.note_holes_holding(cells.into_iter().map(Id::raw));
    }

    /// Notes that a cell owns something outside the cage, for the sweep to tell.
    #[inline]
    pub(crate) fn own(&mut self, id: Id<T>) {
        self.cage.own(id.raw());
    }

    /// The value in a cell.
    ///
    /// # Panics
    /// In a guarded build, where the handle names no live cell.
    #[inline]
    #[must_use]
    pub(crate) fn get(&self, id: Id<T>) -> &T {
        guard!(self, id);
        // SAFETY: a live cell holds a `T`, and a dead one the vacated form of one. Every handle a
        // cage hands out names a granule of the reservation, which stays mapped for its life.
        unsafe { &*self.at(id) }
    }

    /// A cell's value to change, the cell remembered as written where old.
    ///
    /// # Panics
    /// As [`Cells::get`].
    #[inline]
    pub(crate) fn get_mut(&mut self, id: Id<T>) -> &mut T {
        guard!(self, id);
        self.cage.remember(id.raw());
        // SAFETY: as in `get`, and exclusively, `&mut self` is the only way to a cell.
        unsafe { &mut *self.at(id) }
    }

    /// Remembers a cell as written without handing it out, for its side table.
    #[inline]
    pub(crate) fn remember(&mut self, id: Id<T>) {
        guard!(self, id);
        self.cage.remember(id.raw());
    }

    /// The value in a cell, or `None` where there is none.
    #[inline]
    #[must_use]
    pub(crate) fn try_get(&self, id: Id<T>) -> Option<&T> {
        // SAFETY: as in `get`, for a cell the cage has.
        self.holds(id).then(|| unsafe { &*self.at(id) })
    }

    /// The handle of the cell at `raw`, if a live one begins there.
    ///
    /// The way from an outside number, a profiler's sample, to a readable handle.
    #[inline]
    #[must_use]
    pub(crate) fn id_of(&self, raw: u32) -> Option<Id<T>> {
        let id = Id::from_raw(raw);
        self.holds(id).then_some(id)
    }

    /// Whether a handle names a live cell.
    #[inline]
    #[must_use]
    pub(crate) fn holds(&self, id: Id<T>) -> bool {
        id.is_some() && self.cage.is_cell(id.raw())
    }

    /// Marks a cell, from any of the marking threads. Answers whether it was marked already.
    #[inline]
    pub(crate) fn mark(&self, id: Id<T>) -> bool {
        // Most cells a minor reaches are old and marked, their sizes not worth a read.
        // SAFETY: a handle the tracer found is a live cell's.
        let granules = || unsafe { T::granules_at(self.cage.address(id.raw())) };
        self.cage.mark_sized(id.raw(), granules)
    }

    /// Whether a cell is marked.
    #[inline]
    #[must_use]
    pub(crate) fn is_marked(&self, id: Id<T>) -> bool {
        self.cage.is_marked(id.raw())
    }

    /// The cells as a marking on other threads sees them ([`Cage::cycle_view`]).
    #[must_use]
    pub(crate) fn cycle_view(&self) -> super::cage::CycleView {
        self.cage.cycle_view()
    }

    /// Whether a cell was old when the cycle under way began ([`Cage::is_old`]).
    #[inline]
    #[must_use]
    pub(crate) fn is_old(&self, id: Id<T>) -> bool {
        self.cage.is_old(id.raw())
    }

    /// Forgets one cell's mark.
    #[inline]
    pub(crate) fn unmark(&mut self, id: Id<T>) {
        self.cage.unmark(id.raw());
    }

    /// Clears every mark, for a major collection.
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

    /// The remembered set, live cells over lines written since the last collection.
    ///
    /// By [`Cells::get_mut`] or generated code, whose children a minor collection must see.
    pub(crate) fn old_dirty(&mut self) -> Vec<Id<T>> {
        self.cage
            .dirty_cells()
            .into_iter()
            .map(Id::from_raw)
            .collect()
    }

    /// Frees what marking did not reach, telling `dropped` of each and leaving the vacated form.
    ///
    /// The sweep's three parts on this thread alone. Answers how many died.
    #[cfg(test)]
    pub(crate) fn sweep(&mut self, dropped: impl FnMut(Id<T>, &T)) -> u32 {
        let mut plan = self.plan_sweep(false);
        plan.sweep_alone(self.sweeper());
        self.finish_sweep(false, &plan, dropped)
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

    /// A sweep's first part, the blocks to read, as [`Cage::plan_sweep`] names them.
    ///
    /// A minor sweep looks only at blocks allocated in since the last one.
    pub(crate) fn plan_sweep(&mut self, minor: bool) -> SweepPlan {
        self.cage.plan_sweep(minor)
    }

    /// The maps, for sweeping the plan's blocks on other threads.
    #[must_use]
    pub(crate) fn sweeper(&self) -> Sweeper {
        self.cage.sweeper()
    }

    /// A sweep's last part, each dead owner handed to `dropped` and left vacant.
    ///
    /// Minor and major alike, since the marks decide and minor marks are sticky. Answers how many
    /// died.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn finish_sweep(
        &mut self,
        minor: bool,
        plan: &SweepPlan,
        mut dropped: impl FnMut(Id<T>, &T),
    ) -> u32 {
        let cage = &mut self.cage;
        let base = cage.base();
        // Only the dead owners are handed over, every other dead cell is left unread.
        let swept = cage.finish_sweep(minor, plan, |handle| {
            // SAFETY: a dead cell of this cage's, which holds a `T`. Vacated once here.
            let value = unsafe { &mut *T::at(base.add(handle as usize * GRANULE)) };
            dropped(Id::from_raw(handle), value);
            value.vacate();
        });
        self.live = cage.population() as u32;
        swept.dead
    }

    /// The cell an address falls in, if it falls in one, see [`Cage::covering`].
    #[must_use]
    pub(crate) fn containing(&self, address: usize) -> Option<Id<T>> {
        // SAFETY: `covering` asks only of a cell's start.
        self.cage
            .covering(address, |start| unsafe {
                T::granules_at(self.cage.address(start))
            })
            .map(Id::from_raw)
    }

    /// Every live cell's handle.
    pub(crate) fn ids(&self) -> impl Iterator<Item = Id<T>> + '_ {
        self.cage.cells().map(Id::from_raw)
    }

    /// Where the cage is and how far apart handles are, for generated code.
    #[must_use]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the arena's answer, which is none for a slab that may still move"
    )]
    pub(crate) fn addresses(&self) -> Option<Where> {
        Some(Where {
            base: self.cage.base() as usize,
            stride: GRANULE,
            value: 0,
        })
    }

    /// The cage's base address, which tests compare addresses against.
    #[must_use]
    pub(crate) fn cage_base(&self) -> usize {
        self.cage.base().addr()
    }

    /// The cage never moves, nothing to pin.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        clippy::unused_self,
        reason = "the arena's call, which the cells answer without needing themselves"
    )]
    pub(crate) fn pin_now(&mut self, _bytes: usize) -> bool {
        true
    }

    /// Live cells.
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        self.live as usize
    }

    /// Live cells, as the arena counts them.
    #[must_use]
    pub(crate) const fn live(&self) -> u32 {
        self.live
    }

    /// Bytes the cells hold, lines live at the last sweep plus what came since.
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

    /// Whether a cell is live, young, dirty or marked, for the stress run's messages.
    ///
    /// A cage has no young map, so young means unmarked.
    #[must_use]
    pub(crate) fn probe(&self, id: Id<T>) -> (bool, bool, bool, bool) {
        let marked = self.is_marked(id);
        let young = self
            .old_marks
            .as_ref()
            .map_or(!marked, |old| !Cage::was_marked(old, id.raw()));
        (self.holds(id), young, false, marked)
    }

    /// Keeps the marks before a minor collection marks, for the remembered set's verifier.
    ///
    /// So [`Cells::probe`] says which cells were young.
    pub(crate) fn keep_old_marks(&mut self) {
        self.old_marks = Some(self.cage.marks_snapshot());
    }

    /// Lets go of what [`Cells::keep_old_marks`] kept.
    pub(crate) fn forget_old_marks(&mut self) {
        self.old_marks = None;
    }
}

impl<T: ?Sized + Cell> Default for Cells<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized + Cell> std::ops::Index<Id<T>> for Cells<T> {
    type Output = T;
    fn index(&self, index: Id<T>) -> &T {
        self.get(index)
    }
}

impl<T: ?Sized + Cell> std::ops::IndexMut<Id<T>> for Cells<T> {
    fn index_mut(&mut self, index: Id<T>) -> &mut T {
        self.get_mut(index)
    }
}

impl<T: ?Sized + Cell> Drop for Cells<T> {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn drop(&mut self) {
        // Every live cell's value is dropped. A dead one owns nothing.
        let cells: Vec<u32> = self.cage.cells().collect();
        for handle in cells {
            // SAFETY: a cell of this cage's holding a `T`, dropped once, before the cage unmaps.
            unsafe { std::ptr::drop_in_place(T::at(self.cage.address(handle))) };
        }
    }
}

impl<T: ?Sized + Cell> std::fmt::Debug for Cells<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cells")
            .field("live", &self.live)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Thing(u64, Vec<u32>);

    impl Vacant for Thing {
        fn vacate(&mut self) {
            self.1 = Vec::new();
        }
    }

    thread_local! {
        /// How often this thread read a thing's size.
        static SIZED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    impl Cell for Thing {
        unsafe fn granules_at(_: *const u8) -> u32 {
            SIZED.set(SIZED.get() + 1);
            GRANULES
        }
        unsafe fn at(address: *mut u8) -> *mut Self {
            address.cast()
        }
    }

    const GRANULES: u32 = size_of::<Thing>().div_ceil(GRANULE) as u32;

    /// A thing in a cell of its own, noted an owner where it is one.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, a thing's alignment"
    )]
    fn alloc(cells: &mut Cells<Thing>, value: Thing) -> Id<Thing> {
        let owns = !value.1.is_empty();
        let (id, address) = cells.alloc_raw(GRANULES);
        // SAFETY: a fresh cell of a thing's size, aligned to a granule, which is its alignment.
        unsafe { address.cast::<Thing>().write(value) };
        if owns {
            cells.own(id);
        }
        id
    }

    #[test]
    fn cells_hold_their_values_and_the_sweep_frees_the_unmarked() {
        let mut cells: Cells<Thing> = Cells::new();
        let ids: Vec<Id<Thing>> = (0..1000)
            .map(|n| {
                alloc(
                    &mut cells,
                    Thing(
                        n,
                        if n % 2 == 0 {
                            vec![n as u32]
                        } else {
                            Vec::new()
                        },
                    ),
                )
            })
            .collect();
        for (n, &id) in ids.iter().enumerate() {
            assert_eq!(cells.get(id).0, n as u64);
        }
        for (n, &id) in ids.iter().enumerate() {
            if n % 3 == 0 {
                cells.mark(id);
            }
        }
        let mut dropped = 0;
        let dead = cells.sweep(|_, _| dropped += 1);
        assert_eq!(dead, 666);
        assert_eq!(
            dropped,
            (0..1000).filter(|n| n % 3 != 0 && n % 2 == 0).count(),
            "only the dead owners are read"
        );
        assert_eq!(cells.len(), 334);
        for (n, &id) in ids.iter().enumerate() {
            assert_eq!(cells.holds(id), n % 3 == 0);
        }
        assert_eq!(cells.ids().count(), 334);
    }

    #[test]
    fn a_marked_cell_answers_marked_without_its_size_read() {
        let mut cells: Cells<Thing> = Cells::new();
        let id = alloc(&mut cells, Thing(1, Vec::new()));
        let before = SIZED.get();
        assert!(!cells.mark(id), "the first mark claims the cell");
        assert_eq!(SIZED.get(), before + 1, "its lines are marked by its size");
        assert!(cells.mark(id), "a second mark finds it marked");
        assert_eq!(SIZED.get(), before + 1, "a marked cell is not read");
        cells.sweep(|_, _| {});
        assert!(cells.holds(id), "the cell its first mark claimed lives");
    }

    #[test]
    fn a_written_old_cell_is_remembered() {
        let mut cells: Cells<Thing> = Cells::new();
        let old = alloc(&mut cells, Thing(1, Vec::new()));
        cells.mark(old);
        cells.sweep(|_, _| {});
        let young = alloc(&mut cells, Thing(2, Vec::new()));
        cells.get_mut(old).0 = 3;
        let dirty = cells.old_dirty();
        assert!(dirty.contains(&old));
        assert!(
            !dirty.contains(&young),
            "an unmarked cell is traced from its referrers, not remembered"
        );
    }
}
