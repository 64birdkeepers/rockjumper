// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The optimizing WebAssembly tier by budget (`ROCKJUMPER_WASM_OPT=tier` with a budget of one).
//!
//! Every body asks for the tier at its first call, finishes it in baseline code and runs optimized
//! code from the next, entries, crossings and table slots swapped under a running program, without
//! inlining, which `wasm_opt.rs` covers. A binary of its own, since the switches are read once per
//! process.
#![expect(
    unsafe_code,
    reason = "the switches are set before any engine of this binary reads the environment"
)]

/// Every test of this binary sets the same switches before it makes an engine.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn configure() {
    // SAFETY: the same values from every test, before any engine reads them.
    unsafe {
        std::env::set_var("ROCKJUMPER_WASM_OPT", "tier");
        std::env::set_var("ROCKJUMPER_WASM_TIERING_BUDGET", "1");
        std::env::set_var("ROCKJUMPER_WASM_INLINE", "0");
    }
}

include!("wasm_opt/cases.rs");
