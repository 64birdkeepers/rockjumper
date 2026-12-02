// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compiler as the engine drives it.
//!
//! A body is compiled off the engine's thread ([`pool`]) once called `HOT` times, and a refusal
//! clears its `tierable` flag. Each body has an entry in a table compiled code indexes, installed
//! by one store. [`runtime::deoptimize`] rebuilds the interpreter's frame when code leaves, and a
//! body whose exit fires twice is compiled again. `ROCKJUMPER_JIT=0` switches it off.

pub(crate) mod build;
pub(crate) mod decode;
pub(crate) mod feedback;
pub(crate) mod frames;
#[cfg(target_arch = "aarch64")]
mod frames_arm64;
#[cfg(target_arch = "x86_64")]
mod frames_x64;
mod plan;
pub(crate) mod pool;
mod ring;
mod runtime;
#[cfg(any(debug_assertions, feature = "diagnostics"))]
#[cfg(feature = "interp-states")]
pub(crate) mod states;
pub(crate) mod view;

mod driver;
#[cfg(not(target_family = "wasm"))]
pub(crate) use driver::Body;
#[doc(inline)]
pub use driver::Counters;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) use driver::dump;
pub(crate) use driver::{
    Doorbell, Finished, Heat, IteratorKind, JOBS_DONE, JOBS_TERMINATED, Jit, KEEP_EXITS, Kept,
    LOOP_POLL, Ran, SharedArena, Slow, machine, note_code, reporting, tracing, tracing_deopts,
};
