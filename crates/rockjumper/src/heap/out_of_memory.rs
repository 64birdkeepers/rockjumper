// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What happens when a cage is full.

/// A cage is full, the one way the engine gives up for want of memory.
///
/// The heap's budget stops a program far earlier, so this is an unforeseen allocation, and the
/// process ends.
#[cold]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(crate) fn out_of_memory(what: &str) -> ! {
    eprintln!("rockjumper: out of memory: {what} is full");
    std::process::abort()
}
