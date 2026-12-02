// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compiled patterns regular expressions share.
//!
//! One immutable compile serves every expression of the same source and flags, so a literal in a
//! loop makes only an object per turn. A major collection marks the patterns named and
//! [`Patterns::sweep`] frees the rest, and an index stays unused until then.

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::RegExpData;

/// See the module.
#[derive(Default)]
pub(crate) struct Patterns {
    entries: Vec<Option<Rc<RegExpData>>>,
    /// One bit per entry, reached by the major collection under way.
    ///
    /// Atomic, since several threads mark and plain writes could lose bits, freeing a pattern still
    /// named (`engine::Marking`).
    marks: Vec<AtomicU64>,
    free: Vec<u32>,
    /// Each entry's cells for compiled JavaScript (`RegExpData::fast`), by index, null when vacant.
    ///
    /// What `World::regexp_cells` points at, republished whenever this moves.
    cells: Vec<*const [rockjumper_jit::regexp::Fast; 2]>,
}

impl Patterns {
    /// Files a compiled pattern, answering its index.
    pub(crate) fn insert(&mut self, data: Rc<RegExpData>) -> u32 {
        let cell = data
            .fast
            .as_ptr()
            .cast::<[rockjumper_jit::regexp::Fast; 2]>();
        if let Some(index) = self.free.pop() {
            self.entries[index as usize] = Some(data);
            self.cells[index as usize] = cell;
            return index;
        }
        self.entries.push(Some(data));
        self.cells.push(cell);
        if self.entries.len() > self.marks.len() * 64 {
            self.marks.push(AtomicU64::new(0));
        }
        (self.entries.len() - 1) as u32
    }

    /// The pattern at `index`, by a bounds check and a load inlined into the caller.
    ///
    /// # Panics
    /// Where the entry is vacant, an index no live expression can hold.
    #[inline(always)]
    #[must_use]
    pub(crate) fn get(&self, index: u32) -> &Rc<RegExpData> {
        match self.entries.get(index as usize) {
            Some(Some(data)) => data,
            _ => vacant(index),
        }
    }

    /// Marks an entry reached, answering whether for the first time, when it must be traced.
    ///
    /// Safe from any marking thread.
    #[inline]
    /// The entry at `index`, `None` where it is vacant.
    #[must_use]
    pub(crate) fn try_get(&self, index: u32) -> Option<&Rc<RegExpData>> {
        self.entries.get(index as usize)?.as_ref()
    }

    pub(crate) fn mark(&self, index: u32) -> bool {
        !crate::heap::arena::claim(&self.marks[index as usize / 64], 1u64 << (index % 64))
    }

    /// Forgets every mark, which is where a major collection begins.
    pub(crate) fn clear_marks(&mut self) {
        for word in &mut self.marks {
            *word.get_mut() = 0;
        }
    }

    /// The marks as they are, for a heap verifier to put back.
    #[must_use]
    pub(crate) fn snapshot_marks(&self) -> Vec<u64> {
        self.marks
            .iter()
            .map(|word| word.load(Ordering::Relaxed))
            .collect()
    }

    /// Puts back what [`Patterns::snapshot_marks`] took.
    pub(crate) fn restore_marks(&mut self, snapshot: &[u64]) {
        for (word, &bits) in self.marks.iter_mut().zip(snapshot) {
            *word.get_mut() = bits;
        }
    }

    /// The entries marked now that were not in `snapshot`.
    #[must_use]
    pub(crate) fn marked_since(&self, snapshot: &[u64]) -> Vec<u32> {
        crate::heap::arena::marked_since(&self.marks, snapshot)
    }

    /// Frees every entry the major collection did not reach.
    pub(crate) fn sweep(&mut self) {
        for (index, entry) in self.entries.iter_mut().enumerate() {
            let reached = self.marks[index / 64].load(Ordering::Relaxed) >> (index % 64) & 1 != 0;
            if entry.is_some() && !reached {
                *entry = None;
                self.cells[index] = std::ptr::null();
                self.free.push(index as u32);
            }
        }
    }

    /// Where the cells are, for `World::regexp_cells`.
    #[must_use]
    pub(crate) fn cells(&self) -> *const *const [rockjumper_jit::regexp::Fast; 2] {
        self.cells.as_ptr()
    }

    /// How many entries hold a pattern, for the report.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.entries.len() - self.free.len()
    }
}

/// [`Patterns::get`] of an index no live expression holds.
#[cold]
#[inline(never)]
fn vacant(index: u32) -> ! {
    panic!("a live expression's pattern, not the vacant entry {index}")
}

impl std::fmt::Debug for Patterns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Patterns")
            .field("live", &self.len())
            .finish()
    }
}
