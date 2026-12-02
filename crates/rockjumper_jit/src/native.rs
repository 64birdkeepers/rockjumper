// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The machines code is written for, arm64 and x64 assemblers and executable memory.
//!
//! Each assembler sits behind the [`machine::Machine`] trait the backend lowers through.

pub mod arm64;
pub mod features;
#[cfg(target_arch = "aarch64")]
mod features_arm64;
#[cfg(target_arch = "x86_64")]
mod features_x64;
pub(crate) mod machine;
/// arm64's machine, also the backend's on targets without a code generator (`wasm32`).
///
/// A build that compiles nothing never runs it.
#[cfg(not(target_arch = "x86_64"))]
pub(crate) mod machine_arm64;
#[cfg(target_arch = "x86_64")]
pub(crate) mod machine_x64;
pub mod memory;
pub mod vector;
pub mod vector_arm64;
pub mod vector_x64;
pub mod x64;

mod arena;
#[cfg(target_arch = "aarch64")]
#[doc(inline)]
pub use arena::TRAP;
#[cfg(not(target_arch = "aarch64"))]
#[doc(inline)]
pub use arena::TRAP;
#[doc(inline)]
pub use arena::{CodeArena, Executable, Returned, patch};
