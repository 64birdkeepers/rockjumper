// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The JIT compiler, machine code written while the program runs.
//!
//! The engine builds a graph ([`opt::graph`]) from bytecode and feedback. This crate optimizes it
//! ([`opt`]) and lowers it to arm64 or x86-64 ([`backend`]). What both sides agree on is written
//! down in [`abi`] and [`layout`].
#![expect(
    unsafe_code,
    reason = "this crate writes machine code into executable memory and runs it"
)]
// [`jit_abi`] is a declarative attribute macro (RFC 3697).
#![feature(macro_attr)]

pub mod abi;
pub mod atlas;
pub mod backend;
mod generated;
pub mod layout;
mod native;
pub mod opt;
mod policy;
mod refusal;
pub mod regexp;
#[doc(inline)]
pub use native::{
    CodeArena, Executable, Returned, TRAP, arm64, features, memory, patch, vector, vector_arm64,
    vector_x64, x64,
};
#[doc(inline)]
pub use policy::{CompilationTier, fast_inline, fast_takes};
#[doc(inline)]
pub use refusal::Refusal;

mod switches;
#[doc(inline)]
pub use switches::{
    GRANTABLE, SWITCHES, Switch, Takes as SwitchTakes, env, env_text, grant, switch,
};
