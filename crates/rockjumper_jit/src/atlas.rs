// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where every compiled body was put, so a profiler can name a program counter.
//!
//! Filled only after [`begin`] is called.

mod regions;
#[doc(inline)]
pub use regions::{
    GC, Marked, Region, begin, forget_range, generation, live_at, note, note_body, note_inside,
    ops_wanted, regions, state, wanted,
};
pub(crate) use regions::{forget, ops_by_body};
