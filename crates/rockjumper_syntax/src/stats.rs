// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The front end's time by phase, parsing, compiling and reading or writing a code cache.
//!
//! Off unless enabled. When on, it reads the clock at each end of a phase, a whole program's parse
//! or one body's compile, which costs nothing noticeable.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Instant;

static ON: AtomicBool = AtomicBool::new(false);

/// One phase, how often it ran and its total time.
#[derive(Debug)]
pub struct Phase {
    /// The phase's name.
    pub name: &'static str,
    count: AtomicU64,
    nanos: AtomicU64,
}

impl Phase {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            count: AtomicU64::new(0),
            nanos: AtomicU64::new(0),
        }
    }

    /// How many times the phase ran.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }

    /// The total time.
    #[must_use]
    pub fn nanos(&self) -> u64 {
        self.nanos.load(Relaxed)
    }
}

/// Parsing a program or one body again, the tokens, the tree and the scopes in one pass.
pub static PARSE: Phase = Phase::new("Parse");
/// A program's own code, its functions left as stubs.
pub static COMPILE: Phase = Phase::new("CompileTopLevel");
/// Taking a body's text out of the program again for its first call.
pub static TEXT: Phase = Phase::new("LazyText");
/// Compiling one body at its first call.
pub static LAZY: Phase = Phase::new("CompileLazy");
/// Reading a code cache back into bodies before they are checked.
pub static CACHE_READ: Phase = Phase::new("CacheRead");
/// Checking a code cache's bodies before any of them runs.
pub static CACHE_VERIFY: Phase = Phase::new("CacheVerify");
/// Writing a code cache.
pub static CACHE_WRITE: Phase = Phase::new("CacheWrite");

/// The number of phases.
pub const PHASE_COUNT: usize = 7;

/// Every phase, in the order the front end runs them.
pub static PHASES: [&Phase; PHASE_COUNT] = [
    &PARSE,
    &COMPILE,
    &TEXT,
    &LAZY,
    &CACHE_READ,
    &CACHE_VERIFY,
    &CACHE_WRITE,
];

/// Starts counting for the rest of the process.
pub fn enable() {
    ON.store(true, Relaxed);
}

/// The start of a phase, a clock reading if counting is on.
#[inline]
#[must_use]
pub fn start() -> Option<Instant> {
    ON.load(Relaxed).then(Instant::now)
}

/// The end of a phase begun at `started`.
#[inline]
pub fn stop(phase: &Phase, started: Option<Instant>) {
    if let Some(started) = started {
        phase.count.fetch_add(1, Relaxed);
        phase
            .nanos
            .fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    }
}
