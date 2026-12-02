// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine in a page, a shell with a debugger and test262, for `wasm32-unknown-unknown`.
#![cfg(all(target_family = "wasm", target_os = "unknown"))]

mod abi;
mod command;
mod debugger;
mod json;
mod probe;
mod remote;
mod shell;
mod test262;

#[doc(inline)]
pub use abi::{probe, shell_start, shell_turn, test262_run};
