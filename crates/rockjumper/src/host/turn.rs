// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The event loop taken apart into the pieces a host drives itself.
//!
//! [`Engine::run_jobs`] is a complete loop for a shell, built from
//! [`Engine::run_microtasks`] and [`Engine::run_due_timers`], which a host with its
//! own loop calls directly. [`Engine::enqueue_microtask`] brings host work back, and nothing
//! waits unless asked to.
//!
//! [`Engine::run_jobs`]: crate::Engine::run_jobs
//! [`Engine::run_microtasks`]: crate::Engine::run_microtasks
//! [`Engine::run_due_timers`]: crate::Engine::run_due_timers
//! [`Engine::enqueue_microtask`]: crate::Engine::enqueue_microtask

use std::time::Duration;

use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::value::Value;

/// Why a turn of the loop ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Turn {
    /// Everything that could run has run, and nothing is waiting.
    Idle,
    /// Nothing more can run *now*, but a timer or a waiter is still to come.
    Waiting,
    /// The engine was terminated and will not run anything further until it is resumed.
    Terminated,
}

/// What [`Engine::next_job`] has made of the queue.
pub(crate) enum Step {
    /// Calls `callee` with `argument` and an `undefined` receiver, then [`Engine::finish_job`].
    ///
    /// `entry` is its body's start where the queue's walk already found it, else zero.
    Call {
        callee: Value,
        argument: Value,
        entry: usize,
    },
    /// Nothing is left to run.
    Done,
    /// The engine was terminated.
    Terminated,
    /// An async function's resume is at the head, for the jobs thunk.
    ///
    /// See [`Jit::hand_back`].
    ///
    /// [`Jit::hand_back`]: crate::jit::Jit::hand_back
    Machine,
}

impl Turn {
    /// Whether nothing is left to wait for, so the host need not come back.
    #[must_use]
    pub fn is_done(self) -> bool {
        !matches!(self, Self::Waiting)
    }
}

/// The event loop, microtasks and timers.
impl Engine {
    /// The microtask checkpoint, running every queued job until none remain.
    ///
    /// A host calls it after every piece of JavaScript it runs. A throwing job is reported through
    /// the host's hook, not propagated.
    pub fn run_microtasks(&mut self) -> Turn {
        let was = std::mem::replace(&mut self.draining, true);
        // A checkpoint taken from inside a job gives that job's place back when it is done.
        let running = self.stacks.task;
        // Each job runs in the context it kept, and the host's own is back once they are done.
        // It is held as a root meanwhile, since the world then holds the running job's and a job
        // may collect.
        let rooted = self.roots.len();
        self.roots.push(self.continuation_data());
        // The first thing a checkpoint runs is not the job it was taken from.
        self.stacks.task.what = crate::trace::Task::NONE;
        let turn = self.drain_microtasks();
        self.stacks.task = running;
        let context = self.roots[rooted];
        self.roots.truncate(rooted);
        self.set_context_word(context.bits());
        self.draining = was;
        // The end of a checkpoint the host asked for is where the engine is idle, if it is
        // anywhere, the realms entered meanwhile stop being roots for that alone.
        self.settle_realms();
        self.repay_wasm_collection(&[]);
        turn
    }

    /// Runs `body` with a queue of `realm`'s jobs of its own, the queue there before set aside
    /// until it ends.
    ///
    /// node's `microtaskMode: 'afterEvaluate'`, where a context's jobs run once its code is done,
    /// not with the program's. `body` runs the code and then the jobs ([`Engine::run_microtasks`]).
    /// A job of another realm goes to the queue set aside. Once `body` ends, the realm's jobs still
    /// queued are dropped, and the queue set aside is the queue again.
    ///
    /// # Panics
    /// If `realm` is no realm alive.
    pub fn with_own_jobs<R>(&mut self, realm: usize, body: impl FnOnce(&mut Self) -> R) -> R {
        assert!(self.realm_is_alive(realm), "no such realm");
        self.set_jobs_aside(u32::try_from(realm).expect("a realm index"));
        self.take_in_own_jobs();
        let out = body(self);
        self.take_jobs_back();
        out
    }

    /// Gives `realm` a queue of jobs of its own for its life, as a V8 context of node's
    /// `microtaskMode: 'afterEvaluate'` has.
    ///
    /// A job whose realm is `realm` waits there, wherever it was queued, until code runs in the
    /// realm with its queue ([`Engine::with_own_jobs`]) and runs its jobs. Compiled code then
    /// queues no job itself, every one going where its realm says.
    ///
    /// # Panics
    /// If `realm` is no realm alive.
    pub fn give_own_jobs(&mut self, realm: usize) {
        assert!(self.realm_is_alive(realm), "no such realm");
        let realm = u32::try_from(realm).expect("a realm index");
        if !self.own_jobs.iter().any(|&(own, _)| own == realm) {
            self.own_jobs
                .push((realm, std::collections::VecDeque::new()));
        }
        self.jit_promise_unplain();
    }

    /// [`Engine::run_microtasks`], with the queue marked as being drained.
    ///
    /// Every job runs on an empty execution context stack, so what the code below the checkpoint
    /// runs is out of sight of the jobs' active script, whichever way a job is run.
    fn drain_microtasks(&mut self) -> Turn {
        let floor = std::mem::replace(&mut self.job_floor, self.frames.len());
        let turn = self.drain_microtasks_from_floor();
        self.job_floor = floor;
        turn
    }

    fn drain_microtasks_from_floor(&mut self) -> Turn {
        // A job's calls are made by no native, so they are not counted against the drainer.
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        // Each job runs in its own realm ([`Engine::job_realm`]), left only once the queue is
        // empty.
        let drained_in = self.realm_index;
        loop {
            // With compiled code the whole loop is one entry, it asks for each handler and calls it
            // without leaving, and comes back when there is nothing more to call. A realm's own
            // queue is walked here, where each job is asked whose it is.
            if self.jit.enabled && self.jit.jobs_at != 0 && !self.jobs_are_a_realm_s() {
                if self.run_jobs_compiled() == crate::jit::JOBS_TERMINATED {
                    self.running_native = running;
                    self.enter_realm(drained_in);
                    return Turn::Terminated;
                }
                break;
            }
            // The walk hands resumes and reactions back once the jobs thunk exists.
            let hands_back = !self.jobs_are_a_realm_s();
            let held = std::mem::replace(&mut self.jit.hand_back, hands_back);
            let step = self.next_job();
            self.jit.hand_back = held;
            match step {
                // A reaction with a program's handler is one call, a run of them one interpreter
                // entry.
                Step::Call {
                    callee, argument, ..
                } => match self.run_job_chain(callee, argument) {
                    Some(crate::jit::JOBS_TERMINATED) => {
                        self.running_native = running;
                        self.enter_realm(drained_in);
                        return Turn::Terminated;
                    }
                    Some(_) => {}
                    None => {
                        let answer = self.call_as_no_native(callee, Value::UNDEFINED, &[argument]);
                        self.finish_job(answer);
                    }
                },
                Step::Done => break,
                // The thunk is there now, the loop's top enters it.
                Step::Machine => {}
                Step::Terminated => {
                    self.running_native = running;
                    self.enter_realm(drained_in);
                    return Turn::Terminated;
                }
            }
        }
        self.enter_realm(drained_in);
        self.running_native = running;
        // `ClearKeptObjects`, what a `WeakRef` handed out during the turn stops being a root. The
        // specification puts this at the checkpoint, which is here.
        self.kept.clear();
        drop(self.kept_fresh.take());
        if self.terminating {
            Turn::Terminated
        } else if self.has_work() {
            Turn::Waiting
        } else {
            Turn::Idle
        }
    }

    /// The checkpoint's next call, paying what is owed between jobs first.
    ///
    /// Runs a job here unless it is a handler's call, which is handed back for the caller to make
    /// and [`Engine::finish_job`].
    #[inline]
    pub(crate) fn next_job(&mut self) -> Step {
        // A realm's own queue sends another realm's jobs to the queue set aside.
        if self.jobs_are_a_realm_s() {
            while self.send_front_job_aside() {}
        }
        match self.next_reaction() {
            Some(step) => step,
            None => self.next_job_walking(),
        }
    }

    /// The next job where it is just a program's reaction with nothing owed.
    ///
    /// What a promise chain is made of, so it skips the general walk's checks.
    #[inline]
    fn next_reaction(&mut self) -> Option<Step> {
        // A debt, or a hook watching promises (`World::jobs_owed`), the walk's.
        if self.owes_between_jobs() {
            return None;
        }
        let (handler, resolve, reject, value, target) = self.front_handler_reaction()?;
        let (realm, entry) = self.handler_facts(handler)?;
        // The budget is counted as the walk counts it, after the job is chosen. A step that trips
        // it is the walk's to report.
        if self.count_step().is_err() {
            return None;
        }
        self.drop_front_job();
        self.enter_realm(realm);
        self.stacks.task.what = crate::trace::Task::PLAIN;
        self.begin_reaction(handler, value, resolve, reject, target);
        Some(Step::Call {
            callee: handler,
            argument: value,
            entry,
        })
    }

    /// [`Engine::next_job`] for every job but the common one.
    #[inline(never)]
    fn next_job_walking(&mut self) -> Step {
        // Its frames hold no root, a job's values are rooted by what runs it, as without compiled
        // code, where nothing is scanned, but under the jobs thunk the scan reads these frames.
        crate::heap::stack::in_precise_frame(|bottom| {
            let precise = self.precise_frames.len();
            if let Some(own) = crate::heap::stack::words_down_to(bottom) {
                self.precise_frames.push(own);
            }
            let step = self.next_job_walked();
            self.precise_frames.truncate(precise);
            step
        })
    }

    /// [`Engine::next_job_walking`]'s loop, in its frame.
    #[inline(always)]
    fn next_job_walked(&mut self) -> Step {
        loop {
            use crate::builtins::promise::{adopt, reject_promise, resolve_promise};
            use crate::engine::Job;
            use crate::trace::Task;
            // What is owed between jobs is one word (`World::jobs_owed`), recomputed once found
            // paid.
            if self.owes_between_jobs() {
                if self.terminating {
                    self.clear_jobs();
                    return Step::Terminated;
                }
                // A program stopped for a full heap since the last job, asked of a collection here,
                // where no job is in hand. One that let go of what filled it carries on, one whose
                // heap stayed full ends the queue with the error reported, as the step budget does.
                if self.heap_stopped {
                    self.heap_stopped = false;
                    // With nothing queued there is nothing to end, and no collection to pay.
                    if self.jobs_len() > 0 {
                        self.collect_major_because("the heap was full");
                        let memory = self.walk_memory();
                        if self.past_budget_walked(memory) {
                            let error = self.heap_limit_error();
                            self.heap_stopped = false;
                            self.report_uncaught(error);
                            self.clear_jobs();
                            return Step::Done;
                        }
                    }
                }
                // Finalization callbacks are paid here, or handed to a host that schedules them, as
                // HTML's `HostEnqueueFinalizationRegistryCleanupJob`.
                if !self.pending_cleanups.is_empty() {
                    if self.cleanup_scheduler.is_some() {
                        self.schedule_cleanups();
                    } else {
                        self.run_finalization_cleanups();
                    }
                }
                if !self.pending_finalizers.is_empty() && self.run_pending_finalizers() {
                    continue;
                }
                // And the host is told which of its objects died, by class, if it asked to be told,
                // the sweep only queued their words. What the telling runs may queue more work.
                if self.host_classes.owed && self.host_classes.on_death.is_some() {
                    self.tell_host_deaths();
                    continue;
                }
                // Woken or timed-out waiters settle before the next job, so a polling loop cannot
                // starve them.
                if !self.waiters.is_empty() && self.settle_due_waiters() {
                    continue;
                }
                self.note_owed();
            }
            debug_assert!(
                self.owes_between_jobs() || !self.owed_now(),
                "a debt between jobs that `jobs_owed` does not say"
            );
            // The jobs thunk takes resumes and reactions itself, but not one it handed here, and
            // none while something is owed. Asked of each head, or one debt, long paid, would keep
            // the rest of a checkpoint here.
            if self.jit.hand_back && self.jit.enabled && self.jit.jobs_at != 0 {
                if self.jit.heads_kept > 0 {
                    self.jit.heads_kept -= 1;
                } else if !self.owes_between_jobs() && self.front_is_the_thunk_s() {
                    return Step::Machine;
                }
            }
            let Some(job) = self.pop_job() else {
                // With the queue empty, unhandled rejections are reported, the handler possibly
                // queuing more.
                if self.report_rejections() {
                    continue;
                }
                return Step::Done;
            };
            if let Err(error) = self.count_step() {
                // Reported rather than dropped, as the full heap's error is.
                self.report_uncaught(error);
                self.clear_jobs();
                return Step::Done;
            }
            // A program's reaction takes one read of its handler for what the loop needs.
            if let Job::Reaction {
                handler,
                own,
                resolve,
                reject,
                value,
                target,
                ..
            } = job
                && !own.is_the_engine_s()
                && self.on_promise.is_none()
                && let Some((realm, entry)) = self.handler_facts(handler)
            {
                self.enter_realm(realm);
                self.stacks.task.what = Task::PLAIN;
                self.begin_reaction(handler, value, resolve, reject, target);
                return Step::Call {
                    callee: handler,
                    argument: value,
                    entry,
                };
            }
            self.enter_realm(self.job_realm(&job));
            // The jobs a checkpoint is mostly made of are taken in a few steps each.
            match job {
                // A program's reaction is the loop caller's call to make, else the promise settles
                // as it came.
                Job::Reaction {
                    handler,
                    own,
                    resolve,
                    reject,
                    value,
                    rejecting,
                    target,
                } if !own.is_the_engine_s() && self.on_promise.is_none() => {
                    self.stacks.task.what = Task::PLAIN;
                    if self.is_callable(handler) {
                        self.begin_reaction(handler, value, resolve, reject, target);
                        return Step::Call {
                            callee: handler,
                            argument: value,
                            entry: 0,
                        };
                    }
                    if target.is_some() {
                        let depth = self.roots.len();
                        self.stacks.task.resolve = resolve;
                        self.stacks.task.target = target;
                        if rejecting {
                            reject_promise(self, target, value);
                        } else {
                            resolve_promise(self, target, value);
                        }
                        self.roots.truncate(depth);
                        self.stacks.task.what = Task::NONE;
                        continue;
                    }
                }
                // A thenable adopted, `then` called on it, in a job of its own, which a host
                // watching promises is told around.
                Job::Adopt {
                    promise,
                    then,
                    thenable,
                } if self.on_promise.is_none() => {
                    let depth = self.roots.len();
                    self.stacks.task.what = Task::ADOPT;
                    self.stacks.task.target = promise;
                    let answer = adopt(self, promise, then, thenable);
                    self.roots.truncate(depth);
                    self.stacks.task.what = Task::NONE;
                    if let Err(error) = answer {
                        self.report_uncaught(error);
                    }
                    continue;
                }
                _ => {}
            }
            // A job that throws has nobody to throw to, it is the host's to report.
            let answer = self.run_job(job);
            // Nothing between jobs is one, an error a finalizer's callback makes is not awaited by
            // the job before it.
            self.stacks.task.what = Task::NONE;
            if let Err(error) = answer {
                self.report_uncaught(error);
            }
        }
    }

    /// The interpreter's loop over reactions, as the jobs thunk is to compiled code.
    ///
    /// One dispatch-chain run, each returning frame replaced by the next
    /// ([`Engine::chain_next_job`]).
    fn run_job_chain(&mut self, callee: Value, argument: Value) -> Option<u8> {
        if self.jit.enabled {
            return None;
        }
        let (entry, floor) = (self.frames.len(), self.stack_top);
        if !self.push_job_frame(callee, argument) {
            return None;
        }
        let held = std::mem::replace(&mut self.job_chain, entry + 1);
        self.jit.jobs_stop = crate::jit::JOBS_DONE;
        let result = self.execute_entered(entry);
        self.job_chain = held;
        // Where the packet of the first call was, a frame's return puts it there, and an unwind
        // leaves it wherever it was.
        self.stack_top = floor;
        if let Err(error) = result {
            // The handler threw out of the frame this run was for, the reaction's promise is
            // rejected with it, and the loop goes on with a run of its own.
            self.finish_job(Err(error));
        }
        Some(self.jit.jobs_stop)
    }

    /// Finishes the returned frame's reaction with `result` and pushes the next handler's frame.
    ///
    /// Says whether a frame is there, `false` once nothing remains
    /// ([`Jit::jobs_stop`](crate::jit)).
    pub(crate) fn chain_next_job(&mut self, result: crate::JsResult) -> bool {
        // JavaScript runs from here to the next frame, so the chain is let go of meanwhile.
        let chain = std::mem::replace(&mut self.job_chain, 0);
        self.finish_job(result);
        loop {
            match self.next_job() {
                Step::Call {
                    callee, argument, ..
                } => {
                    if self.push_job_frame(callee, argument) {
                        self.job_chain = chain;
                        return true;
                    }
                    let answer = self.call_as_no_native(callee, Value::UNDEFINED, &[argument]);
                    self.finish_job(answer);
                }
                // Asked for by the jobs thunk only, which this is not.
                Step::Done | Step::Machine => {
                    self.jit.jobs_stop = crate::jit::JOBS_DONE;
                    return false;
                }
                Step::Terminated => {
                    self.jit.jobs_stop = crate::jit::JOBS_TERMINATED;
                    return false;
                }
            }
        }
    }

    /// What came of [`Engine::next_job`]'s call, settling the reaction's promise.
    pub(crate) fn finish_job(&mut self, answer: crate::JsResult) {
        if answer.is_err() {
            self.forget_thrown();
        }
        let (target, resolve) = (self.stacks.task.target, self.stacks.task.resolve);
        let answer = self.complete_reaction(answer);
        // A hook the handler installed hears of its end, no `Before` having gone to one.
        if self.on_promise.is_some() {
            self.after_unseen(target, resolve);
        }
        self.stacks.task.what = crate::trace::Task::NONE;
        if let Err(error) = answer {
            self.report_uncaught(error);
        }
    }

    /// Says that the host runs the microtask checkpoint, not the engine.
    ///
    /// Scripts then end without one, and the host calls [`Engine::run_microtasks`] where it wants,
    /// after a `nextTick` queue of its own, say. It must run it after all JavaScript.
    pub fn set_host_checkpoint(&mut self, host_owned: bool) {
        self.host_checkpoint = host_owned;
    }

    /// Runs every due timer, each followed by a checkpoint, and settles timed-out waits.
    ///
    /// Answers how many ran, waiting for nothing ([`Engine::next_timer_delay`]). A drawing loop
    /// uses [`Engine::run_next_due_timer`] or [`Engine::run_due_timers_until`].
    pub fn run_due_timers(&mut self) -> usize {
        let mut ran = 0;
        while !self.terminating && self.run_timer_task_due_by(crate::os::time::Instant::now()) {
            ran += 1;
        }
        ran
    }

    /// Runs the timer due first and the checkpoint after it, HTML's one task per turn.
    ///
    /// An `Atomics.waitAsync` timeout is one of them, as [`Engine::next_timer_deadline`] counts it.
    /// `false` where nothing is due.
    pub fn run_next_due_timer(&mut self) -> bool {
        !self.terminating && self.run_timer_task_due_by(crate::os::time::Instant::now())
    }

    /// Runs the timers due by `deadline` and by now, each followed by a checkpoint.
    ///
    /// Answers how many ran, for a host drawing a frame due at `deadline`.
    pub fn run_due_timers_until(&mut self, deadline: crate::os::time::Instant) -> usize {
        let mut ran = 0;
        while !self.terminating
            && self.run_timer_task_due_by(deadline.min(crate::os::time::Instant::now()))
        {
            ran += 1;
        }
        ran
    }

    /// One timer-source task due by `by` and its checkpoint, `false` where nothing is due.
    ///
    /// The first timer or an earlier `Atomics.waitAsync` timeout, which the checkpoint settles.
    fn run_timer_task_due_by(&mut self, by: crate::os::time::Instant) -> bool {
        let timer = self.earliest_due_timer(by);
        let wait = self
            .waiters
            .iter()
            .filter_map(|waiter| waiter.deadline)
            .filter(|&deadline| deadline <= by)
            .min();
        match (timer, wait) {
            (None, None) => return false,
            (Some(_), None) => self.run_soonest_timer(),
            (Some(due), Some(wait)) if due <= wait => self.run_soonest_timer(),
            // The wait came due first, the checkpoint below settles it.
            (_, Some(_)) => {}
        }
        self.run_microtasks();
        true
    }

    /// When the soonest known deadline comes due, on the monotonic clock, `None` for none.
    ///
    /// Not cut off at now, so a host can tell whether a timer or its frame came first.
    #[must_use]
    pub fn next_timer_deadline(&self) -> Option<crate::os::time::Instant> {
        self.timers
            .soonest()
            .map(|timer| timer.due)
            .into_iter()
            .chain(self.waiters.iter().filter_map(|waiter| waiter.deadline))
            .min()
    }

    /// [`Engine::next_timer_deadline`] in milliseconds since the epoch, for `Date.now()`.
    ///
    /// The wall clock says when, the monotonic clock fires. Sleep on [`Engine::next_timer_delay`].
    #[must_use]
    pub fn next_timer_due(&self) -> Option<f64> {
        let deadline = self.next_timer_deadline()?;
        let now = crate::os::time::Instant::now();
        let wall = crate::runtime::now_millis();
        Some(match deadline.checked_duration_since(now) {
            Some(left) => wall + left.as_secs_f64() * 1000.0,
            None => wall - now.duration_since(deadline).as_secs_f64() * 1000.0,
        })
    }

    /// How long until the soonest known deadline, `None` for none, zero when due.
    ///
    /// Counts `Atomics.waitAsync` timeouts too, for a host's `poll` timeout.
    #[must_use]
    pub fn next_timer_delay(&self) -> Option<Duration> {
        Some(
            self.next_timer_deadline()?
                .saturating_duration_since(crate::os::time::Instant::now()),
        )
    }

    /// Puts a callback on the microtask queue.
    ///
    /// How a host's finished work gets back into JavaScript, an I/O completion resolves a promise,
    /// and resolving a promise is a job. Also the engine half of `queueMicrotask`.
    pub fn enqueue_microtask(&mut self, callback: Value, args: Vec<Value>) {
        self.door(callback);
        self.door_all(&args);
        self.push_job(crate::engine::Job::Call(callback, args));
    }

    /// Whether anything is queued, due, or waited on.
    ///
    /// Whether the process has reason to stay alive, a pending unsettled promise being no work.
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.jobs_empty()
            || !self.timers.is_empty()
            || !self.waiters.is_empty()
            || !self.pending_cleanups.is_empty()
            || !self.pending_rejections.is_empty()
            || self.has_pending_finalizers()
    }

    /// Drives the whole loop, but gives up waiting after `limit`.
    ///
    /// [`Turn::Idle`] when everything ran, [`Turn::Waiting`] when the limit came first, and
    /// [`Turn::Terminated`] when the engine was stopped.
    pub fn run_jobs_for(&mut self, limit: Duration) -> Turn {
        let until = crate::os::time::Instant::now() + limit;
        loop {
            match self.run_microtasks() {
                Turn::Terminated => return Turn::Terminated,
                Turn::Idle => return Turn::Idle,
                Turn::Waiting => {}
            }
            if self.run_due_timer() {
                continue;
            }
            // Nothing is due or can become due, so waiting would be waiting for nothing.
            if !self.can_make_progress() {
                return Turn::Idle;
            }
            if crate::os::time::Instant::now() >= until {
                return Turn::Waiting;
            }
            // A host's request is acted on while the loop waits, so `terminate()` reaches a parked
            // worker.
            if self.poll_interrupt() {
                return Turn::Terminated;
            }
            // Something is still to come, so wait for the next timer or a short slice for waiters.
            let slice = Duration::from_millis(1);
            let pause = self
                .next_timer_delay()
                .map_or(slice, |delay| delay.min(slice));
            crate::os::time::sleep(pause.max(Duration::from_micros(50)));
        }
    }

    /// Whether anything outstanding could still happen.
    ///
    /// A timer comes round, a waiter settles by deadline or notify. One with neither will stay
    /// pending.
    #[must_use]
    pub(crate) fn can_make_progress(&self) -> bool {
        if !self.jobs_empty() || !self.timers.is_empty() || self.has_microtasks() {
            return true;
        }
        if self.waiters.iter().any(|waiter| waiter.deadline.is_some()) {
            return true;
        }
        // A deadline-free waiter is a reason to wait only while another agent could notify it.
        self.waits_for_others && !self.waiters.is_empty() && !self.cluster_ended()
    }

    /// Whether any microtask is queued right now, ignoring timers.
    #[must_use]
    pub fn has_microtasks(&self) -> bool {
        !self.jobs_empty()
            || !self.pending_cleanups.is_empty()
            || !self.pending_rejections.is_empty()
            || self.has_pending_finalizers()
    }
}
