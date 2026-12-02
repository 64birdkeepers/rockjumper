// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's diagnostic switches, read from the environment once, when the first engine is made.
//!
//! The environment is behind a lock, so each switch is one relaxed load where it is read.
//!
//! The compiler's own switches are in `crate::jit`. These are the collector's and the property
//! caches'.

use std::cell::{Cell, RefCell};

/// Whether this build reads diagnostic switches, as debug and `diagnostics` builds do.
///
/// Elsewhere a switch answers its default unasked, so its output is no part of an embedder's build.
pub(crate) const DIAGNOSTICS: bool = cfg!(any(debug_assertions, feature = "diagnostics"));

/// A diagnostic switch from the environment, read only where [`DIAGNOSTICS`] holds.
///
/// So a browser's engine never changes with its user's environment. Or what the embedder granted
/// (`rockjumper_jit::grant`, `--js-flags`). Every `ROCKJUMPER_*` name is read through here.
#[must_use]
pub(crate) fn env(name: &str) -> Option<std::ffi::OsString> {
    rockjumper_jit::env(name)
}

/// The same as text, [`std::env::var`]'s answer where diagnostics are read.
pub(crate) fn env_text(name: &str) -> Result<String, std::env::VarError> {
    rockjumper_jit::env_text(name)
}
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// `--trace-gc` and `--trace-ic`, printed in the line formats tools read.
static TRACE_GC: AtomicBool = AtomicBool::new(false);
static TRACE_IC: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_MAJOR_ONLY`, every collection a major one.
///
/// Separates what the store barrier costs from what minor collections buy.
static MAJOR_ONLY: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_VERIFY_CARDS`, checking the write barrier's invariant at every minor collection.
///
/// Since sticky marks hide a skipped card.
static VERIFY_CARDS: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_VERIFY_FIELDS`, checking every object's fields against its owner at collections.
static VERIFY_FIELDS: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_VERIFY_HEAP`, remarking from the roots after every marking to find missed cells.
static VERIFY_HEAP: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_VERIFY_VALUES`, checking deopt words and compiled answers are values.
///
/// By `Value::is_well_formed`, reported with where the interpreter is.
static VERIFY_VALUES: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_STRESS_INCREMENTAL=N`, an incremental major cycle begun after every collection.
///
/// Due collections become slices, finished at the `N`th with frames on the stack (`engine::cycle`).
/// Four where no number is given.
static INCREMENTAL_STRESS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `ROCKJUMPER_GC_STRESS_CONCURRENT`, a concurrent marking cycle after every minor collection.
///
/// Finished by the next (`engine::concurrent`), each checked under `ROCKJUMPER_GC_VERIFY_HEAP`.
static CONCURRENT_STRESS: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_CHECK_TWINS`, running a native's interpreter twin too (`builtins::twins`).
///
/// The oracle for the twins, which test262 then checks as it checks the natives.
static TWINS: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_SHARE_ALL`, sharing every marking and sweep with the helper threads.
///
/// The way to run the parallel collector under `ROCKJUMPER_GC_STRESS`, whose collections are
/// otherwise too small to share.
static GC_SHARE: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_REFUSE_CAGE`, refusing every cage reservation as an exhausted system would.
///
/// The one way to reach [`Engine::try_new`]'s error in a test.
///
/// [`Engine::try_new`]: crate::Engine::try_new
static REFUSE_CAGE: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_TRACE_RETAINING`, naming why each lazily kept program tree is still alive.
///
/// At every major collection, with a root path to one uncompiled body.
static RETAINING_PATH: AtomicBool = AtomicBool::new(false);

/// `ROCKJUMPER_GC_TRACE_ROOTS`, counting what each root source marks first.
///
/// So `ROCKJUMPER_GC_MEMORY_REPORT` can say which root holds the heap. Slower, a diagnostic only.
static ROOT_REPORT: AtomicBool = AtomicBool::new(false);

/// Turns the switches on, from the environment. Called when an engine is made.
pub(crate) fn arm() {
    for (name, flag) in [
        ("ROCKJUMPER_GC_TRACE", &TRACE_GC),
        ("ROCKJUMPER_IC_TRACE", &TRACE_IC),
    ] {
        if env(name).is_some_and(|value| value != "0" && !value.is_empty()) {
            flag.store(true, Ordering::Relaxed);
        }
    }
    if let Some(value) = env("ROCKJUMPER_GC_STRESS_INCREMENTAL") {
        let slices = value
            .to_str()
            .and_then(|text| text.parse::<u32>().ok())
            .unwrap_or(4)
            .max(1);
        INCREMENTAL_STRESS.store(slices, Ordering::Relaxed);
    }
    for (name, flag) in [
        ("ROCKJUMPER_GC_MAJOR_ONLY", &MAJOR_ONLY),
        ("ROCKJUMPER_GC_VERIFY_CARDS", &VERIFY_CARDS),
        ("ROCKJUMPER_GC_VERIFY_FIELDS", &VERIFY_FIELDS),
        ("ROCKJUMPER_GC_VERIFY_HEAP", &VERIFY_HEAP),
        ("ROCKJUMPER_GC_VERIFY_VALUES", &VERIFY_VALUES),
        ("ROCKJUMPER_CHECK_TWINS", &TWINS),
        ("ROCKJUMPER_GC_SHARE_ALL", &GC_SHARE),
        ("ROCKJUMPER_GC_TRACE_RETAINING", &RETAINING_PATH),
        ("ROCKJUMPER_GC_TRACE_ROOTS", &ROOT_REPORT),
        ("ROCKJUMPER_GC_REFUSE_CAGE", &REFUSE_CAGE),
        ("ROCKJUMPER_GC_STRESS_CONCURRENT", &CONCURRENT_STRESS),
    ] {
        if env(name).is_some() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// See [`REFUSE_CAGE`]. Asked once per cage, which is five times an engine.
#[inline]
pub(crate) fn refuse_cage() -> bool {
    REFUSE_CAGE.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn gc_share() -> bool {
    GC_SHARE.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn trace_gc() -> bool {
    TRACE_GC.load(Ordering::Relaxed)
}

/// `--trace-gc` from a host's settings ([`Config::trace_gc`]), for the process.
///
/// A release build reads no environment, and a browser's tab has none.
///
/// [`Config::trace_gc`]: crate::host::Config::trace_gc
pub(crate) fn trace_gc_on() {
    TRACE_GC.store(true, Ordering::Relaxed);
}

#[inline]
pub(crate) fn trace_ic() -> bool {
    TRACE_IC.load(Ordering::Relaxed)
}

/// Milliseconds since the engine started.
pub(crate) fn since_start() -> f64 {
    start().0.elapsed().as_secs_f64() * 1e3
}

/// What [`since_start`] counts from, and that moment in milliseconds since the Unix epoch.
///
/// What a browser tab's trace is laid against the page's clock with.
pub(crate) fn start() -> &'static (crate::os::time::Instant, f64) {
    static START: OnceLock<(crate::os::time::Instant, f64)> = OnceLock::new();
    START.get_or_init(|| {
        (
            crate::os::time::Instant::now(),
            crate::os::time::wall_nanos() as f64 / 1e6,
        )
    })
}

#[inline]
pub(crate) fn major_only() -> bool {
    MAJOR_ONLY.load(Ordering::Relaxed)
}

pub(crate) fn verify_cards() -> bool {
    VERIFY_CARDS.load(Ordering::Relaxed)
}

pub(crate) fn verify_fields() -> bool {
    VERIFY_FIELDS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn verify_values() -> bool {
    VERIFY_VALUES.load(Ordering::Relaxed)
}

/// See [`CONCURRENT_STRESS`].
#[inline]
pub(crate) fn concurrent_stress() -> bool {
    CONCURRENT_STRESS.load(Ordering::Relaxed)
}

/// See [`INCREMENTAL_STRESS`], zero where it is off.
pub(crate) fn incremental_stress() -> u32 {
    INCREMENTAL_STRESS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn verify_heap() -> bool {
    VERIFY_HEAP.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn twins() -> bool {
    TWINS.load(Ordering::Relaxed)
}

pub(crate) fn retaining_path() -> bool {
    RETAINING_PATH.load(Ordering::Relaxed)
}

/// `ROCKJUMPER_GC_VERIFY_CARDS=loud`, printing the walk's counts at every minor collection.
///
/// So a verifier finding nothing is told apart from one walking nothing.
pub(crate) fn verify_cards_loudly() -> bool {
    static LOUD: OnceLock<bool> = OnceLock::new();
    *LOUD.get_or_init(|| env("ROCKJUMPER_GC_VERIFY_CARDS").is_some_and(|value| value == "loud"))
}

/// `ROCKJUMPER_PROF_SAFEPOINT`, a CPU profile sampling at safepoints.
///
/// Compiled code is rebuilt with a look at each function's entry. The only way on `wasm32`.
#[cfg(any(unix, windows))]
pub(crate) fn safepoint_profile() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env("ROCKJUMPER_PROF_SAFEPOINT").is_some())
}

/// `ROCKJUMPER_DICTIONARY_MODE=0`, an object used as a dictionary taking a fresh layout at every edit.
pub(crate) fn dictionaries() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env("ROCKJUMPER_DICTIONARY_MODE").is_none_or(|value| value != "0"))
}

/// `ROCKJUMPER_PROF_ENGINE`, naming the engine's own function a profile sample stood in.
///
/// Under the calling frame. The shell's `--cpu-prof` turns it on.
#[cfg(any(unix, windows))]
pub(crate) fn profile_engine() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env("ROCKJUMPER_PROF_ENGINE").is_some())
}

/// See [`ROOT_REPORT`]. One load, since every root a host or built-in takes asks it.
#[inline]
pub(crate) fn root_report() -> bool {
    ROOT_REPORT.load(Ordering::Relaxed)
}

/// `ROCKJUMPER_GC_STACK_ROOTS=N`, naming stack words that first mark more than `N` objects.
///
/// With `ROCKJUMPER_GC_TRACE_ROOTS`, by address, return address and `Engine::memory`, for `atos`.
pub(crate) fn stack_roots() -> Option<usize> {
    static AT: OnceLock<Option<usize>> = OnceLock::new();
    *AT.get_or_init(|| {
        env("ROCKJUMPER_GC_STACK_ROOTS").and_then(|value| value.to_str()?.parse().ok())
    })
}

thread_local! {
    /// What each root source first marked at the last attributing collection.
    ///
    /// Kept here rather than on `Engine`, the hottest record in the engine.
    static ROOT_COUNTS: RefCell<Vec<(&'static str, usize)>> = const { RefCell::new(Vec::new()) };
    /// How long each source and its own marking took, in nanoseconds, and when last noted.
    static ROOT_TIMES: RefCell<(Vec<u64>, Option<std::time::Instant>)> = const { RefCell::new((Vec::new(), None)) };
    static ROOTS_HIGH: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn clear_root_counts() {
    ROOT_COUNTS.with(|held| held.borrow_mut().clear());
    ROOT_TIMES.with(|held| *held.borrow_mut() = (Vec::new(), Some(std::time::Instant::now())));
}

pub(crate) fn note_root_count(what: &'static str, count: usize) {
    ROOT_COUNTS.with(|held| held.borrow_mut().push((what, count)));
    ROOT_TIMES.with(|held| {
        let (times, last) = &mut *held.borrow_mut();
        let now = std::time::Instant::now();
        times.push(last.map_or(0, |last| (now - last).as_nanos() as u64));
        *last = Some(now);
    });
}

/// [`root_counts`]' times, each since the one before.
pub(crate) fn root_times() -> Vec<u64> {
    ROOT_TIMES.with(|held| held.borrow().0.clone())
}

pub(crate) fn root_counts() -> Vec<(&'static str, usize)> {
    ROOT_COUNTS.with(|held| held.borrow().clone())
}

/// Whether the root list has passed a new power-of-two high-water mark, and records it.
pub(crate) fn note_roots_high(len: usize) -> bool {
    ROOTS_HIGH.with(|held| {
        if len <= held.get().max(64) {
            return false;
        }
        held.set(len.next_power_of_two());
        true
    })
}
