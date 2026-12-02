// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A major collection marking between the program's turns.
//!
//! An idle period gets a slice of marking ([`Engine::idle_notification`]) into maps of its
//! own (`Cage::begin_cycle`), and the finish walks again what the barrier remembered
//! (`Engine::trace_bodies_again`). `ROCKJUMPER_GC_STRESS_INCREMENTAL=N` finishes every cycle at its
//! `N`th slice, and `ROCKJUMPER_GC_VERIFY_HEAP` checks each finish.
//!
//! [`Engine::idle_notification`]: crate::Engine::idle_notification

use std::time::Duration;

use crate::os::time::Instant;

use super::concurrent::Left;
use super::{Engine, Item, Tracer};
use crate::heap::object::ObjectId;
use crate::heap::scope::ScopeId;
use crate::heap::string::StringId;
use crate::host::memory::IncrementalStats;

/// Items a stress slice walks (`ROCKJUMPER_GC_STRESS_INCREMENTAL`), few for many slices per cycle.
const STRESS_ITEMS: usize = 256;

/// Periods a marked cycle waits for one its finish fits, before it finishes in the next.
///
/// A host whose periods are all shorter than the finish would otherwise leave the cycle, its
/// barriers and its garbage, to allocation.
const FINISH_WAITS: u32 = 8;

/// A major collection marking between the program's turns.
pub(crate) struct Cycle {
    /// Its worklist, and the weak tables, `WeakRef`s and realms its marking found.
    pub(super) tracer: Tracer,
    /// Slices or rounds taken, those finding the helpers through, and the time.
    ///
    /// See [`Engine::cycle_round`].
    pub(super) slices: u32,
    throughs: u32,
    pub(super) marking: Duration,
    /// The longest slice.
    pub(super) longest: Duration,
    /// Whether the last slice emptied the worklist, leaving the finish only the writes.
    pub(super) done: bool,
    /// Periods the finish did not fit since the marking was done, see [`FINISH_WAITS`].
    ///
    /// Never counted back, as marking in slices once done stays done, what is written being the
    /// finish's.
    waited: u32,
    /// How long walking the roots took at the beginning, what the finish walks again.
    roots: Duration,
    pub(super) began: Instant,
    /// Its marking of the cages' old cells (`engine::concurrent`), on helpers or in slices.
    ///
    /// Taken in first by the collection that finishes the cycle ([`Engine::take_marking`]).
    pub(super) marker: std::sync::Arc<super::concurrent::Marking>,
    /// The phase the marking was lent to the helpers as, while they have it.
    pub(super) helpers: Option<crate::heap::helper_threads::Background>,
    /// What `--trace-gc` says of the cycle, counted only under it.
    pub(super) counts: Option<Box<Counts>>,
}

/// What `--trace-gc` says of one cycle beside its finish's line, made only under the trace.
#[derive(Default)]
pub(crate) struct Counts {
    /// The cages' bytes when the cycle began.
    heap: usize,
    /// When the marking was lent to the helpers, and to how many, `None` for slices.
    lent: Option<(Instant, usize)>,
    /// How long the helpers marked, and what they marked, left and passed over.
    ///
    /// See `concurrent::Left`.
    marked_for: Duration,
    marked: (usize, usize),
    left: [usize; Left::NAMES.len()],
    passed: usize,
    /// The cells written since marked, which the finish walks again (`Engine::regray`).
    pub(super) again: [usize; 3],
    /// The young cells the finish marked, a cage each ([`CAGES`]).
    young: [usize; CAGES.len()],
    /// What reading the maps for these counts took of the finish's pause.
    counting: Duration,
}

/// The engine's part in its cycles.
#[derive(Default)]
pub(crate) struct Incremental {
    /// The cycle under way, where one is.
    pub(super) cycle: Option<Box<Cycle>>,
    /// What the last major left marked, where majors in part are asked for ([`super::Settled`]).
    pub(super) settled: Option<Box<super::Settled>>,
    /// The old set from which they are taken and the settled share they need, where a test says
    /// otherwise than [`super::state::PARTIAL_FROM`] and [`super::state::SETTLED_SHARE`].
    pub(super) partial_rule: Option<(usize, usize)>,
    /// A major's sweep left to a pause of its own ([`Engine::finish_deferred_sweep`]).
    ///
    /// Its plans, and what weighing the heap after it needs (`Config::defer_sweep`).
    pub(crate) deferred_sweep: Option<super::DeferredSweep>,
    /// What the cycle the collection under way finished counted, for its trace to say ([`Counts`]).
    pub(super) counted: Option<Box<Counts>>,
    pub(super) stats: IncrementalStats,
    /// Whether the engine is in an idle period the host gave (`Engine::idle_notification`).
    pub(super) in_idle: bool,
    /// The memory walk an idle-period collection left owed, and its last cost.
    ///
    /// See `Engine::walk_memory`.
    pub(super) walk_owed: bool,
    pub(super) last_walk: Duration,
    pub(super) walked_heap: usize,
    pub(super) walked_external: usize,
    /// The major collections there had been at the last walk.
    pub(super) walked_major: u64,
    /// What the last walk found outside the counters' figure, carried until the next.
    ///
    /// See `Engine::heap_figure`.
    pub(super) walked_outside: usize,
    /// A measurement of what each realm holds, under way (`engine::measure`).
    pub(super) measuring: Option<Box<super::measure::Measuring>>,
    /// The bytes live buffers held at the last major collection (`Engine::live_buffer_bytes`).
    pub(super) buffers_at_major: usize,
    /// How long the last major collection took after marking, what a finish must fit.
    pub(super) major_tail: Duration,
    pub(super) marked_at: Option<Instant>,
    /// The heap's bytes when the last major collection's marking was done, what its tail swept.
    pub(super) major_heap: usize,
    /// What the last finish walked again, and how long the last beginning took.
    pub(super) again: Duration,
    pub(super) last_begin: Duration,
    /// What the current major did that a finish leaves out, and `ROCKJUMPER_GC_VERIFY_HEAP`'s marking.
    pub(super) aside: Duration,
    /// The pauses a host records for a trace (`Engine::record_gcs`), boxed with the rest.
    pub(crate) records: Option<Vec<crate::host::memory::GcRecord>>,
    /// The sampling heap profile being taken (`Engine::start_heap_sampling`), in the same box.
    pub(crate) sampler: Option<Box<crate::host::profile::HeapSampler>>,
    /// The ids heap snapshots give the heap's things (`host::heap`), in the same box.
    pub(crate) heap_ids: Option<Box<crate::host::heap::HeapIds>>,
    /// Whether a collection is under way, so CPU samples read `(garbage collector)`.
    ///
    /// Read by `os::sampler`.
    pub(crate) collecting: bool,
}

impl Engine {
    /// Whether a major collection is marking between the program's turns.
    #[must_use]
    pub(crate) fn cycling(&self) -> bool {
        self.incremental.cycle.is_some()
    }

    /// What the cycles have done.
    pub(crate) fn incremental_stats(&self) -> IncrementalStats {
        self.incremental.stats
    }

    /// Begins a major collection marking between the program's turns. See the module.
    pub(crate) fn begin_cycle(&mut self) {
        // A cycle marks what the last major's sweep left. No sweep runs while one does.
        self.finish_deferred_sweep();
        // Compact WebAssembly cells are not marked by a cycle yet, a major collection marks them in
        // one pause.
        if self.cycling() || self.aggregates.is_some() {
            return;
        }
        let began = Instant::now();
        // As a major begins, cached patterns go and marks clear into the cycle's own maps, the
        // written cells staying for the finish.
        self.age_regexp_cache();
        self.objects.cage_mut().begin_cycle();
        self.scopes.cage_mut().begin_cycle();
        self.strings.cage_mut().begin_cycle();
        self.bigints.cage_mut().begin_cycle();
        self.runs.with(|runs| runs.cage_mut().begin_cycle());
        self.shapes.clear_marks();
        self.symbols.clear_marks();
        self.scope_infos_held.clear_marks();
        self.functions.clear_marks();
        self.codes.clear_marks();
        self.patterns.clear_marks();
        drop(self.functions.take_written());
        drop(self.codes.take_written());
        drop(self.shapes.take_fresh_ids());
        // The store is the finish's, as what wasm code writes passes no barrier.
        self.begin_wasm_collection(false);
        let mut tracer = Tracer {
            deferring: true,
            ..Tracer::default()
        };
        let scanning = Instant::now();
        self.mark_roots(&mut tracer);
        // The arenas are the finish's to mark (`engine::concurrent`), so their roots' marks are
        // forgotten.
        self.shapes.clear_marks();
        self.symbols.clear_marks();
        self.scope_infos_held.clear_marks();
        self.functions.clear_marks();
        self.codes.clear_marks();
        self.patterns.clear_marks();
        // The roots' cells are the marker's, everything else stays on the worklist for the finish.
        let (cells, rest): (Vec<Item>, Vec<Item>) = tracer
            .work
            .drain(..)
            .partition(|item| matches!(item, Item::Object(_) | Item::Scope(_) | Item::String(_)));
        tracer.work.extend(rest);
        let views = [
            self.objects.cycle_view(),
            self.scopes.cycle_view(),
            self.strings.cycle_view(),
            self.runs.with(|runs| runs.cycle_view()),
        ];
        let ids = [
            self.shapes.capacity(),
            self.functions.capacity(),
            self.scope_infos_held.capacity(),
        ];
        let marker = std::sync::Arc::new(super::concurrent::Marking::new(views, ids, &cells));
        let roots = scanning.elapsed();
        let begun = began.elapsed();
        self.incremental.last_begin = begun;
        self.incremental.stats.begun += 1;
        self.gc_time += begun;
        self.gc_phases[0] += begun;
        let counts = crate::switches::trace_gc().then(|| {
            Box::new(Counts {
                heap: self.heap_bytes(),
                ..Counts::default()
            })
        });
        self.incremental.cycle = Some(Box::new(Cycle {
            tracer,
            slices: 0,
            throughs: 0,
            marking: begun,
            longest: begun,
            done: false,
            waited: 0,
            roots,
            began,
            marker,
            helpers: None,
            counts,
        }));
        if self.incremental.records.is_some() {
            let used = self.heap_held().0;
            let mut spent = [Duration::ZERO; super::GC_PHASES.len()];
            spent[0] = begun;
            self.note_gc(
                crate::host::memory::GcKind::Marking,
                "start of marking",
                began,
                used,
                0,
                spent,
                0,
            );
        }
    }

    /// Begins a cycle the helpers mark while the program runs (`engine::concurrent`).
    ///
    /// In the pause of the collection it follows, finished `soon` or by the next due collection.
    /// Without helpers the next collection marks it.
    pub(crate) fn begin_concurrent_cycle(&mut self, soon: bool) {
        if self.cycling() {
            return;
        }
        if self.flushes() {
            self.begin_rounds();
            return;
        }
        self.begin_cycle();
        self.lend_cycle(soon);
    }

    /// Begins a cycle the helpers mark in rounds (`--flush-young`, [`Engine::cycle_round`]).
    ///
    /// Every young cell is made old where it stands, the roots walked, the marking lent out, so
    /// renewed roots cannot hide the heap from the helpers.
    pub(super) fn begin_rounds(&mut self) {
        self.promote();
        self.begin_cycle();
        let Some(marker) = self
            .incremental
            .cycle
            .as_deref()
            .map(|cycle| std::sync::Arc::clone(&cycle.marker))
        else {
            return;
        };
        self.cycle_made = 0;
        self.cycle_most = self.heap_bytes()
            / super::CYCLE_ROOM
            / (super::ALLOCATION_GRANULES as usize * crate::heap::cage::GRANULE);
        self.cycle_text_from = self.strings.made();
        self.cycle_text_most = super::PROMOTE_TEXT_ROOM.min(self.heap_bytes().saturating_mul(2));
        self.allow_cycle_text();
        let began = Instant::now();
        let through = marker.slice(None, super::PROMOTE_FIRST);
        self.gc_time += began.elapsed();
        self.lend_cycle(true);
        // No helper rings for a marking that was through before it came.
        if through {
            self.interrupt().collect();
        }
    }

    /// Room for the text the program makes while helpers mark ([`Engine::pace_to_budget`]).
    ///
    /// What is left of the cycle's, at most twice the heap it began on, as nothing is freed before
    /// the finish and the heap grows by what each round makes old. The collector begins a cycle on
    /// a large heap only, a stress switch on any.
    pub(super) fn allow_cycle_text(&mut self) {
        let room = self.cycle_text_most.saturating_sub(self.cycle_text());
        self.strings.allow_more(room);
        self.pace_to_budget(self.heap_figure(), self.memory_budget());
    }

    /// The text made since the flushing cycle began, all made since the sweep where one came in
    /// between.
    pub(super) fn cycle_text(&self) -> usize {
        let made = self.strings.made();
        made.checked_sub(self.cycle_text_from).unwrap_or(made)
    }

    /// A round of the cycle under way (`--flush-young`), with the helpers held.
    ///
    /// New cells go old and go to the helpers with roots and written cells ([`Engine::regray`],
    /// [`Marking::hold`]), answering the cells, marks and rounds found through.
    ///
    /// [`Marking::hold`]: super::concurrent::Marking::hold
    pub(super) fn cycle_round(&mut self) -> (usize, usize, u32) {
        let began = Instant::now();
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return (0, 0, 0);
        };
        let through = cycle.marker.done();
        #[cfg(test)]
        let through = through && !self.never_through;
        cycle.throughs += u32::from(through);
        let throughs = if through { cycle.throughs } else { 0 };
        // Helpers through with a marking give back their loan before the round lays anything in.
        if through {
            drop(cycle.helpers.take());
        }
        let marker = std::sync::Arc::clone(&cycle.marker);
        let mut tracer = std::mem::take(&mut cycle.tracer);
        marker.hold();
        let marked = marker.counted();
        let new = self.promote();
        self.mark_roots(&mut tracer);
        // The arenas are the finish's to mark, as where the cycle began.
        self.shapes.clear_marks();
        self.symbols.clear_marks();
        self.scope_infos_held.clear_marks();
        self.functions.clear_marks();
        self.codes.clear_marks();
        self.patterns.clear_marks();
        let again: usize = self.regray(&mut tracer).iter().sum();
        let (cells, rest): (Vec<Item>, Vec<Item>) = tracer
            .work
            .drain(..)
            .partition(|item| matches!(item, Item::Object(_) | Item::Scope(_) | Item::String(_)));
        tracer.work.extend(rest);
        let limits = [
            self.objects.cycle_view(),
            self.scopes.cycle_view(),
            self.strings.cycle_view(),
            self.runs.with(|runs| runs.cycle_view()),
        ]
        .map(crate::heap::cage::CycleView::limit);
        marker.release(&cells, limits);
        if let Some(mut cycle) = self.incremental.cycle.take() {
            cycle.tracer = tracer;
            self.note_slice(&mut cycle, began.elapsed());
            self.incremental.cycle = Some(cycle);
        }
        if through {
            self.lend_marking();
        }
        (new + again, marked, throughs)
    }

    /// The cycle under way lent to the helpers ([`Engine::begin_concurrent_cycle`]).
    pub(crate) fn lend_cycle(&mut self, soon: bool) {
        // Armed if no host has, the finish is asked for through it.
        let interrupt = self.interrupt();
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return;
        };
        if soon {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the first interrupt a cycle is told of is the one it keeps"
            )]
            let _ = cycle.marker.interrupt.set(interrupt);
        }
        self.lend_marking();
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return;
        };
        if let (Some(counts), Some(_)) = (cycle.counts.as_deref_mut(), &cycle.helpers) {
            counts.lent = Some((Instant::now(), super::concurrent::threads()));
        }
        self.incremental.stats.concurrent += 1;
    }

    /// Lends the current cycle's marking to the helpers, at its start and after each round.
    fn lend_marking(&mut self) {
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return;
        };
        let lent = std::sync::Arc::clone(&cycle.marker);
        cycle.helpers = crate::heap::helper_threads::helpers().start(
            super::concurrent::threads(),
            std::sync::Arc::new(move |_| lent.help()),
        );
    }

    /// Stops and takes in the cycle's marking (`engine::concurrent`), first thing in the pause.
    ///
    /// What it marked unwalked goes to the finish ([`Engine::walk_deferred`]), and its layouts,
    /// states and scope descriptions are marked.
    pub(crate) fn take_marking(&mut self) {
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return;
        };
        cycle.marker.stop();
        drop(cycle.helpers.take());
        // What the helpers rang for is this pause, so the ring is cleared lest it end the next
        // cycle.
        if let Some(interrupt) = cycle.marker.interrupt.get() {
            let _ = interrupt.take_collect();
        }
        cycle.done = cycle.marker.done();
        let found = cycle.marker.take();
        // `--trace-gc`, the lines the marking marked, read now that no helper marks.
        let lines = cycle.counts.is_some().then(|| {
            let counting = Instant::now();
            (self.marked_lines(), counting.elapsed())
        });
        let Some(cycle) = self.incremental.cycle.as_deref_mut() else {
            return;
        };
        if let (Some(counts), Some((lines, counting))) = (cycle.counts.as_deref_mut(), lines) {
            counts.marked = (found.counted, lines * crate::heap::cage::LINE);
            counts.left = found.left;
            counts.passed = found.passed;
            counts.counting = counting;
            if let (Some((lent, _)), Some(ended)) = (counts.lent, found.ended) {
                counts.marked_for = ended.saturating_duration_since(lent);
            }
        }
        let tracer = &mut cycle.tracer;
        tracer.deferred.extend(found.deferred);
        for item in found.later {
            tracer.push(item);
        }
        tracer.counted += found.counted;
        tracer.outside += found.outside;
        let marker = &cycle.marker;
        marker
            .shapes
            .each(|id| tracer.shape(crate::heap::shape::ShapeId::from_raw(id)));
        marker
            .functions
            .each(|id| tracer.function(crate::heap::object::FunctionId::from_raw(id)));
        let infos = &self.scope_infos_held;
        marker.infos.each(|id| {
            let id = crate::heap::scope::ScopeInfoId::from_raw(id);
            if !infos.mark(id) {
                super::trace_scope_names(infos.get(id), tracer);
            }
        });
    }

    /// Whether a period of `budget` fits beginning a cycle, as the last beginning took.
    pub(crate) fn cycle_fits(&self, budget: Duration) -> bool {
        self.incremental.last_begin <= budget
    }

    /// One marking slice to `deadline`, finishing where done and it fits, answering whether it did.
    pub(crate) fn cycle_slice(&mut self, budget: Duration, deadline: Instant) -> bool {
        let Some(mut cycle) = self.incremental.cycle.take() else {
            return false;
        };
        // Finished at once where marked and finishing fits, or the cycle waited long enough for a
        // period it fits. A helper-marked cycle is left to them (`engine::concurrent`).
        cycle.done = cycle.marker.done();
        if cycle.done
            && (cycle.waited >= FINISH_WAITS
                || Instant::now() + self.finish_cost(&cycle) <= deadline)
        {
            self.incremental.cycle = Some(cycle);
            self.collect();
            return true;
        }
        if cycle.helpers.is_some() {
            self.incremental.cycle = Some(cycle);
            return false;
        }
        // No slice walks again what was written (`Tracer::deferring`), the old cells written since
        // the collection before the cycle are the finish's way to the young cells they hold.
        let started = Instant::now();
        // The marking stops a tenth of the period short of the deadline, the finish that may follow
        // in the period is priced against what is left of it.
        cycle.done = cycle.marker.slice(
            Some(
                deadline
                    .checked_sub(budget / 10)
                    .expect("a deadline a tenth of a budget away"),
            ),
            usize::MAX,
        );
        let took = started.elapsed();
        self.note_slice(&mut cycle, took);
        let finish = self.finish_cost(&cycle);
        let done = cycle.done;
        let fits = Instant::now() + finish <= deadline;
        if done && !fits {
            cycle.waited += 1;
        }
        self.incremental.cycle = Some(cycle);
        if done && fits {
            self.collect();
            return true;
        }
        false
    }

    /// Whether the cycle under way has marked all its marking reaches.
    #[cfg(test)]
    pub(crate) fn cycle_marked(&self) -> bool {
        self.incremental
            .cycle
            .as_ref()
            .is_some_and(|cycle| cycle.marker.done())
    }

    /// What finishing `cycle` costs, grown with the heap from the last finish and major.
    ///
    /// Never less than the roots twice, with a tenth on top.
    fn finish_cost(&self, cycle: &Cycle) -> Duration {
        let grown = (self.heap_bytes() as f64 / self.incremental.major_heap.max(1) as f64).max(1.0);
        let again = self.incremental.again.mul_f64(grown).max(cycle.roots * 2);
        (again + self.incremental.major_tail.mul_f64(grown)) * 11 / 10
    }

    /// A slice of a few hundred items for `ROCKJUMPER_GC_STRESS_INCREMENTAL`, where one was due.
    pub(super) fn stress_slice(&mut self) {
        let Some(mut cycle) = self.incremental.cycle.take() else {
            return;
        };
        let started = Instant::now();
        cycle.done = cycle.marker.slice(None, STRESS_ITEMS);
        let took = started.elapsed();
        self.note_slice(&mut cycle, took);
        self.incremental.cycle = Some(cycle);
        self.collection_taken();
        self.take_allocations();
    }

    /// What a slice of `took` adds to the counts.
    fn note_slice(&mut self, cycle: &mut Cycle, took: Duration) {
        if self.incremental.records.is_some() {
            let used = self.heap_held().0;
            let mut spent = [Duration::ZERO; super::GC_PHASES.len()];
            spent[2] = took;
            self.note_gc(
                crate::host::memory::GcKind::Marking,
                "a slice of marking",
                Instant::now()
                    .checked_sub(took)
                    .expect("the slice began after the clock did"),
                used,
                0,
                spent,
                0,
            );
        }
        cycle.slices += 1;
        cycle.marking += took;
        cycle.longest = cycle.longest.max(took);
        self.incremental.stats.slices += 1;
        self.incremental.stats.longest_slice = self.incremental.stats.longest_slice.max(took);
        self.gc_time += took;
        self.gc_phases[2] += took;
    }

    /// Runs `work` as an idle period's (`Engine::idle_notification`).
    pub(crate) fn in_idle_period<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        self.incremental.in_idle = true;
        let answer = work(self);
        self.incremental.in_idle = false;
        answer
    }

    /// Whether a collection in an idle period left the walk of the heap owed.
    pub(crate) fn walk_owed(&self) -> bool {
        self.incremental.walk_owed
    }

    /// Whether the heap could be past half the host's budget.
    pub(super) fn might_pass_budget(&self) -> bool {
        let incremental = &self.incremental;
        if incremental.walked_heap == 0 {
            return true;
        }
        let grown = (self.heap_bytes() as f64 / incremental.walked_heap as f64).max(1.0);
        let held = self
            .walked_memory
            .saturating_sub(incremental.walked_external) as f64
            * grown;
        let estimate = (held as usize)
            .saturating_add(self.external_bytes)
            .saturating_add(self.noted_since_walk);
        // The counters' figure too, which sees the text held outside the strings' cage grow where
        // the cages' growth does not.
        estimate > self.memory_budget() / 2 || self.heap_figure() > self.memory_budget() / 2
    }

    /// Does the heap walk an idle-period collection left owed, where it fits `budget`.
    ///
    /// See `Engine::walk_memory`. Answers whether it was done.
    pub(crate) fn owes_memory_walk(&mut self, budget: Duration) -> bool {
        let incremental = &self.incremental;
        if !incremental.walk_owed || incremental.walked_heap == 0 {
            return false;
        }
        let grown = (self.heap_bytes() as f64 / incremental.walked_heap as f64).max(1.0);
        if incremental.last_walk.mul_f64(grown) > budget {
            return false;
        }
        self.incremental.walk_owed = false;
        let walked = Instant::now();
        let memory = self.walk_memory();
        self.heap_full = self.past_budget_walked(memory);
        self.incremental.last_walk = walked.elapsed();
        if self.heap_full {
            self.jit.ring();
            self.native_check_at = 0;
            self.owe_between_jobs();
        }
        true
    }

    /// Gives the cycle under way up for a full collection, now or owed.
    pub(crate) fn abandon_cycle(&mut self) {
        self.take_marking();
        if self.incremental.cycle.take().is_some() {
            self.incremental.stats.abandoned += 1;
            self.each_cage(crate::heap::cage::Cage::abandon_cycle);
            self.force_major = true;
            self.major_why = "a cycle given up";
        }
    }

    /// Walks the old cells the marking left to the finish (`engine::concurrent`), in its pause.
    pub(super) fn walk_deferred(&mut self, tracer: &mut Tracer) {
        tracer.deferring = false;
        tracer.from(21);
        for item in std::mem::take(&mut tracer.deferred) {
            match item {
                Item::Object(id) => {
                    self.objects.unmark(id);
                    tracer.object(id);
                }
                Item::Scope(id) => {
                    self.scopes.unmark(id);
                    tracer.scope(id);
                }
                Item::String(id) => {
                    self.strings.unmark(id);
                    tracer.string(id);
                }
                _ => unreachable!("only cells of a cage are left for the finish"),
            }
        }
    }

    /// Grays what was written since marked, answering the cells per cage ([`Counts::again`]).
    pub(super) fn regray(&mut self, tracer: &mut Tracer) -> [usize; 3] {
        let mut again = [0; 3];
        tracer.from(13);
        let cells = self.objects.cage_mut().take_marked_written();
        again[0] += cells.len();
        for handle in cells {
            let id = ObjectId::from_raw(handle);
            self.objects.unmark(id);
            tracer.object(id);
        }
        tracer.from(14);
        let cells = self.scopes.cage_mut().take_marked_written();
        again[1] += cells.len();
        for handle in cells {
            let id = ScopeId::from_raw(handle);
            self.scopes.unmark(id);
            tracer.scope(id);
        }
        tracer.from(17);
        let cells = self.strings.cage_mut().take_marked_written();
        again[2] += cells.len();
        for handle in cells {
            let id = StringId::from_raw(handle);
            self.strings.unmark(id);
            tracer.string(id);
        }
        // An arena's barrier is every mutable reach, walked or not, only what was walked is walked
        // again, the rest when the marking reaches it.
        tracer.from(15);
        for id in self.functions.take_written() {
            if self.functions.is_marked(id) {
                self.functions.unmark(id);
                tracer.function(id);
            }
        }
        tracer.from(16);
        for id in self.codes.take_written() {
            if self.codes.is_marked(id) {
                self.codes.unmark(id);
                tracer.code(id);
            }
        }
        tracer.from(18);
        let dirty: Vec<u32> = self.dirty_internals().collect();
        self.dirty_internals.clear();
        for index in dirty {
            self.walk_internal(index, tracer);
        }
        tracer.from(12);
        for id in self.shapes.take_fresh_ids() {
            tracer.shape(id);
        }
        again
    }

    /// What finishing a cycle walks again before the roots. See the module.
    ///
    /// Answers [`Engine::regray`]'s counts.
    pub(super) fn walk_again(&mut self, tracer: &mut Tracer) -> [usize; 3] {
        let again = self.regray(tracer);
        tracer.realms_traced.clear();
        self.trace_bodies_again(tracer);
        again
    }

    /// Counts the young cells the marking marked before its marks become the cages'.
    ///
    /// See [`Counts::young`].
    pub(super) fn count_young_marked(&mut self, counts: &mut Counts) {
        let counting = Instant::now();
        let mut cage = 0;
        self.each_cage(|held| {
            counts.young[cage] = held.young_marked();
            cage += 1;
        });
        counts.counting += counting.elapsed();
    }

    /// Makes every young cell old where it stands ([`Cage::promote`]), answering the cells.
    ///
    /// [`Cage::promote`]: crate::heap::cage::Cage::promote
    pub(super) fn promote(&mut self) -> usize {
        let mut cells = 0;
        self.each_cage(|held| cells += held.promote());
        self.made_old |= cells != 0;
        cells
    }
}

/// `--trace-gc`'s lines for a finished cycle ([`Counts`]), in a line of their own.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn say(
    counts: &Counts,
    allocated: usize,
    wall: Duration,
    took: Duration,
    spent: &[Duration; super::GC_PHASES.len()],
) {
    let ms = |time: Duration| time.as_secs_f64() * 1e3;
    let by_cage = |cells: &[usize]| {
        cells
            .iter()
            .zip(CAGES)
            .map(|(cells, cage)| format!("{cage} {cells}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let stamp = format!(
        "[{}:0x0] {:10.1} ms:",
        std::process::id(),
        crate::switches::since_start()
    );
    let allocated = allocated.saturating_sub(counts.heap);
    let (objects, bytes) = counts.marked;
    let marked = format!(
        "marked {objects} objects, {:.1} MB of lines",
        bytes as f64 / 1e6
    );
    let helpers = match counts.lent {
        Some((_, helpers)) => format!(
            "{helpers} helpers {marked} in {:.2} ms",
            ms(counts.marked_for)
        ),
        None => format!("slices on this thread {marked}"),
    };
    // What the marking marked for each byte the program made meanwhile, past one, a round of
    // marking ends with less left to mark than it began with.
    let k = if allocated == 0 {
        "k = - by bytes".to_string()
    } else {
        format!("k = {:.2} by bytes", bytes as f64 / allocated as f64)
    };
    let left = counts
        .left
        .iter()
        .zip(Left::NAMES)
        .map(|(cells, why)| format!("{why} {cells}"))
        .collect::<Vec<_>>()
        .join(", ");
    // What marks, the roots and what is walked again, queued, and the drain. The rest of the pause
    // is the weak tables, the sweep and what follows it.
    let (queued, drained) = (spent[0] + spent[1], spent[2]);
    eprintln!(
        "{stamp} cycle: {helpers}; the program made {:.1} MB in the {:.2} ms since it began ({k}); young cells met and passed over: {}; left to the finish: {left}; \
         written and walked again: objects {}, scopes {}, strings {}; young cells the finish marked: {} (counting took {:.2} ms of the pause); \
         finish {:.2} ms: marking {:.2} (roots and what is walked again {:.2}, drain {:.2}), everything else {:.2}",
        allocated as f64 / 1e6,
        ms(wall),
        counts.passed,
        counts.again[0],
        counts.again[1],
        counts.again[2],
        by_cage(&counts.young),
        ms(counts.counting),
        ms(took),
        ms(queued + drained),
        ms(queued),
        ms(drained),
        ms(took.saturating_sub(queued + drained)),
    );
}

/// The cages in [`Engine::each_cage`]'s order, as a trace names them.
const CAGES: [&str; 6] = [
    "objects",
    "scopes",
    "strings",
    "numbers",
    "runs",
    "wasm cells",
];

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::Engine;
    use crate::heap::object::ObjectId;

    #[test]
    fn a_template_created_after_its_code_was_marked_keeps_its_identity() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine.eval("function site(make) { if (make) return (strings => strings)`a${1}b`; return 0; } site(false);").expect("the compiled site, not yet used");
        let function = engine
            .eval("site")
            .expect("the function")
            .as_object()
            .expect("an object");
        let code = engine.code_of(function).expect("its code");
        engine.collect_major();
        engine.begin_cycle();
        for round in 0..1000 {
            if engine.cycle_marked() {
                break;
            }
            engine.stress_slice();
            assert!(round < 999, "marking never finished");
        }
        // The cycle marks no body (`engine::concurrent`), the finish walks the body and the array
        // it made since, as the major collection the cycle is.
        let _ = code;
        let first = engine
            .eval("site(true)")
            .expect("the first template object");
        let weak = engine.persist_weak(first);
        engine.eval("0").expect("drop the evaluation result");
        engine.run_microtasks();
        engine.collect();
        assert!(
            engine.gc_stats().incremental.finished_due > 0,
            "the incremental cycle finished"
        );
        assert_eq!(
            weak.get(),
            Some(first),
            "the marked body keeps its new cache entry"
        );
        assert_eq!(engine.eval("site(true)").expect("the same site"), first);
    }

    #[test]
    fn a_cycle_given_up_is_followed_by_a_full_collection() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine
            .eval("function kept() { return 1; }")
            .expect("a function");
        engine.collect_major();
        engine.begin_cycle();
        let _ = engine.make_aggregates();
        let majors = engine.majors;
        engine.collect();
        assert_eq!(
            engine.majors,
            majors + 1,
            "the collection after a cycle given up walks everything"
        );
        assert_eq!(
            engine.eval_to_string("kept()").expect("it runs").trim(),
            "1"
        );
    }

    #[test]
    fn weak_things_written_between_slices_are_noted_once() {
        let mut engine = Engine::new();
        // Both stress switches collect where this takes its slices.
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine
            .eval(
                "var keys = [], map = new WeakMap(), ref = new WeakRef({}), registry = new FinalizationRegistry(() => {}); \
                 for (var i = 0; i < 1000; i++) { var key = { i }; keys.push(key); map.set(key, { i }); }",
            )
            .expect("the weak things");
        engine.collect_major();
        let map = ObjectId::from_raw(engine.eval("map").expect("the map").as_handle());
        engine.begin_cycle();
        let mut rounds = 0;
        while !engine.cycle_marked() {
            engine.stress_slice();
            rounds += 1;
            assert!(rounds < 1000, "the marking never finished");
        }
        for round in 0..20 {
            engine
                .eval(&format!("map.round = {round}; ref.round = {round}; registry.round = {round}; map.set(keys[{round}], {{ round: {round} }})"))
                .expect("the writes");
            engine.stress_slice();
        }
        // The weak things are the finish's to note, the marking leaves a table's object to it
        // (`engine::concurrent`), and the finish walks it once with what was written.
        let _ = map;
        engine.collect();
        assert!(
            engine.incremental_stats().finished_due >= 1,
            "{:?}",
            engine.incremental_stats()
        );
        assert_eq!(
            engine
                .eval_to_string("map.get(keys[3]).round + map.get(keys[500]).i + map.round")
                .expect("the map"),
            "522"
        );
    }

    #[test]
    fn a_marked_cycle_waits_for_a_period_its_finish_fits_only_so_long() {
        let mut engine = Engine::new();
        // Both stress switches collect where this counts periods.
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine
            .eval("var kept = []; for (var i = 0; i < 10000; i++) kept.push({ i })")
            .expect("the heap");
        engine.collect_major();
        engine.begin_cycle();
        let mut rounds = 0;
        while !engine.cycle_marked() {
            engine.stress_slice();
            rounds += 1;
            assert!(rounds < 1000, "the marking never finished");
        }
        // A finish priced past every period, which a program writes between.
        engine.incremental.major_tail = Duration::from_secs(10);
        let finished = engine.incremental_stats().finished_idle;
        let mut periods = 0;
        while engine.cycling() {
            engine
                .eval(&format!("kept[{periods}].round = {periods}"))
                .expect("a write");
            assert!(engine.idle_notification(Duration::from_millis(1)));
            periods += 1;
            assert!(
                periods <= super::FINISH_WAITS + 1,
                "the cycle still waits after {periods} periods: {:?}",
                engine.incremental_stats()
            );
        }
        assert_eq!(
            periods,
            super::FINISH_WAITS + 1,
            "finished before it waited"
        );
        assert_eq!(engine.incremental_stats().finished_idle, finished + 1);
        assert_eq!(
            engine
                .eval_to_string("kept[3].round + kept[9999].i")
                .expect("the heap")
                .trim(),
            "10002"
        );
    }

    /// A cycle begun and finished in an idle period.
    fn finish_in_a_period(engine: &mut Engine) {
        engine.in_idle_period(|engine| {
            engine.begin_cycle();
            engine.collect();
        });
    }

    /// Makes the next collection a minor one in a period, advancing the major counter.
    fn next_is_minor(engine: &mut Engine) {
        while engine.collections.is_multiple_of(super::super::MAJOR_EVERY) {
            engine.in_idle_period(Engine::collect);
        }
    }

    #[test]
    fn a_finish_in_an_idle_period_leaves_the_walk_to_a_collection_outside_one() {
        let mut engine = Engine::new();
        // Both stress switches collect where this counts collections.
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        // Arrays of one literal among it, they share its run, which is weighed at its room.
        engine.eval("var kept = []; for (var i = 0; i < 100000; i++) kept.push(i % 100 ? { i } : [1, 2, 3])").expect("the heap");
        engine.collect_major();
        let walked = engine.walked_memory;
        assert!(walked > 0, "a major collection outside a period walks");
        // Under half the budget, nothing owed, the cycle's own marking weighed the heap.
        engine.set_memory_budget(walked * 4);
        engine.walked_memory = 0;
        finish_in_a_period(&mut engine);
        assert!(!engine.walk_owed(), "owed under half the budget");
        let weighed = engine.walked_memory;
        assert!(
            (1..walked * 2).contains(&weighed),
            "a cycle's marking weighed {weighed} where a walk found {walked}"
        );
        // Past half of it, owed, and neither walked nor weighed by what may count a cell twice.
        engine.set_memory_budget(walked * 3 / 2);
        finish_in_a_period(&mut engine);
        assert!(engine.walk_owed(), "not owed past half the budget");
        assert_eq!(engine.walked_memory, weighed, "a finish in a period walked");
        // A period too short for the walk takes no collection.
        engine.incremental.last_walk = Duration::from_secs(1);
        engine.gc_pending = true;
        let collections = engine.collections;
        engine.idle_notification(Duration::from_millis(10));
        assert_eq!(
            engine.collections, collections,
            "a period took a collection with the walk owed"
        );
        assert!(engine.walk_owed() && engine.gc_pending);
        // One long enough walks, and collects nothing.
        engine.incremental.last_walk = Duration::from_micros(1);
        assert!(engine.idle_notification(Duration::from_secs(1)));
        assert!(!engine.walk_owed() && !engine.heap_full);
        assert_eq!(engine.collections, collections);
        // Owed again, the next collection outside a period walks, a minor one too.
        finish_in_a_period(&mut engine);
        assert!(engine.walk_owed());
        next_is_minor(&mut engine);
        let majors = engine.majors;
        engine.walked_memory = 0;
        engine.collect();
        assert_eq!(engine.majors, majors, "a minor collection");
        assert!(
            engine.walked_memory > 0,
            "a minor collection with the walk owed walked nothing"
        );
        assert!(!engine.walk_owed() && !engine.heap_full && !engine.gc_pending);
        // And the heap past the budget, a minor one's figure, which counts the old set's garbage,
        // asks for a major collection, which walks and stops the program.
        finish_in_a_period(&mut engine);
        engine.set_memory_budget(walked / 2);
        next_is_minor(&mut engine);
        engine.collect();
        assert_eq!(engine.majors, majors + 1, "the finish");
        assert!(
            !engine.walk_owed() && !engine.heap_full,
            "a minor collection's figure stopped the program"
        );
        assert!(
            engine.gc_pending,
            "a minor collection's figure past the budget asked for nothing"
        );
        let said = engine
            .eval_to_string("var said = 'ran'; try { for (var j = 0; j < 1e6; j++) kept.length } catch (error) { said = error.message } said")
            .expect("the program");
        assert_eq!(
            said.trim_matches(['"', '\'']),
            "out of memory: the heap is full"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn text_made_since_the_walk_leaves_a_finish_in_a_period_owing_it() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        // A budget far off while the text is made, so that no collection walks it.
        engine.set_memory_budget(1 << 30);
        engine.eval("var kept = []").expect("the heap");
        engine.collect_major();
        let walked = engine.walk_memory();
        engine
            .eval("for (let i = 0; i < 600; i++) kept.push('x'.repeat(1 << 16) + i)")
            .expect("the text");
        // Not where a stress run finishes a cycle at every turn, each weighs the heap by its
        // marking, far under half that budget, which is no walk, and owes none.
        if !crate::switches::concurrent_stress() {
            assert_eq!(engine.walked_memory, walked, "a collection walked the text");
        }
        engine.set_memory_budget(64 << 20);
        finish_in_a_period(&mut engine);
        assert!(
            engine.walk_owed(),
            "thirty-seven megabytes of text past half a budget of sixty-four owed no walk"
        );
    }

    #[test]
    fn a_finish_that_fell_due_prices_the_next_by_what_it_walked_again() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine
            .eval("var kept = []; for (var i = 0; i < 200000; i++) kept.push({ i, next: i ? kept[i - 1] : null, data: [i] })")
            .expect("the heap");
        engine.collect_major();
        engine.begin_cycle();
        let started = crate::os::time::Instant::now();
        engine.collect();
        let due = started.elapsed();
        assert_eq!(
            engine.incremental_stats().finished_due,
            1,
            "{:?}",
            engine.incremental_stats()
        );
        engine.begin_cycle();
        while !engine.cycle_marked() {
            engine.stress_slice();
        }
        let cost = engine.finish_cost(engine.incremental.cycle.as_ref().expect("the cycle"));
        assert!(
            cost < due,
            "a finish priced at {cost:?} after one that fell due took {due:?}"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn what_a_body_of_dead_code_baked_in_goes_with_the_code() {
        let freed = |in_a_cycle: bool| -> bool {
            let mut engine = Engine::new();
            engine.stress_jit(2);
            engine
                .eval(
                    "var holder = { f: function () { return 1; } }; var callee = new WeakRef(holder.f); \
                     var caller = new Function('h', 'return h.f() + h.f();'); for (var i = 0; i < 200; i++) caller(holder);",
                )
                .expect("the caller, compiled");
            let callee = engine.eval("callee.deref()").expect("the callee");
            assert!(
                engine.a_body_names(ObjectId::from_raw(callee.as_handle())),
                "no compiled body names the callee: the premise of the test"
            );
            engine
                .eval("holder = null; caller = null;")
                .expect("both let go");
            if in_a_cycle {
                engine.begin_cycle();
                while !engine.cycle_marked() {
                    engine.stress_slice();
                }
                engine.collect();
                assert!(engine.incremental_stats().finished_due >= 1);
            } else {
                engine.collect_major();
            }
            engine
                .eval_to_string("callee.deref() === undefined")
                .expect("the weak reference")
                .trim()
                == "true"
        };
        if crate::switches::incremental_stress() != 0 || Engine::new().gc_stress != 0 {
            return;
        }
        assert!(
            freed(false),
            "a major collection taken whole kept the callee: the premise of the test"
        );
        assert!(
            freed(true),
            "a cycle kept what a body of code nothing holds baked in"
        );
    }

    #[test]
    fn a_finish_takes_the_helpers_rings_for_it() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine.eval("var kept = []; for (var i = 0; i < 20000; i++) kept.push({ i, next: i ? kept[i - 1] : null })").expect("the heap");
        engine.collect_major();
        engine.begin_concurrent_cycle(true);
        // Where no helper may take the marking, none rings.
        if engine
            .incremental
            .cycle
            .as_ref()
            .is_none_or(|cycle| cycle.helpers.is_none())
        {
            return;
        }
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !engine.cycle_marked() {
            assert!(
                std::time::Instant::now() < until,
                "the helpers never marked"
            );
            std::thread::yield_now();
        }
        // Each helper's ring given time to come, it rings as it leaves.
        std::thread::sleep(Duration::from_millis(20));
        engine.collect();
        assert_eq!(engine.incremental_stats().finished_due, 1);
        assert!(
            !engine.interrupt().take_collect(),
            "a ring for the finish outlived it"
        );
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn compiler_dependencies_keep_a_callees_old_realm_and_take_a_new_callee() {
        for in_a_cycle in [false, true] {
            let mut engine = Engine::new();
            if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
                return;
            }
            engine.stress_jit(2);
            let handle = engine.create_realm_handle();
            let realm = handle.index();
            let callee = engine
                .in_realm(realm, |engine| {
                    engine.eval("var remote = function () { return 13; }; remote;")
                })
                .expect("the frame's callee");
            let global = engine.global_object();
            let key = engine.key("remote");
            engine
                .define_own_property(
                    global,
                    key,
                    crate::Property::data(callee, crate::Attributes::DEFAULT),
                )
                .expect("publish the callee to the live benchmark realm");
            engine.eval(
                "var holder = {f: remote}; var caller = new Function('h', 'return h.f() + h.f();'); \
                 for (var i = 0; i < 200; i++) caller(holder);",
            ).expect("compile the cross-realm caller");
            assert!(
                engine.a_body_names(ObjectId::from_raw(callee.as_handle())),
                "a body must embed the old callee"
            );
            engine
                .eval("holder = null; remote = null;")
                .expect("release all benchmark references");
            drop(handle);
            engine.settle_realms();
            if in_a_cycle {
                engine.begin_cycle();
                while !engine.cycle_marked() {
                    engine.stress_slice();
                }
                engine.collect();
            } else {
                engine.collect_major();
            }
            assert!(
                engine.realm_is_alive(realm),
                "the caller's compiled dependency keeps the old realm"
            );
            engine.collect_major();
            engine.collect_major();
            assert_eq!(engine.eval_to_string(
                "var replacement = {f: function () {return 17;}}; \
                 for (var j = 0; j < 200; j++) { if (caller(replacement) !== 34) throw Error('past realm'); } \
                 caller(replacement);",
            ).expect("replace a callee whose realm and handles have been freed").trim(), "34");
        }
    }

    #[test]
    fn a_cycle_frees_the_instances_nothing_reaches() {
        // `(module (func (export "f")))`.
        const MODULE: &[u8] = &[
            0, 97, 115, 109, 1, 0, 0, 0, 1, 4, 1, 96, 0, 0, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 0, 10,
            4, 1, 2, 0, 11,
        ];
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        let bytes = engine.new_array_buffer(MODULE.to_vec());
        let global = engine.global_object();
        let key = engine.key("BYTES");
        engine
            .define_own_property(
                global,
                key,
                crate::Property::data(bytes, crate::Attributes::DEFAULT),
            )
            .expect("the bytes");
        engine
            .eval(
                "var module = new WebAssembly.Module(BYTES); \
                 for (var i = 0; i < 200; i++) new WebAssembly.Instance(module).exports.f(); 0",
            )
            .expect("instances nothing holds");
        engine.run_microtasks();
        engine.collect_major();
        engine
            .eval("for (var i = 0; i < 200; i++) new WebAssembly.Instance(module).exports.f(); 0")
            .expect("more of them");
        engine.collect();
        engine.begin_cycle();
        while !engine.cycle_marked() {
            engine.stress_slice();
        }
        engine.collect();
        assert!(
            engine.incremental_stats().finished_due > 0,
            "the cycle finished"
        );
        let counts = engine.wasm_store_counts();
        assert_eq!(counts.instances, 0, "{counts:?}");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn cycles_free_a_realm_only_its_compiled_layouts_name() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine.stress_jit(2);
        let handle = engine.create_realm_handle();
        let realm = handle.index();
        engine
            .in_realm(realm, |engine| {
                engine.eval(
                    "class Point { constructor(i) { this.x = i; this.y = i; } } \
                     var made = []; for (var i = 0; i < 2000; i++) made.push(new Point(i)); 0",
                )
            })
            .expect("a compiled constructor whose layouts name the realm's prototype");
        drop(handle);
        engine.settle_realms();
        // The first cycle keeps what the bodies name and drops them, the second frees the realm.
        for _ in 0..3 {
            engine.begin_cycle();
            while !engine.cycle_marked() {
                engine.stress_slice();
            }
            engine.collect();
        }
        assert!(
            engine.incremental_stats().finished_due > 0,
            "the cycles finished"
        );
        assert!(!engine.realm_is_alive(realm), "the realm is gone");
    }

    #[test]
    fn a_frames_gap_now_and_then_collects_young_garbage_no_threshold_asked_for() {
        let mut engine = Engine::new();
        if crate::switches::incremental_stress() != 0 || engine.gc_stress != 0 {
            return;
        }
        engine.collect_major();
        // Enough young garbage in either form of record, compact ones are a word shorter.
        let make = "var made = []; for (var i = 0; i < 24000; i++) made.push({ i }); made = null";
        engine.eval(make).expect("the heap");
        assert!(
            engine.allocations >= 16 * 1024 && engine.allocations < engine.gc_threshold / 2,
            "{} made against a threshold of {}",
            engine.allocations,
            engine.gc_threshold
        );
        let collections = engine.collections;
        assert!(
            !engine.idle_gap(Duration::from_millis(1)),
            "a short gap collected"
        );
        assert_eq!(engine.collections, collections);
        assert!(
            engine.idle_gap(Duration::from_millis(12)),
            "a frame's gap collected nothing"
        );
        assert!(engine.collections > collections);
        // Not under `ROCKJUMPER_GC_STRESS_CONCURRENT`, there the gap's collection began a cycle,
        // marked through in the pause that began it, and the next gap is the one to finish it in.
        if crate::switches::concurrent_stress() {
            return;
        }
        engine.eval(make).expect("the heap");
        let collections = engine.collections;
        assert!(
            !engine.idle_gap(Duration::from_millis(12)),
            "the next gap at once collected again"
        );
        assert_eq!(engine.collections, collections);
    }

    #[test]
    fn a_cycle_on_a_small_heap_lets_text_grow_by_the_heap_not_by_a_large_ones_room() {
        // Nothing is freed before a cycle's finish, and each level of a nested join leaves its
        // answer behind. The text a cycle lets the program make before its next round is sized for
        // the heaps the collector begins one on itself, many times a small one.
        let grown = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(|| {
                let mut engine = Engine::new();
                if crate::switches::incremental_stress() != 0
                    || crate::switches::concurrent_stress()
                    || engine.gc_stress != 0
                {
                    return 0;
                }
                engine.set_stack_budget(192 << 20);
                engine.set_max_call_depth(1 << 20);
                engine
                    .eval("var a = [1]; for (var i = 0; i < 10000; i++) a = [a, 2]; 0")
                    .expect("it nests");
                engine.collect_major();
                let before = engine.memory();
                engine.begin_concurrent_cycle(true);
                assert!(engine.cycling(), "a cycle is under way");
                assert_eq!(
                    engine.eval_to_string("String(a).length").expect("it joins"),
                    "20001"
                );
                engine.memory().saturating_sub(before)
            })
            .expect("a thread")
            .join()
            .expect("it ran");
        assert!(grown < 24 << 20, "the join held {} MB", grown >> 20);
    }

    #[test]
    fn a_cycle_its_helpers_never_finish_ends_once_its_text_reaches_twice_the_heap_it_began_on() {
        // Each round let the program make twice the heap in text, the heap grown by what the rounds
        // before made old, so rounds that never found the helpers through held hundreds of MB.
        let grown = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(|| {
                let mut engine = Engine::new();
                if crate::switches::incremental_stress() != 0
                    || crate::switches::concurrent_stress()
                    || engine.gc_stress != 0
                {
                    return 0;
                }
                engine.set_stack_budget(192 << 20);
                engine.set_max_call_depth(1 << 20);
                engine
                    .eval("var a = [1]; for (var i = 0; i < 20000; i++) a = [a, 2]; 0")
                    .expect("it nests");
                engine.collect_major();
                let before = engine.memory();
                engine.never_through = true;
                engine.begin_concurrent_cycle(true);
                assert!(engine.cycling(), "a cycle is under way");
                assert_eq!(
                    engine.eval_to_string("String(a).length").expect("it joins"),
                    "40001"
                );
                engine.memory().saturating_sub(before)
            })
            .expect("a thread")
            .join()
            .expect("it ran");
        assert!(grown < 24 << 20, "the join held {} MB", grown >> 20);
    }
}
