// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The most bytes four-byte object fields could save, counted only where asked.

use super::cage::WINDOWS;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Other,
    Objects,
    Runs,
}

/// Cell bytes, without free hole ends, line rounding and off-cage allocations.
///
/// Fixed runs have unknown ownership, generator frames count in their spill bound, and dynamic runs
/// are no spills under `Slots::grow`'s contract.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) struct FieldPayload {
    /// Every cell's bytes.
    pub cell_bytes: u64,
    /// How many object records.
    pub object_cells: u64,
    /// The records' heads, in bytes.
    pub object_header_bytes: u64,
    /// The records' slots, in bytes.
    pub object_slot_bytes: u64,
    /// The most a four-byte slot could save of the records.
    pub object_saving_bound_bytes: u64,
    /// How many runs of a fixed length.
    pub fixed_run_cells: u64,
    /// Their headers, in bytes.
    pub fixed_run_header_bytes: u64,
    /// Their slots, in bytes.
    pub fixed_run_slot_bytes: u64,
    /// The most a four-byte slot could save of them.
    pub fixed_run_saving_bound_bytes: u64,
    /// How many runs with room past their length.
    pub dynamic_run_cells: u64,
    /// Their headers, in bytes.
    pub dynamic_run_header_bytes: u64,
    /// Their slots, in bytes.
    pub dynamic_run_slot_bytes: u64,
    /// How many large runs, counted before their header is written.
    pub unknown_run_cells: u64,
    /// Their bytes.
    pub unknown_run_cell_bytes: u64,
    /// The most a four-byte slot could save of them.
    pub unknown_run_saving_bound_bytes: u64,
    /// Bytes of cells that could not be classified.
    pub unclassified_cell_bytes: u64,
    /// The same bytes, all counted as a possible saving.
    pub unclassified_saving_bound_bytes: u64,
}

impl FieldPayload {
    /// Every slot optimistically four bytes, with the header and eight-byte rounding counted.
    ///
    /// `count` records of `granules`, `head` of them their head's, five for a full record, four for
    /// a compact one.
    pub(crate) fn object(&mut self, granules: u32, head: u32, count: u64) {
        let slots = u64::from(granules - head);
        self.cell_bytes += u64::from(granules) * 8 * count;
        self.object_cells += count;
        self.object_header_bytes += u64::from(head) * 8 * count;
        self.object_slot_bytes += slots * 8 * count;
        self.object_saving_bound_bytes += (slots / 2) * 8 * count;
    }

    pub(crate) fn run(&mut self, granules: u32, head: u64) {
        let slots = u64::from(granules - 1);
        self.cell_bytes += u64::from(granules) * 8;
        if head >> 32 == 0 {
            self.fixed_run_cells += 1;
            self.fixed_run_header_bytes += 8;
            self.fixed_run_slot_bytes += slots * 8;
            self.fixed_run_saving_bound_bytes += (slots / 2) * 8;
        } else {
            self.dynamic_run_cells += 1;
            self.dynamic_run_header_bytes += 8;
            self.dynamic_run_slot_bytes += slots * 8;
        }
    }

    /// Large runs, counted before their header is written.
    ///
    /// Their whole payload stays an unknown spill candidate, dynamic runs included.
    pub(crate) fn large_run(&mut self, granules: u32) {
        let bytes = u64::from(granules) * 8;
        self.cell_bytes += bytes;
        self.unknown_run_cells += 1;
        self.unknown_run_cell_bytes += bytes;
        self.unknown_run_saving_bound_bytes += u64::from((granules - 1) / 2) * 8;
    }

    pub(crate) fn unclassified(&mut self, bytes: u64) {
        self.cell_bytes += bytes;
        self.unclassified_cell_bytes += bytes;
        // A bad interval never lowers the optimiztic bound. It also prevents a clean gate.
        self.unclassified_saving_bound_bytes += bytes;
    }
}

#[derive(Debug)]
pub(crate) struct Audit {
    pub kind: Kind,
    // Independent of Cage::open, noting a hole moves open, shrinking does not undo issuance.
    pub cursors: [u32; WINDOWS],
    pub issued: FieldPayload,
}

impl Audit {
    pub(crate) fn new(kind: Kind) -> Self {
        Self {
            kind,
            cursors: [u32::MAX; WINDOWS],
            issued: FieldPayload::default(),
        }
    }
}
