// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Regular expressions as machine code.
//!
//! A forward pattern's [`Program`] is compiled once per subject width. [`Code::run`] tries
//! positions up to [`Search::last`]. A class it cannot settle calls [`Search::one_step`], and full
//! stacks answer [`OUT_OF_SPACE`].

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
mod emit;
#[cfg(target_arch = "aarch64")]
mod emit_arm64;
#[cfg(target_arch = "x86_64")]
mod emit_x64;

mod program;
#[doc(inline)]
pub use program::{
    Assertion, Atom, Code, Drain, FAST_GLOBAL, FAST_GROUPS_SHIFT, FAST_LONG, FAST_PLAIN,
    FAST_SCANS, FAST_SPAN, FAST_SWEEPS, FAST_UNICODE, Fast, Guard, LAST_KEPT, LastMatch,
    MAX_BEHIND, Mode, NO_MATCH, NO_STEP, NO_TARGET, OUT_OF_SPACE, Op, Park, Program, STEP_CHUNK,
    STEP_ERROR, STEP_FAILED, Search, TOO_LONG, UNSET, Width, compile,
};
pub(crate) use program::{
    FAST_CONTEXT, FAST_DATA, FAST_ENTRY, FAST_FOLDS_EQUAL, FAST_LEAST, FAST_MODE, FAST_ONE_STEP,
    FAST_SIZE, LAST_GROUP_COUNT, LAST_GROUPS, LAST_INPUT, LAST_LAST_GROUP, LAST_SPAN, LAST_SUBJECT,
    SEARCH_CONTEXT, SEARCH_FOLDS_EQUAL, SEARCH_LAST, SEARCH_LEN, SEARCH_MODE, SEARCH_ONE_STEP,
    SEARCH_REGISTERS, SEARCH_START, SEARCH_STEPS, SEARCH_UNITS,
};
