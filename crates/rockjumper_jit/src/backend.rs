// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compiler's backend, machine frames, the calling convention and deoptimization.

mod alloc;
pub(crate) mod convention;
#[cfg(not(target_arch = "x86_64"))]
mod convention_arm64;
#[cfg(target_arch = "x86_64")]
mod convention_x64;
mod frame;
mod layout;
pub(crate) mod lower;
pub mod positions;
mod select;
pub(crate) mod thunks;
#[cfg(target_arch = "aarch64")]
mod thunks_arm64;
#[cfg(target_arch = "x86_64")]
mod thunks_x64;

pub(crate) use frame::Packer;
#[doc(inline)]
pub use frame::{Frame, Words};
#[doc(inline)]
pub use lower::{
    BIGINT_OPERATORS, Compiled, Exit, ExitNotes, Kind, Location, OpCounts, Reason, Runtime,
    Virtual, counting_keyed, counting_ops,
};
#[doc(inline)]
pub use thunks::{
    AsyncBegin, AsyncBody, AsyncCallBegin, AsyncCallEnd, AsyncEnd, Called, Deoptimize, Enter, Jobs,
    JobsDone, JobsNext, JobsResumed, REGISTER_WORDS,
};

mod compile;
#[cfg(test)]
use compile::Host;
pub(crate) use compile::RUNTIME_REGISTERS;
#[doc(inline)]
pub use compile::{
    JOBS_AHEAD, WASM_PARAMS, adapter_thunk, async_call_thunk, async_plain_thunk, bound_call_thunk,
    compile, deopt_thunk, enter_thunk, jobs_thunk,
};
