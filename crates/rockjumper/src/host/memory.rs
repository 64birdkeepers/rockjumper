// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Memory the host has a say in, the heap's limit, outside pressure and idle time.
//!
//! [`Engine::memory_budget`] stops a program growing without bound with a catchable
//! `RangeError` at its next safe point. A hook is asked first with what is live and the budget, and
//! may raise the budget or end the page with [`Engine::terminate`].
//!
//! [`Engine::memory_budget`]: crate::Engine::memory_budget
//! [`Engine::terminate`]: crate::Engine::terminate

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(feature = "diagnostics")]
use crate::heap::field_payload::FieldPayload;

/// How long a helper thread waits for work before it goes, in milliseconds, ten seconds.
static HELPER_IDLE: AtomicU64 = AtomicU64::new(10_000);

/// What a helper thread calls as it runs out of work, [`set_helper_trim`].
static HELPER_TRIM: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what the engine's compile threads call as they run out of work, which the host's
/// allocator alone knows how to do.
///
/// A waiting compile thread's allocator keeps the pages it worked in, so they stay held until it
/// is asked to give them back. The first one set stays.
pub fn set_helper_trim(trim: fn()) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a second host's trim is ignored, the first one set stays"
    )]
    let _ = HELPER_TRIM.set(trim);
}

/// Gives the calling helper thread's free memory back, where the host said how.
pub(crate) fn helper_trim() {
    if let Some(trim) = HELPER_TRIM.get() {
        trim();
    }
}

/// The shortest gap [`Engine::idle_gap`] collects young garbage in unasked.
///
/// A mostly dead young set is collected in well under a millisecond.
///
/// [`Engine::idle_gap`]: crate::Engine::idle_gap
const IDLE_SCAVENGE_GAP: Duration = Duration::from_millis(4);

/// How many objects made since the last collection [`Engine::idle_gap`] collects in such a gap.
///
/// [`Engine::idle_gap`]: crate::Engine::idle_gap
const IDLE_SCAVENGE_ALLOCATIONS: usize = 16 * 1024;

/// How long [`Engine::idle_gap`] waits between two such collections.
///
/// Taken in every gap, they promoted what was about to die and cost the next steps their caches.
///
/// [`Engine::idle_gap`]: crate::Engine::idle_gap
const IDLE_SCAVENGE_EVERY: Duration = Duration::from_millis(250);

/// How long a helper thread waits for work before it goes.
///
/// For the collector's helpers and the compiler's workers every engine shares, ten seconds unless
/// set. `Duration::MAX` keeps them for good. Under a millisecond counts as one.
pub fn set_helper_idle_timeout(timeout: Duration) {
    let millis = u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    HELPER_IDLE.store(millis, Ordering::Relaxed);
    crate::heap::helper_threads::wake_idle();
    crate::jit::pool::wake_idle();
}

/// How to ask the system how large this process is, if the host has said.
///
/// The engine depends on almost nothing, so calling `getrusage` is the host's.
pub fn set_resident_probe(probe: fn() -> usize) {
    crate::engine::RESIDENT_PROBE.store(probe as *const () as usize, Ordering::Relaxed);
}

/// How many helper threads the collector may lend a phase to, at most sixty-four.
///
/// All cores but one, at most seven, unless set (`ROCKJUMPER_GC_THREADS` in the shell). Where a
/// machine's cores differ in speed, a short marking is lent to the fastest of them alone. Zero
/// lends none. A host pool ([`host::set_task_runner`]) runs the phases instead.
///
/// [`host::set_task_runner`]: crate::host::set_task_runner
pub fn set_collector_threads(threads: usize) {
    crate::heap::helper_threads::allow(threads);
}

/// The most helper threads the collector lends a phase to ([`set_collector_threads`]).
#[must_use]
pub fn collector_threads() -> usize {
    crate::heap::helper_threads::allowed()
}

/// How many threads may compile at once, from one to sixteen.
///
/// All cores but one, from one to four, unless set here or by `ROCKJUMPER_JIT_WORKERS`.
/// [`Config::compile_in_line`] compiles on the engine's thread.
///
/// [`Config::compile_in_line`]: crate::host::Config::compile_in_line
pub fn set_compiler_threads(threads: usize) {
    crate::jit::pool::allow(threads);
}

/// The most threads that compile at once, [`set_compiler_threads`]'s, or the default.
#[must_use]
pub fn compiler_threads() -> usize {
    crate::jit::pool::most_workers()
}

/// How long a helper thread waits for work before it goes, [`set_helper_idle_timeout`].
#[must_use]
pub fn helper_idle_timeout() -> Duration {
    Duration::from_millis(HELPER_IDLE.load(Ordering::Relaxed))
}

/// The process's helper threads, by owner.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[non_exhaustive]
pub struct HelperThreads {
    /// The collector's, started by a phase lent out, at most seven (`ROCKJUMPER_GC_THREADS`).
    pub collector: usize,
    /// The compiler's, started as compiles wait, at most four (`ROCKJUMPER_JIT_WORKERS`).
    pub compiler: usize,
}

impl HelperThreads {
    /// The two together.
    #[must_use]
    pub const fn total(self) -> usize {
        self.collector + self.compiler
    }
}

/// The helper threads alive now, every engine's, none after [`helper_idle_timeout`] idle.
#[must_use]
pub fn helper_threads() -> HelperThreads {
    HelperThreads {
        collector: crate::heap::helper_threads::helpers_alive(),
        compiler: crate::jit::pool::workers_alive(),
    }
}

/// Asked when the heap passes its budget, answering the budget it now allows.
///
/// Handed what is live and the budget, and a [`HeapLimit`] rather than the engine.
pub type OnHeapLimit = Box<dyn FnMut(&mut HeapLimit<'_>, usize, usize) -> usize>;

/// What a heap limit hook may do while it decides ([`OnHeapLimit`]).
///
/// The hook runs inside a built-in's loop too, whose values need not all be rooted and whose
/// objects it is in the middle of, so no collection, no JavaScript and no other change to the heap
/// may happen there. The hook can end the program, or read how much is held.
pub struct HeapLimit<'a> {
    engine: &'a mut crate::Engine,
}

impl std::fmt::Debug for HeapLimit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeapLimit").finish_non_exhaustive()
    }
}

impl HeapLimit<'_> {
    /// Ends the program, as [`Engine::terminate`](crate::Engine::terminate) does, and the
    /// answer then raises nothing.
    pub fn terminate(&mut self) {
        self.engine.terminate();
    }

    /// The bytes the engine holds, as [`Engine::memory`](crate::Engine::memory) answers.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.engine.memory()
    }
}

/// How hard the machine is pressed for memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemoryPressure {
    /// Something the host can see is short, collect what is garbage.
    Moderate,
    /// The machine is short or the tab is going away, so everything goes.
    Critical,
}

/// What a host's budget bounds, or that it set none and the engine's own bounds the heap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum HostBudget {
    /// No budget from the host.
    None,
    /// The heap and the buffers' bytes together ([`Engine::set_memory_budget`]).
    ///
    /// [`Engine::set_memory_budget`]: crate::Engine::set_memory_budget
    Memory,
    /// The heap alone ([`Engine::set_heap_budget`]).
    ///
    /// [`Engine::set_heap_budget`]: crate::Engine::set_heap_budget
    Heap,
}

/// The most the heap's budget may be, five eighths of a cage.
///
/// A program overshoots its budget by about half before it is stopped, and a full cage ends the
/// process.
pub const HEAP_CEILING: usize = crate::heap::cage::CAGE / 2 + crate::heap::cage::CAGE / 8;

/// What each realm holds ([`Engine::measure_memory`]).
///
/// [`Engine::measure_memory`]: crate::Engine::measure_memory
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemoryMeasurement {
    /// Each live realm by index and the bytes it reached first, in marking order.
    pub realms: Vec<(usize, usize)>,
    /// What no realm reached first, the engine's own roots, caches and tables.
    pub unattributed: usize,
}

/// How big the heap is now ([`Engine::heap_usage`]).
///
/// [`Engine::heap_usage`]: crate::Engine::heap_usage
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeapUsage {
    /// Bytes the heap's things take, cells since the last sweep and those in live lines.
    pub used: usize,
    /// Bytes the heap has taken from the system for them, never fewer than `used`.
    pub total: usize,
    /// Bytes of the stores behind buffers and wasm memories, outside the heap.
    pub backing: usize,
}

/// The heap by generation and kind, as V8 names its spaces ([`Engine::heap_spaces`]).
///
/// The parts of [`HeapUsage::used`] are `young`, `old` and `large`, and `free` is the rest of
/// [`HeapUsage::total`].
///
/// [`Engine::heap_spaces`]: crate::Engine::heap_spaces
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct HeapSpaces {
    /// Bytes made since the last sweep, V8's new space.
    pub young: usize,
    /// Bytes the last sweep left live, the old set, V8's old space.
    pub old: usize,
    /// Bytes of text kept outside the cages, V8's large object space.
    pub large: usize,
    /// Bytes the heap has taken from the system and not filled.
    pub free: usize,
    /// Bytes mapped for machine code, JavaScript's, regular expressions' and WebAssembly's.
    pub code_mapped: usize,
    /// Bytes the machine code takes of them, V8's code space.
    pub code_used: usize,
}

/// What the collector has done, from [`Engine::gc_stats`].
///
/// [`Engine::gc_stats`]: crate::Engine::gc_stats
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct GcStats {
    /// Collections, minor and major.
    pub collections: u64,
    /// How many of the collections were major.
    pub majors: u64,
    /// How many majors ran because the old set had grown, not because one was due.
    pub asked: u64,
    /// The time they took in all.
    pub time: Duration,
    /// The time by phase, minor and major collections together.
    pub phases: [(&'static str, Duration); crate::engine::GC_PHASES.len()],
    /// How many objects marking reached, in all.
    pub marked: u64,
    /// What the minor collections' remembered sets held, in all.
    pub remembered: Remembered,
    /// The heap's own high-water mark in bytes, where `ROCKJUMPER_GC_TRACE_PEAKS` asked, else zero.
    pub peak_heap: usize,
    /// The major collections marked in idle slices ([`Engine::idle_notification`]).
    ///
    /// [`Engine::idle_notification`]: crate::Engine::idle_notification
    pub incremental: IncrementalStats,
}

/// The machine code's memory ([`Engine::code_memory`]).
///
/// Code nothing can run any more goes back. [`Engine::discard_code`] throws every JavaScript
/// body away.
///
/// [`Engine::code_memory`]: crate::Engine::code_memory
/// [`Engine::discard_code`]: crate::Engine::discard_code
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CodeMemory {
    /// Executable arenas of both JavaScript tiers, counted once per engine.
    pub javascript: CodeSpace,
    /// Compiled regular expressions' arenas.
    pub regexp: CodeSpace,
    /// Compiled WebAssembly's arenas.
    pub wasm: CodeSpace,
    /// The bytecode's estimated capacity, shared tables counted once.
    pub bytecode: usize,
    /// How the bytecode's tables are shared.
    pub bytecode_storage: BytecodeStorage,
    /// How many bodies had their bytecode flushed.
    pub bytecode_flushed: u64,
    /// Of the flushed bodies, those compiled again at a later call.
    pub bytecode_recompiled: u64,
}

/// One kind of code's memory, the bytes mapped for it and those its bodies take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CodeSpace {
    /// Bytes mapped from the system.
    pub mapped: usize,
    /// Bytes the bodies take of them.
    pub used: usize,
}

/// How the bytecode's tables are shared between code records, in estimated bytes.
///
/// A table two records share counts once in `tables` and twice in `logical_tables`. The bytes are
/// what was allocated, capacities and headers included, not what the process holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BytecodeStorage {
    /// Distinct code records.
    pub records: usize,
    /// Of them, those only the source cache holds.
    pub cache_only_records: usize,
    /// Bytes of the tables, each counted once.
    pub tables: usize,
    /// Bytes of the tables, counted once per code record.
    pub logical_tables: usize,
    /// How many distinct tables there are.
    pub unique_tables: usize,
}

/// What the major collections that mark between the program's turns have done, part of [`GcStats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IncrementalStats {
    /// Cycles begun.
    pub begun: u64,
    /// Of them, those marked by helpers while the program ran, a flush's cycle among them.
    pub concurrent: u64,
    /// Finished in a slice an idle period gave, its marking done.
    pub finished_idle: u64,
    /// Finished by a collection that fell due first, the marking left done in the pause.
    pub finished_due: u64,
    /// Given up for a full collection asked for while one ran.
    pub abandoned: u64,
    /// Slices of marking taken, in all.
    pub slices: u64,
    /// The longest slice of marking, and the longest finish.
    pub(crate) longest_slice: Duration,
    /// The longest finish.
    pub longest_finish: Duration,
}

/// What the remembered sets of the minor collections held, by kind, in all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Remembered {
    /// Old objects written since the collection before.
    pub objects: u64,
    /// Old scopes.
    pub scopes: u64,
    /// Old function states.
    pub functions: u64,
    /// Old bodies.
    pub codes: u64,
    /// Side tables.
    pub side_tables: u64,
}

/// What one pause of the collector was ([`GcRecord::kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GcKind {
    /// A minor collection, a trace's `MinorGC`.
    Minor,
    /// A major collection, a trace's `MajorGC`, including a cycle's finish.
    Major,
    /// A marking step on the program's thread, a trace's `V8.GCIncrementalMarking` (category `v8`).
    Marking,
}

/// One pause of the collector, as a trace shows it ([`Engine::record_gcs`]).
///
/// [`Engine::record_gcs`]: crate::Engine::record_gcs
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct GcRecord {
    /// What kind of pause it was.
    pub kind: GcKind,
    /// Why it ran, in words, the event's `type`.
    pub reason: &'static str,
    /// When it began, on the monotonic clock, or the host's clock on `wasm32`.
    ///
    /// [`micros`](crate::host::profile::micros) places it on a
    /// [`CpuProfile`](crate::host::profile::CpuProfile).
    pub start: crate::os::time::Instant,
    /// When it ended, on the same clock.
    pub end: crate::os::time::Instant,
    /// Bytes the heap's things took before it ([`HeapUsage::used`]).
    pub used_before: usize,
    /// Bytes the heap's things took after it.
    pub used_after: usize,
    /// Bytes a minor collection promoted, else zero.
    pub promoted: usize,
    /// What it spent by phase, by the names of [`GcStats::phases`].
    pub phases: [(&'static str, Duration); crate::engine::GC_PHASES.len()],
    /// Objects it marked, as `--trace-gc` counts them.
    pub marked: u64,
}

impl GcRecord {
    /// How long ago the pause began, read now on the clock its times are on.
    ///
    /// For a host placing the pause on a clock of its own, which may not be this one.
    #[must_use]
    pub fn age(&self) -> Duration {
        crate::os::time::Instant::now().duration_since(self.start)
    }

    /// How long the pause took.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.end.duration_since(self.start)
    }
}

/// Recording collections.
impl crate::Engine {
    /// Keeps a [`GcRecord`] of every collector pause from now on, or stops and drops them.
    pub fn record_gcs(&mut self, on: bool) {
        self.incremental.records = on.then(Vec::new);
    }

    /// Hands over the records kept since the last call, oldest first.
    pub fn take_gc_records(&mut self) -> Vec<GcRecord> {
        self.incremental
            .records
            .as_mut()
            .map_or_else(Vec::new, std::mem::take)
    }

    /// One pause, where records are kept.
    #[expect(
        clippy::too_many_arguments,
        reason = "a record's fields, each from where the pause was timed"
    )]
    pub(crate) fn note_gc(
        &mut self,
        kind: GcKind,
        reason: &'static str,
        start: crate::os::time::Instant,
        used_before: usize,
        promoted: usize,
        spent: [Duration; crate::engine::GC_PHASES.len()],
        marked: u64,
    ) {
        if self.incremental.records.is_some() {
            let used_after = self.heap_held().0;
            let end = crate::os::time::Instant::now();
            let phases =
                crate::engine::GC_RUN_ORDER.map(|at| (crate::engine::GC_PHASES[at], spent[at]));
            if let Some(records) = self.incremental.records.as_mut() {
                records.push(GcRecord {
                    kind,
                    reason,
                    start,
                    end,
                    used_before,
                    used_after,
                    promoted,
                    phases,
                    marked,
                });
            }
        }
    }
}

/// Memory, the heap's budget and the collector.
impl crate::Engine {
    /// Sets the most bytes one buffer may hold.
    ///
    /// Every way buffer memory is obtained or grown is held to it, a `RangeError` past it, except a
    /// `WebAssembly.Memory`. At most [`introspect::MOST_BUFFER_BYTES`].
    ///
    /// [`introspect::MOST_BUFFER_BYTES`]: crate::host::introspect::MOST_BUFFER_BYTES
    pub fn set_buffer_allocation_limit(&mut self, bytes: u64) {
        let most = crate::host::introspect::MOST_BUFFER_BYTES;
        self.buffer_allocation_limit = usize::try_from(bytes.min(most)).unwrap_or(usize::MAX);
    }

    /// Asks the host for room before a program is stopped.
    ///
    /// Called wherever a full heap would stop the program, inside a built-in's loop too, never
    /// inside a collection. The hook is handed a [`HeapLimit`], not the engine, since nothing may
    /// run, collect or change the heap there.
    pub fn set_on_heap_limit(&mut self, hook: OnHeapLimit) {
        self.on_heap_limit = Some(hook);
    }

    /// Whether the heap is still past its budget once the host has had its say.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn heap_still_full(&mut self) -> bool {
        if !self.heap_full {
            return false;
        }
        // A last collection from this safe point, sees no stale stack words.
        if !self.oom_census {
            self.oom_census = true;
            // `ROCKJUMPER_GC_OOM_CENSUS`, and who holds it, the collection attributed, with
            // `ROCKJUMPER_GC_STACK_ROOTS=N`, each stack word that holds more than N.
            let census = crate::switches::env("ROCKJUMPER_GC_OOM_CENSUS").is_some();
            if census {
                crate::switches::clear_root_counts();
            }
            self.collect_major();
            if census {
                let counts: Vec<String> = crate::switches::root_counts()
                    .iter()
                    .filter(|(_, count)| *count > 1000)
                    .map(|(what, count)| format!("{what} {count}"))
                    .collect();
                eprintln!(
                    "[oom] the heap was full; {} MB after a last collection, budget {} MB; held by: {}",
                    self.memory() >> 20,
                    self.memory_budget() >> 20,
                    counts.join(", ")
                );
            }
            self.oom_census = false;
            if !self.heap_full {
                return false;
            }
        }
        self.heap_limit_holds()
    }

    /// Asks the host's heap limit hook whether the program may go on, without a collection.
    ///
    /// True when the heap stays full, with no hook or with one that raised nothing, false where
    /// the hook raised the budget past what was live.
    pub(crate) fn heap_limit_holds(&mut self) -> bool {
        let Some(mut hook) = self.on_heap_limit.take() else {
            return true;
        };
        let live = self.walked_memory;
        let budget = self.memory_budget();
        let raised = self
            .in_host(|engine| hook(&mut HeapLimit { engine }, live, budget))
            .min(HEAP_CEILING);
        self.on_heap_limit = Some(hook);
        if raised > live && !self.terminating {
            self.heap_budget = raised;
            self.heap_full = false;
            return false;
        }
        true
    }

    /// The budget the heap is held to, what the host set, under [`HEAP_CEILING`].
    #[inline]
    #[must_use]
    pub fn memory_budget(&self) -> usize {
        self.heap_budget.min(HEAP_CEILING)
    }

    /// Sets the heap's budget in bytes, capped at [`HEAP_CEILING`].
    ///
    /// Past it a program is stopped with a `RangeError`, its `ArrayBuffer`s' bytes counted too.
    /// Without one, the engine's own budget bounds the heap alone and each buffer where it is made.
    pub fn set_memory_budget(&mut self, bytes: usize) {
        self.heap_budget = bytes;
        self.host_budget = HostBudget::Memory;
        self.refresh_native_budget();
    }

    /// Sets the heap's budget in bytes, capped at [`HEAP_CEILING`], which the heap alone counts
    /// against, as V8's `--max-old-space-size` bounds its heap.
    ///
    /// Past it a program is stopped with a `RangeError`. Its `ArrayBuffer`s' bytes ask for
    /// collections as they grow but never count against it, each refused only where it is made
    /// too large, as a host such as node keeps buffers outside its heap's limit.
    pub fn set_heap_budget(&mut self, bytes: usize) {
        self.heap_budget = bytes;
        self.host_budget = HostBudget::Heap;
        self.refresh_native_budget();
    }

    /// Whether the host set a budget, which built-ins' loops and the parser then ask as they go.
    #[inline]
    pub(crate) fn budget_from_host(&self) -> bool {
        self.host_budget != HostBudget::None
    }

    /// The stack the engine may use from its entry.
    ///
    /// See [`Engine::set_stack_budget`](crate::Engine::set_stack_budget).
    #[must_use]
    pub fn stack_budget(&self) -> usize {
        self.stack_budget
    }

    /// Sets the stack the engine may use from its entry, within the thread's.
    pub fn set_stack_budget(&mut self, bytes: usize) {
        self.stack_budget = bytes;
    }

    /// The calls the engine may nest.
    ///
    /// See [`Engine::set_max_call_depth`](crate::Engine::set_max_call_depth).
    #[must_use]
    pub fn max_call_depth(&self) -> usize {
        self.max_call_depth
    }

    /// Sets the engine's call nesting limit, twelve thousand by default.
    ///
    /// Beside the stack budget it bounds recursion through small frames. Zero allows no call. It
    /// counts the frames the interpreter keeps, compiled frames are on the machine stack and bounded
    /// by the stack budget alone.
    pub fn set_max_call_depth(&mut self, calls: usize) {
        self.max_call_depth = calls;
        // The fast paths' gate is the limit, or zero while a profile wants every call general.
        if self.profiler.is_none() && self.coverage.is_none() {
            self.call_gate = calls;
        }
    }

    /// How many collections have run, minor and major.
    #[must_use]
    pub fn collections(&self) -> u64 {
        self.collections
    }

    /// The heap by generation and kind, from counters and the last walk ([`HeapSpaces`]).
    ///
    /// As [`Engine::heap_usage`](crate::Engine::heap_usage), the first ask walks a heap nothing
    /// has walked yet.
    #[must_use]
    pub fn heap_spaces(&mut self) -> HeapSpaces {
        self.walk_once();
        let (used, total) = self.heap_held();
        let inside = self.heap_bytes().min(used);
        let old = self.old_bytes().min(inside);
        let code = self.code_memory();
        let spaces = [code.javascript, code.regexp, code.wasm];
        HeapSpaces {
            young: inside - old,
            old,
            large: used - inside,
            free: total - used,
            code_mapped: spaces.iter().map(|space| space.mapped).sum(),
            code_used: spaces.iter().map(|space| space.used).sum(),
        }
    }

    /// Bounds what a program allocates between two collections, as `--max-semi-space-size` does.
    ///
    /// A worker's `maxYoungGenerationSizeMb` is one. Zero lifts the bound.
    pub fn set_young_limit(&mut self, bytes: usize) {
        self.config.young_limit = if bytes == 0 { usize::MAX } else { bytes };
        self.bound_young_now();
    }

    /// The bytes the heap has allocated since the engine started, V8's `total_allocated_bytes`.
    ///
    /// Counted by the lines the cages filled, those made since the last sweep added at each
    /// collection, so it only grows and costs nothing as the program allocates. Text kept outside
    /// the cages is not counted.
    #[must_use]
    pub fn total_allocated_bytes(&self) -> u64 {
        self.bytes_made_before + self.allocated_since_sweep() as u64
    }

    /// How big the heap is now, from counters and the last walk ([`HeapUsage`]).
    ///
    /// Only a walk weighs the compiled bodies and what objects hold outside their cells, so the
    /// first ask walks a heap nothing has walked yet, and a collection's walk then keeps it up.
    #[must_use]
    pub fn heap_usage(&mut self) -> HeapUsage {
        self.walk_once();
        let (used, total) = self.heap_held();
        HeapUsage {
            used,
            total,
            backing: self.buffers_held(),
        }
    }

    /// The cells each cage has issued since the field payload audit began, for diagnostics.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn field_payload(&mut self) -> Option<[(&'static str, FieldPayload); 5]> {
        Some([
            ("objects", self.objects.cage_mut().field_payload()?),
            (
                "runs",
                self.runs.with(|runs| runs.cage_mut().field_payload())?,
            ),
            ("scopes", self.scopes.cage_mut().field_payload()?),
            ("strings", self.strings.cage_mut().field_payload()?),
            ("bigints", self.bigints.cage_mut().field_payload()?),
        ])
    }

    /// What the collector has done so far, for a memory report.
    #[must_use]
    pub fn gc_stats(&self) -> GcStats {
        let [objects, scopes, functions, codes, side_tables] = self.gc_remembered;
        GcStats {
            collections: self.collections,
            majors: self.majors,
            asked: self.majors_asked(),
            time: self.gc_time,
            phases: std::array::from_fn(|at| (crate::engine::GC_PHASES[at], self.gc_phases[at])),
            marked: self.gc_marked,
            remembered: Remembered {
                objects,
                scopes,
                functions,
                codes,
                side_tables,
            },
            peak_heap: self.peak_heap,
            incremental: self.incremental_stats(),
        }
    }

    /// Tells the engine the machine is short of memory, so it collects now.
    ///
    /// Caches go too where the pressure is critical.
    pub fn memory_pressure(&mut self, level: MemoryPressure) {
        match level {
            MemoryPressure::Moderate => self.collect(),
            MemoryPressure::Critical => {
                self.collect_all_available_garbage();
                // Every body that can be compiled again from its text.
                self.flush_bytecode();
            }
        }
        self.release_free_pages();
    }

    /// Frees everything that can go, now.
    ///
    /// Caches and the compilation cache's bodies go, two major collections run, and free pages go
    /// back.
    pub fn collect_all_available_garbage(&mut self) {
        self.eval_cache.clear();
        self.regexp_cache.clear();
        self.regexp_cache_old.clear();
        self.compilation_cache.clear();
        for _ in 0..2 {
            self.collect_major();
            self.bury_some(usize::MAX);
        }
        self.release_free_pages();
    }

    /// Gives every free heap block's memory back to the system, answering how many bytes.
    pub fn release_free_pages(&mut self) -> usize {
        self.strings.shrink_room();
        self.objects.discard_free(0)
            + self.scopes.discard_free(0)
            + self.strings.discard_free(0)
            + self.bigints.discard_free(0)
            + self.runs.with(|runs| runs.discard_free(0))
    }

    /// The host has `budget` of idle time, for due collections and incremental marking slices.
    ///
    /// A due collection is taken now, and a long major one is marked in slices, finished where it
    /// fits. Answers whether anything was done.
    pub fn idle_notification(&mut self, budget: Duration) -> bool {
        if !self.frames.is_empty() {
            return false;
        }
        let deadline = crate::os::time::Instant::now() + budget;
        self.in_idle_period(|engine| engine.idle_period(budget, deadline))
    }

    /// The host's thread has `budget` between two tasks, for a collection due soon.
    ///
    /// A due minor collection runs and a marking major takes a slice. Answers whether anything ran.
    /// A host with nothing to run for a while calls [`Engine::idle_notification`] instead.
    ///
    /// [`Engine::idle_notification`]: crate::Engine::idle_notification
    pub fn idle_gap(&mut self, budget: Duration) -> bool {
        if !self.frames.is_empty() {
            return false;
        }
        let deadline = crate::os::time::Instant::now() + budget;
        // The bodies the sweeps left to bury, first, the gap is what they wait for.
        self.bury_some(usize::MAX);
        self.in_idle_period(|engine| {
            if engine.cycling() {
                engine.cycle_slice(budget, deadline);
                return true;
            }
            // Text a host laid down since the last safepoint is due here too (`Engine::safepoint`).
            let due = engine.gc_pending
                || engine.allocations >= engine.gc_threshold / 2
                || (engine.strings.grown() && engine.text_grown());
            // Or, now and then, in a long enough gap, young garbage no threshold asks for.
            let now = crate::os::time::Instant::now();
            let quiet = !due
                && budget >= IDLE_SCAVENGE_GAP
                && engine.allocations >= IDLE_SCAVENGE_ALLOCATIONS
                && engine
                    .idle_scavenged
                    .is_none_or(|at| now.duration_since(at) >= IDLE_SCAVENGE_EVERY);
            if quiet {
                engine.idle_scavenged = Some(now);
            }
            if due || quiet {
                engine.collect();
            }
            due || quiet
        })
    }

    /// Runs the collection a script left owed when it returned to the host.
    ///
    /// For text laid down after the last safepoint and allocation counts past their threshold.
    /// Answers whether it collected.
    pub fn collect_owed(&mut self) -> bool {
        if !self.frames.is_empty() {
            return false;
        }
        if self.strings.grown() && self.text_grown() {
            self.gc_pending = true;
        }
        if !self.gc_pending {
            return false;
        }
        self.collect();
        true
    }

    /// What an idle period of `budget`, to `deadline`, does, see [`Engine::idle_notification`].
    ///
    /// [`Engine::idle_notification`]: crate::Engine::idle_notification
    fn idle_period(&mut self, budget: Duration, deadline: crate::os::time::Instant) -> bool {
        self.bury_some(usize::MAX);
        // A cycle's sweep left for later is the first thing an idle period does.
        if self.incremental.deferred_sweep.is_some() {
            self.finish_deferred_sweep();
            return true;
        }
        // A major one marking between the program's turns, its next slice.
        if self.cycling() {
            self.cycle_slice(budget, deadline);
            return true;
        }
        // The walk of the heap a collection in a period left owed, where it fits. Where it does
        // not, no collection, the next, outside a period, walks (`engine::cycle`).
        if self.walk_owed() {
            return self.owes_memory_walk(budget) || self.release_free_pages() > 0;
        }
        // Due, or past half its way to due, taking it now moves its pause out of the next frame.
        if self.gc_pending || self.allocations >= self.gc_threshold / 2 {
            self.collect();
            return true;
        }
        // A major one when the heap has grown by a quarter since the last, whole where the last
        // one's pause fits the period, in slices where it does not.
        let grown = self.last_live > self.major_settled + self.major_settled / 4;
        if grown && self.last_major_pause <= budget {
            self.collect_major();
            return true;
        }
        if grown && self.cycle_fits(budget) {
            self.begin_cycle();
            self.cycle_slice(budget, deadline);
            return true;
        }
        // Nothing to collect, the free blocks' memory back to the system, which a tab left idle
        // should not hold.
        self.release_free_pages() > 0
    }
}

#[cfg(test)]
mod idle_gap_tests {
    #[test]
    fn a_gap_takes_only_the_collection_that_is_coming() {
        let mut engine = crate::Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own,
        // `ROCKJUMPER_GC_STRESS` one at every allocation.
        if crate::switches::incremental_stress() != 0 || engine.stressing_gc() {
            return;
        }
        engine
            .eval("var kept = []; for (let i = 0; i < 1000; i += 1) kept.push({ i })")
            .unwrap();
        engine.collect();
        let (collections, majors) = (engine.collections, engine.majors);
        engine.allocations = engine.gc_threshold / 2 - 1;
        assert!(
            !engine.idle_gap(super::Duration::from_millis(3)),
            "under half its way to due"
        );
        assert_eq!(engine.collections, collections);
        engine.allocations = engine.gc_threshold / 2;
        assert!(engine.idle_gap(super::Duration::from_millis(3)));
        assert_eq!(
            (engine.collections, engine.majors),
            (collections + 1, majors),
            "one minor collection"
        );
        assert_eq!(engine.eval_to_string("kept.length").unwrap(), "1000");
    }

    #[test]
    fn a_gap_takes_the_text_a_host_laid_down() {
        let mut engine = crate::Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.eval("var kept = 'here'").unwrap();
        engine.collect();
        let collections = engine.collections;
        let text = vec![b'x'; 16 << 20];
        let _ = engine.string_from_wtf8(&text);
        assert!(
            !engine.gc_pending && engine.allocations < engine.gc_threshold / 2,
            "only the text is due"
        );
        assert!(
            engine.idle_gap(super::Duration::from_millis(3)),
            "the gap took the text's sweep"
        );
        assert!(engine.collections > collections);
        assert_eq!(engine.eval_to_string("kept.length").unwrap(), "4");
    }

    #[test]
    fn a_host_takes_the_collection_script_left_owed() {
        let mut engine = crate::Engine::new();
        // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
        if crate::switches::incremental_stress() != 0 {
            return;
        }
        engine.eval("var kept = 'here'").unwrap();
        engine.collect();
        assert!(!engine.collect_owed(), "nothing owed");
        let collections = engine.collections;
        let text = vec![b'x'; 16 << 20];
        let _ = engine.string_from_wtf8(&text);
        assert!(engine.collect_owed(), "the text's sweep taken");
        assert!(engine.collections > collections);
        assert_eq!(engine.eval_to_string("kept.length").unwrap(), "4");
    }
}

#[cfg(test)]
mod last_resort_tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn a_run_too_large_for_the_budget_as_a_map_is_refused_before_it_becomes_one() {
        let mut engine = crate::Engine::new();
        engine.set_memory_budget(64 << 20);
        // A million values are eight megabytes in a run, and many times that as a map, which a
        // property with attributes of its own makes of the whole run.
        let answer = engine
            .eval_to_string(
                "const a = new Array(1 << 20).fill(1);\n\
                 let refused = false;\n\
                 try { Object.defineProperty(a, 5, { value: 2, writable: false }); }\n\
                 catch (error) { refused = error instanceof RangeError; }\n\
                 refused && a[5] === 1",
            )
            .expect("the program runs");
        assert_eq!(answer, "true", "the run became a map past the budget");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn a_heap_found_full_is_collected_once_more_before_it_is_said_to_be() {
        let mut engine = crate::Engine::new();
        engine.set_memory_budget(64 << 20);
        engine
            .eval("for (let i = 0; i < 2000; i += 1) new Array(4096).fill(i)")
            .unwrap();
        let majors = engine.majors;
        engine.heap_full = true;
        assert!(!engine.heap_still_full(), "the last collection found room");
        assert_eq!(engine.majors, majors + 1, "made once");
        assert!(!engine.heap_full);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn a_held_buffer_past_the_engines_own_budget_leaves_the_heap_room() {
        // Without a budget from the host the buffer's bytes ask for collections, and the heap the
        // budget bounds is the objects'. Its pages are never touched, so the test costs nothing.
        let mut engine = crate::Engine::new();
        let held = engine.memory_budget() + (1 << 30);
        assert!(
            held > engine.memory_budget(),
            "the buffer is within the budget"
        );
        let made = engine
            .eval_to_string(&format!(
                "const keep = new ArrayBuffer({held}); const a = []; \
                 for (let i = 0; i < 200000; i++) a.push({{ i }}); \
                 a.length + ':' + keep.byteLength"
            ))
            .expect("no full heap");
        assert_eq!(made.trim_matches(['"', '\'']), format!("200000:{held}"));
        engine.collect();
        assert!(!engine.heap_full, "the buffer filled the heap");
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod field_payload_tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri starts no child")]
    fn field_payload_covers_real_engine_spills_and_gc() {
        // A child covers what the process-wide switches cache, without `ROCKJUMPER_GC_STRESS`.
        if std::env::var_os("ROCKJUMPER_TEST_FIELD_PAYLOAD_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "host::memory::field_payload_tests::field_payload_covers_real_engine_spills_and_gc", "--nocapture"])
                .env("ROCKJUMPER_GC_FIELD_PAYLOAD", "1")
                .env("ROCKJUMPER_TEST_FIELD_PAYLOAD_CHILD", "1")
                .env_remove("ROCKJUMPER_GC_STRESS")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let mut engine = crate::Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        engine.stress_jit(4);
        let before = engine.field_payload().unwrap();
        engine.eval("function C(n) { this.a=n; this.b=n+1; } function make(n) { return {a:n,b:n+1,c:[n,n+2]}; } var held=[]; for(var i=0;i<3000;i++) { var o=new C(i); for(var j=0;j<24;j++) o['p'+j]=j; held.push(o,make(i)); } held.length").unwrap();
        assert!(
            engine
                .objects
                .cage_mut()
                .field_payload_native_pending_cells()
                > 0,
            "actually emitted native object bumps, not Rust STARTS cells"
        );
        assert!(
            engine
                .runs
                .with(|runs| runs.cage_mut().field_payload_native_pending_cells())
                > 0,
            "actually emitted native array runs"
        );
        let score = engine.field_payload().unwrap();
        assert!(score[0].1.cell_bytes > before[0].1.cell_bytes);
        assert!(score[1].1.fixed_run_slot_bytes > 0);
        for _ in 0..3 {
            engine.collect_major();
        }
        let retained = engine.field_payload().unwrap();
        for ((_, score), (_, retained)) in score.iter().zip(&retained) {
            assert!(retained.cell_bytes >= score.cell_bytes);
        }
        engine.eval("held=null").unwrap();
        engine.collect_major();
        engine
            .eval("held=[];for(var i=0;i<3000;i++)held.push(make(i));held.length")
            .unwrap();
        for (old, new) in retained.iter().zip(engine.field_payload().unwrap()) {
            assert!(new.1.cell_bytes >= old.1.cell_bytes);
        }
    }
}
