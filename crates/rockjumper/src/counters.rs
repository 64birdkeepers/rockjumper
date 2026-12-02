// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Counters a run is compared by, under `ROCKJUMPER_COUNTERS`.
//!
//! The machine's instructions and cycles, charged to the phase that spent them, the program, the
//! collections, the optimizing compiler and the front end, from the kernel's counts
//! (`proc_pid_rusage`), on macOS only, zero elsewhere. `ROCKJUMPER_COUNTERS=thread` counts the
//! engine's thread alone. `ROCKJUMPER_JIT_SYNC=1` and `ROCKJUMPER_GC_THREADS=0` keep the work on
//! the engine's thread, so counts repeat closely. Off, `enter` is one load and a branch.

use std::cell::RefCell;
use std::sync::OnceLock;

#[doc(inline)]
pub use crate::regexp::cost::report as regexp_report;
#[doc(inline)]
pub use crate::wasm::runtime::report as wasm_report;

/// The optimizing passes' clocks by name, in first-run order, with how often each ran.
#[must_use]
pub fn pass_times() -> Vec<(&'static str, std::time::Duration, u64)> {
    rockjumper_jit::opt::phase_times()
}

/// What the engine's thread is doing, for the counters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Phase {
    /// Running the program, in the interpreter, in compiled code and in the runtime both call.
    Program,
    /// A minor collection.
    Minor,
    /// A major collection.
    Major,
    /// Building and compiling a body on the engine's thread.
    Compiler,
    /// Parsing source and compiling it to bytecode.
    FrontEnd,
}

const PHASES: usize = 5;
const NAMES: [&str; PHASES] = ["program", "gc minor", "gc major", "compiler", "front end"];

#[derive(Clone, Copy)]
struct Counts {
    current: Phase,
    /// Instructions and cycles at the last change of phase.
    last: (u64, u64),
    /// Per phase, instructions, cycles, and how many times it was entered.
    spent: [(u64, u64, u64); PHASES],
    /// The collector's instructions and cycles by its phases (`engine::GC_PHASES`).
    ///
    /// Minor and major apart, and the reading at the last of them ([`lap`]).
    parts: [[(u64, u64); PARTS]; 2],
    lap: (u64, u64),
}

/// As many as `engine::GC_PHASES` names.
const PARTS: usize = 10;

thread_local! {
    static COUNTS: RefCell<Counts> = const {
        RefCell::new(Counts { current: Phase::Program, last: (0, 0), spent: [(0, 0, 0); PHASES], parts: [[(0, 0); PARTS]; 2], lap: (0, 0) })
    };
}

/// Whether `ROCKJUMPER_COUNTERS` asked for the counters.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_COUNTERS")
            .is_some_and(|value| !value.is_empty() && value != "0")
    })
}

/// The process's instructions and cycles so far.
///
/// Under `ROCKJUMPER_COUNTERS=thread` the engine thread's alone, for runs compiling on the pool.
#[cfg(target_os = "macos")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn read() -> (u64, u64) {
    static THREAD: OnceLock<bool> = OnceLock::new();
    if *THREAD.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_COUNTERS").is_ok_and(|value| value == "thread")
    }) {
        return crate::host::profile::thread_counters().unwrap_or((0, 0));
    }
    // SAFETY: `rusage_info_v4` is a record of integers, for which all-zero bits is a valid value.
    // The kernel fills it for this process's own id, and nothing else is written.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast()) != 0
        {
            return (0, 0);
        }
        (info.ri_instructions, info.ri_cycles)
    }
}

#[cfg(not(target_os = "macos"))]
fn read() -> (u64, u64) {
    (0, 0)
}

/// Charges what passed since the last phase change to the phase being left, moving on.
fn switch(to: Phase) -> Phase {
    let now = read();
    COUNTS.with_borrow_mut(|counts| {
        let from = counts.current;
        let spent = &mut counts.spent[from as usize];
        spent.0 += now.0.saturating_sub(counts.last.0);
        spent.1 += now.1.saturating_sub(counts.last.1);
        counts.last = now;
        counts.lap = now;
        counts.current = to;
        counts.spent[to as usize].2 += u64::from(from != to);
        from
    })
}

/// The engine's thread is in `phase` until the guard goes, which restores the last.
///
/// `None`, reading nothing, when the counters are off.
#[must_use]
pub fn enter(phase: Phase) -> Option<Entered> {
    enabled().then(|| Entered {
        previous: switch(phase),
    })
}

/// The guard [`enter`] returns, which restores the phase before it when dropped.
#[derive(Debug)]
pub struct Entered {
    previous: Phase,
}

impl Drop for Entered {
    fn drop(&mut self) {
        switch(self.previous);
    }
}

/// A part of a collection ends, charged to `part` of a minor or major one.
///
/// What passed since the collection began or its last part ended. Nothing read when off.
pub fn lap(part: usize, major: bool) {
    if !enabled() {
        return;
    }
    let now = read();
    COUNTS.with_borrow_mut(|counts| {
        let spent = &mut counts.parts[usize::from(major)][part];
        spent.0 += now.0.saturating_sub(counts.lap.0);
        spent.1 += now.1.saturating_sub(counts.lap.1);
        counts.lap = now;
    });
}

/// Starts the count from now, charging what ran before to no phase.
pub fn begin() {
    if enabled() {
        let now = read();
        COUNTS.with_borrow_mut(|counts| counts.last = now);
    }
}

/// The counters as one JSON line with the engine's counts, or `None` when off.
///
/// Charges the time since the last phase change first.
#[must_use]
pub fn report(engine: &crate::engine::Engine) -> Option<String> {
    if !enabled() {
        return None;
    }
    let current = COUNTS.with_borrow(|counts| counts.current);
    switch(current);
    let spent = COUNTS.with_borrow(|counts| counts.spent);
    let (instructions, cycles) = spent
        .iter()
        .fold((0, 0), |held, phase| (held.0 + phase.0, held.1 + phase.1));
    let phases: Vec<String> = NAMES
        .iter()
        .zip(spent)
        .map(|(name, (instructions, cycles, entered))| {
            format!("\"{name}\":{{\"instructions\":{instructions},\"cycles\":{cycles},\"entered\":{entered}}}")
        })
        .collect();
    let jit = engine.jit_counters();
    // The collector's parts as `[instructions, cycles]` in `GC_PHASES`' order, and what it marked
    // and walked again as remembered, objects, scopes, functions, bodies, side tables.
    let parts = COUNTS.with_borrow(|counts| counts.parts).map(|parts| {
        format!(
            "{:?}",
            parts.map(|(instructions, cycles)| [instructions, cycles])
        )
    });
    Some(format!(
        "{{\"counters\":{{\"instructions\":{instructions},\"cycles\":{cycles},\"phases\":{{{}}},\"collector\":{{\"minor\":{},\"major\":{},\"marked\":{},\"remembered\":{:?}}},\"events\":{{\"collections\":{},\"majors\":{},\"compiled\":{},\"refused\":{},\"deopts\":{},\"entered\":{},\"loop entries\":{}}}}}}}",
        phases.join(","),
        parts[0],
        parts[1],
        engine.gc_marked,
        engine.gc_remembered,
        engine.collections,
        engine.majors,
        jit.compiled,
        jit.refused,
        jit.deopts,
        jit.entered,
        jit.loop_entries,
    ))
}
