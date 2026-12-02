// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Register allocation, a linear scan over live ranges split where a register stops being free.
//!
//! Where none is free, the range whose uses weigh least loses it. Each instruction has four
//! positions.
//!
//! | position | what happens there |
//! |---|---|
//! | `4i` | the gap, where the allocator's moves are |
//! | `4i + 1` | the instruction reads its inputs |
//! | `4i + 2` | a call it makes destroys the caller-saved registers |
//! | `4i + 3` | it writes its answer, and its exit may still read what it read before |

mod forward;

mod scan;
#[cfg(test)]
use scan::calls;
pub(crate) use scan::{
    Allocation, Instr, Loc, Move, Numbering, Registers, Source, Taken, allocate, may_call, reads,
    verify, writes,
};
use scan::{Blocked, Range, hints};
