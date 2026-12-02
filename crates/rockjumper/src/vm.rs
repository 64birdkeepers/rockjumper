// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The interpreter.
//!
//! A JavaScript call pushes a `Frame` and stays in the same loop, so running out of stack is a
//! `RangeError`, not a machine stack overflow. A throw finds the handler covering the instruction,
//! cuts the operand stack to its recorded depth and jumps, or pops to the caller.

pub(crate) mod threaded;

mod interpreter;
use interpreter::operand_kinds;
pub(crate) use interpreter::{
    MAX_NATIVE_DEPTH, Pending, PreparedCallback, Step, compiled_pattern, js_fmod, js_pow,
    js_remainder,
};
