// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stopping a program from outside, as a worker kill, a `vm` timeout or Ctrl-C needs.
//!
//! The interrupt rides on the step counter's test at every back edge and built-in loop
//! (`crate::Engine::count_step`), so a hot path stays one increment and one compare. Termination is
//! an ordinary `Err` with `crate::Engine::terminating` set, which no `try` catches, until
//! `crate::Engine::resume`.

use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// How many steps pass between two flag polls, once a host armed one.
///
/// Microseconds of latency, keeping the atomic load off the hot path.
pub(crate) const POLL: u64 = 4096;

/// What a host is told of a program whose steps ran out ([`crate::Engine::set_step_budget`]).
pub const OUT_OF_STEPS: &str = "this program ran for too long";

/// Nothing has been asked for.
const IDLE: u32 = 0;
/// The program is to stop and not resume.
const TERMINATE: u32 = 1;
/// The host wants its callback run at the next safepoint.
const REQUESTED: u32 = 2;
/// A sampler wants the stack read at the next safepoint (`host::profile`).
const SAMPLE: u32 = 4;
/// The helpers marked a cycle through, its finish owed at the next safepoint.
const COLLECT: u32 = 8;

/// A handle a host can use to stop an engine, from any thread.
///
/// Cloneable and [`Send`], since the stopping thread is rarely the running one.
#[derive(Clone, Debug)]
pub struct Interrupt(Arc<Shared>);

/// What every clone of a handle shares, the flags and the listening engines' doorbells.
#[derive(Debug)]
struct Shared {
    flags: AtomicU32,
    /// Zero until a termination is asked, the word compiled wasm loops read.
    stop: AtomicU32,
    bells: Bells,
}

/// The doorbells of the engines a handle stops, read at every compiled back edge.
///
/// Never removed while the handle lives, so a signal handler walks it without a lock
/// (`WorldCell::doorbell`, `jit::Doorbell`).
#[derive(Debug, Default)]
struct Bells {
    head: AtomicPtr<Bell>,
}

#[derive(Debug)]
struct Bell {
    word: crate::jit::Doorbell,
    next: *mut Bell,
}

impl Bells {
    fn push(&self, word: crate::jit::Doorbell) {
        let bell = Box::into_raw(Box::new(Bell {
            word,
            next: std::ptr::null_mut(),
        }));
        let mut head = self.head.load(Ordering::Acquire);
        loop {
            // SAFETY: `bell` is this thread's alone until the exchange below publishes it.
            unsafe { (*bell).next = head };
            match self
                .head
                .compare_exchange_weak(head, bell, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(now) => head = now,
            }
        }
    }

    /// Rings every doorbell, loads and one atomic `or` each, nothing that allocates or locks.
    fn ring(&self) {
        let mut at = self.head.load(Ordering::Acquire);
        while !at.is_null() {
            // SAFETY: every node was published whole by `push`, with `Release`, and is freed only
            // when the list is dropped, which nothing walking it, holding the handle, outlives.
            let bell = unsafe { &*at };
            bell.word.fetch_or(1, Ordering::Release);
            at = bell.next;
        }
    }
}

impl Drop for Bells {
    fn drop(&mut self) {
        let mut at = *self.head.get_mut();
        while !at.is_null() {
            // SAFETY: made by `Box::into_raw` in `push`, and dropped here once, the list is going.
            let bell = unsafe { Box::from_raw(at) };
            at = bell.next;
        }
    }
}

impl Default for Interrupt {
    fn default() -> Self {
        Self::new()
    }
}

impl Interrupt {
    /// A handle with nothing asked for.
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            flags: AtomicU32::new(IDLE),
            stop: AtomicU32::new(0),
            bells: Bells::default(),
        }))
    }

    /// Rings this engine's doorbell whenever the handle asks for anything.
    pub(crate) fn listen(&self, doorbell: crate::jit::Doorbell) {
        self.0.bells.push(doorbell);
    }

    /// Stops the engine as soon as it reaches a safepoint, uncatchably.
    ///
    /// Safe to call from any thread, including from a signal handler, and safe to call twice.
    pub fn terminate(&self) {
        self.0.flags.fetch_or(TERMINATE, Ordering::Release);
        self.0.stop.store(1, Ordering::Release);
        self.0.bells.ring();
    }

    /// Asks for the host's interrupt callback to run at the next safepoint.
    ///
    /// What a debugger's "pause" is, and what a host that wants to service its own queue in the
    /// middle of a long-running script uses. The program carries on afterwards.
    pub fn request(&self) {
        self.0.flags.fetch_or(REQUESTED, Ordering::Release);
        self.0.bells.ring();
    }

    /// Asks for a stack sample at the next safepoint (`host::profile`), as the sampler rings.
    pub(crate) fn sample(&self) {
        self.0.flags.fetch_or(SAMPLE, Ordering::Release);
        self.0.bells.ring();
    }

    /// Takes a requested sample, leaving the other flags for their poll.
    pub(crate) fn take_sample(&self) -> bool {
        self.0.flags.load(Ordering::Relaxed) & SAMPLE != 0
            && self.0.flags.fetch_and(!SAMPLE, Ordering::AcqRel) & SAMPLE != 0
    }

    /// Asks for a cycle's finish at the next safepoint ([`COLLECT`]).
    ///
    /// Each finishing helper rings, the finish taking what is left (`Engine::take_marking`).
    pub(crate) fn collect(&self) {
        self.0.flags.fetch_or(COLLECT, Ordering::Release);
        self.0.bells.ring();
    }

    /// Takes the finish asked for, if one was, as [`Interrupt::take_sample`] takes a sample.
    pub(crate) fn take_collect(&self) -> bool {
        self.0.flags.load(Ordering::Relaxed) & COLLECT != 0
            && self.0.flags.fetch_and(!COLLECT, Ordering::AcqRel) & COLLECT != 0
    }

    /// Whether a termination has been asked for.
    #[must_use]
    pub fn is_terminating(&self) -> bool {
        self.0.flags.load(Ordering::Acquire) & TERMINATE != 0
    }

    /// Takes back everything asked for, so the engine may run again.
    pub fn clear(&self) {
        self.0.flags.store(IDLE, Ordering::Release);
        self.0.stop.store(0, Ordering::Release);
    }

    /// Reads the flags and takes the one-shot ones, for the engine's cold path.
    ///
    /// Nothing asked costs one relaxed load. Another thread's flag is seen by the next poll.
    pub(crate) fn is_idle(&self) -> bool {
        self.0.flags.load(Ordering::Relaxed) == IDLE
    }

    /// The termination word, for a long operation to ask between its pieces.
    pub(crate) fn stop_atomic(&self) -> &AtomicU32 {
        &self.0.stop
    }

    /// Where the termination word is, for compiled wasm loops, kept alive by the handle's `Arc`.
    pub(crate) fn stop_word(&self) -> *const u32 {
        self.0.stop.as_ptr().cast_const()
    }

    /// Whether the engine was asked to stop, which a wait that blocks its thread reaches no
    /// safepoint to hear ([`Engine::poll_interrupt`]).
    ///
    /// [`Engine::poll_interrupt`]: crate::Engine::poll_interrupt
    pub(crate) fn stopping(&self) -> bool {
        self.0.flags.load(Ordering::Acquire) & TERMINATE != 0
    }

    pub(crate) fn take(&self) -> Flags {
        // The termination bit is sticky and the request bit is not, a request is serviced once, a
        // termination stands until the host says otherwise.
        let bits = self
            .0
            .flags
            .fetch_and(!(REQUESTED | SAMPLE | COLLECT), Ordering::AcqRel);
        Flags {
            terminate: bits & TERMINATE != 0,
            requested: bits & REQUESTED != 0,
            sample: bits & SAMPLE != 0,
            collect: bits & COLLECT != 0,
        }
    }

    /// Whether a callback or termination is asked, which compiled loops must leave for.
    pub(crate) fn wants_more_than_a_sample(&self) -> bool {
        self.0.flags.load(Ordering::Relaxed) & !(SAMPLE | COLLECT) != 0
    }
}

/// What one poll found.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flags {
    /// The program is to stop for good.
    pub(crate) terminate: bool,
    /// The host's callback is owed a turn.
    pub(crate) requested: bool,
    /// A profile's sample is owed.
    pub(crate) sample: bool,
    /// A cycle's finish is owed.
    pub(crate) collect: bool,
}

impl Flags {
    /// Whether anything was asked for at all, which is the common answer.
    pub(crate) fn is_idle(self) -> bool {
        !self.terminate && !self.requested && !self.sample && !self.collect
    }
}

/// What a host asked to be run when [`Interrupt::request`] is honored.
pub type OnInterrupt = Box<dyn FnMut(&mut crate::Engine)>;

/// The host's answer to whether it wants a turn, on a target where no thread can ring.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
static POLL_HOST: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Hands the engine a question to ask the host at every poll, on `wasm32-unknown-unknown`.
///
/// No thread there can ring an [`Interrupt`], since a page's other threads cannot write into this
/// module's memory. So an engine whose handle is armed asks `wanted` every 4096 steps instead, and
/// takes a `true` as [`Interrupt::request`], running the callback of
/// [`Engine::set_on_interrupt`](crate::Engine::set_on_interrupt). A page answers from a
/// `SharedArrayBuffer` its user interface writes. `false` where one was handed over already.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub fn set_poll(wanted: fn() -> bool) -> bool {
    POLL_HOST.set(wanted).is_ok()
}

/// Whether the host asked for its callback, which then stands requested on `interrupt`.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
fn host_wants_a_turn(interrupt: &Interrupt) -> bool {
    let wanted = POLL_HOST.get().is_some_and(|wanted| wanted());
    if wanted {
        interrupt.request();
    }
    wanted
}

/// A thread rings an engine where there are threads, so the host is never asked.
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
#[inline(always)]
fn host_wants_a_turn(_interrupt: &Interrupt) -> bool {
    false
}

/// Interrupting a program, terminating it, and its budget.
impl crate::Engine {
    /// A handle this engine can be stopped with, arming the poll if not armed.
    ///
    /// Arming costs a cold branch every 4096 steps. An engine nobody asked about never polls.
    pub fn interrupt(&mut self) -> Interrupt {
        let fresh = self.interrupt.is_none();
        let handle = self.interrupt.get_or_insert_with(Interrupt::new).clone();
        if fresh {
            handle.listen(self.jit.doorbell());
            crate::wasm::runtime::refresh_interrupt_words(self);
        }
        self.refresh_budget();
        handle
    }

    /// Uses a handle the host already has, so that one handle can stop several engines.
    ///
    /// What a runtime does when a single Ctrl-C, or a single request timeout, has to reach every
    /// worker it started.
    pub fn join_interrupt(&mut self, interrupt: &Interrupt) {
        self.interrupt = Some(interrupt.clone());
        interrupt.listen(self.jit.doorbell());
        crate::wasm::runtime::refresh_interrupt_words(self);
        self.refresh_budget();
    }

    /// Sets what runs when [`Interrupt::request`] is honored, at a safepoint.
    ///
    /// It has the engine in hand and may do anything a native may, as a debugger's pause blocks
    /// here.
    pub fn set_on_interrupt(&mut self, run: OnInterrupt) {
        self.on_interrupt = Some(run);
    }

    /// Stops this engine from this thread, as a host inside a native does.
    pub fn terminate(&mut self) {
        if let Some(interrupt) = &self.interrupt {
            interrupt.terminate();
        }
        self.begin_termination();
        self.jit.ring();
    }

    /// The word compiled wasm loops read to learn the program stops, else zero.
    pub(crate) fn interrupt_word(&self) -> *const u32 {
        static QUIET: AtomicU32 = AtomicU32::new(IDLE);
        self.interrupt
            .as_ref()
            .map_or_else(|| QUIET.as_ptr().cast_const(), Interrupt::stop_word)
    }

    /// Whether the engine has been terminated and will run nothing until it is resumed.
    #[must_use]
    pub fn is_terminating(&self) -> bool {
        self.terminating
    }

    /// Lets a terminated engine run again, the host's decision, never the program's.
    pub fn cancel_termination(&mut self) {
        // An engine a panic has crossed stays stopped, there is no state to go back to.
        if self.dead {
            return;
        }
        self.terminating = false;
        self.out_of_steps = false;
        if let Some(interrupt) = &self.interrupt {
            interrupt.clear();
        }
        self.refresh_budget();
    }

    /// Ends the program and marks the engine dead, as a caught panic does.
    ///
    /// The engine cannot go on, but the process and other engines live.
    pub(crate) fn die(&mut self) -> crate::value::Value {
        self.dead = true;
        self.begin_termination()
    }

    /// Whether a panic crossed this engine, making every call end at once.
    ///
    /// A host seeing this drops it and makes another. [`Engine::cancel_termination`] cannot clear
    /// it.
    ///
    /// [`Engine::cancel_termination`]: crate::Engine::cancel_termination
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Begins a termination, and hands back the value it travels as.
    ///
    /// [`Value::UNDEFINED`], since making an `Error` could run JavaScript while stopping it.
    ///
    /// [`Value::UNDEFINED`]: crate::Value::UNDEFINED
    pub(crate) fn begin_termination(&mut self) -> crate::value::Value {
        self.terminating = true;
        self.owe_between_jobs();
        // A watched evaluation stopped by a termination ends as one, the watched program going on
        // after.
        if let Some(watch) = self.effects.as_deref_mut() {
            watch.stopped = true;
            self.check_at = self.steps;
            self.native_check_at = self.steps;
            return crate::value::Value::UNDEFINED;
        }
        // A termination asked from inside the program makes the next step look. The jobs are
        // dropped where the queue next looks between them, if the termination still holds, so a
        // host that cancels it first, as node's vm does after a timeout, keeps every other job.
        self.check_at = self.steps;
        self.native_check_at = self.steps;
        // An agent that stops waits for nothing more, its `waitAsync`s leave the lists other agents
        // notify through, or a `notify` would count a waiter nobody is behind.
        let signals: Vec<_> = std::mem::take(&mut self.waiters)
            .into_iter()
            .map(|waiter| waiter.signal)
            .collect();
        crate::builtins::atomics::unpark_all(&signals);
        crate::value::Value::UNDEFINED
    }

    /// The steps a program has left, [`u64::MAX`] where there is no budget.
    ///
    /// See [`crate::Engine::set_step_budget`].
    #[must_use]
    pub fn step_budget(&self) -> u64 {
        if self.max_steps == u64::MAX {
            return u64::MAX;
        }
        self.max_steps.saturating_sub(self.steps)
    }

    /// Gives programs this many more steps from now, [`u64::MAX`] for no budget, the default.
    ///
    /// A step is a turn of a loop, in the interpreter and in compiled code alike, and a turn of a
    /// built-in's own loop, as `indexOf` walking an array or a regular expression backtracking.
    /// Straight code and calls take none, a call nesting too deep is [`crate::Engine::set_max_call_depth`]'s.
    ///
    /// Where the steps run out the program is terminated, which no `try` catches, and its
    /// evaluation answers an error. [`crate::Engine::is_out_of_steps`] then says why. The engine runs
    /// nothing more until it is given steps again, here, or its termination is cancelled
    /// ([`crate::Engine::cancel_termination`]).
    ///
    /// For a host that cannot let a program loop forever, a server running what users wrote.
    /// Compiled code counts every turn while there is a budget, so it gives up unrolling loops,
    /// and the code compiled before one was set is thrown away. It may count a loop's entry as a
    /// turn as well, a few steps more than the interpreter, never fewer.
    pub fn set_step_budget(&mut self, steps: u64) {
        let counted = self.max_steps != u64::MAX;
        self.max_steps = if steps == u64::MAX {
            u64::MAX
        } else {
            self.steps.saturating_add(steps)
        };
        // Code compiled with a budget polls every turn, without one it may skip, so it is built
        // again where that changes.
        if counted != (self.max_steps != u64::MAX) {
            self.discard_code();
        }
        // The steps given end the termination their running out began, never a host's own, which
        // its handle still says, as running out of steps sets nothing there.
        if self.out_of_steps
            && !self
                .interrupt
                .as_ref()
                .is_some_and(Interrupt::is_terminating)
        {
            self.cancel_termination();
        }
        self.refresh_budget();
        // Jobs the compiled loop would take itself are counted by the walk instead.
        self.note_owed();
    }

    /// Whether the engine stopped because its steps ran out ([`crate::Engine::set_step_budget`]).
    ///
    /// True from then until it is given steps again or its termination is cancelled.
    #[must_use]
    pub fn is_out_of_steps(&self) -> bool {
        self.out_of_steps
    }

    /// Ends the program whose steps ran out, as a termination no `try` catches.
    ///
    /// Its evaluation's error is [`crate::host::OUT_OF_STEPS`] to the host.
    pub(crate) fn run_out_of_steps(&mut self) -> crate::value::Value {
        self.out_of_steps = true;
        self.begin_termination()
    }

    /// Puts [`Engine::native_check_at`] back in step with the budget and the poll.
    ///
    /// Polled too where a host set a memory budget, which a built-in's loop growing an array's run
    /// hears only at its checkpoint ([`Engine::checkpoint`]).
    ///
    /// [`Engine::native_check_at`]: crate::Engine::native_check_at
    /// [`Engine::checkpoint`]: crate::Engine::checkpoint
    pub(crate) fn refresh_native_budget(&mut self) {
        self.native_check_at = if self.interrupt.is_none() && !self.budget_from_host() {
            self.max_steps
        } else {
            self.max_steps.min(self.steps.saturating_add(POLL))
        };
    }

    /// Resyncs the step thresholds with the budget, the poll and the compiler.
    ///
    /// [`Engine::check_at`] and [`Engine::native_check_at`], the fast paths' one
    /// writer.
    ///
    /// [`Engine::check_at`]: crate::Engine::check_at
    /// [`Engine::native_check_at`]: crate::Engine::native_check_at
    pub(crate) fn refresh_budget(&mut self) {
        self.refresh_native_budget();
        // Compiled loops count a budget a back edge at a time, each through the engine.
        if self.max_steps != u64::MAX {
            self.jit.ring();
        }
        // The new compiler looks at the loop that is turning every so many back edges, which is how
        // a hot loop in a body called once gets compiled.
        let looks = self.jit.enabled;
        self.check_at = if self.interrupt.is_none() && !looks {
            self.max_steps
        } else {
            let poll = if looks {
                POLL.min(crate::jit::LOOP_POLL)
            } else {
                POLL
            };
            self.max_steps.min(self.steps.saturating_add(poll))
        };
    }
}

impl crate::Engine {
    /// Whether nothing waits for [`Self::poll_interrupt`], a few loads where a host calls in.
    ///
    /// Never where the host is asked for its turn, which only the poll asks.
    #[inline]
    pub(crate) fn nothing_to_poll(&self) -> bool {
        cfg!(not(all(target_family = "wasm", target_os = "unknown")))
            && !self.terminating
            && self.profiler.is_none()
            && self.interrupt.as_ref().is_none_or(Interrupt::is_idle)
    }

    /// Acts on what the host has asked for, saying whether the engine must stop.
    ///
    /// Every safepoint's cold half, reached only where the fast compare tripped or a host just
    /// entered.
    pub(crate) fn poll_interrupt(&mut self) -> bool {
        self.poll_interrupt_with(true)
    }

    /// [`Self::poll_interrupt`] inside a built-in, which leaves the host's callback asked.
    ///
    /// The callback may run a program, which may collect, and a built-in between two of its steps
    /// holds values only its own frame names.
    pub(crate) fn poll_interrupt_in_native(&mut self) -> bool {
        self.poll_interrupt_with(false)
    }

    fn poll_interrupt_with(&mut self, callback: bool) -> bool {
        if self.terminating {
            return true;
        }
        // A load, not a clone and swap, since every call and reaction crosses this.
        let Some(interrupt) = &self.interrupt else {
            return false;
        };
        if interrupt.is_idle() && !host_wants_a_turn(interrupt) {
            // Where no thread rings for a profile (`wasm32`), the clock says when a sample is due.
            if self.profiler.is_some() {
                self.profile_tick(false);
            }
            return false;
        }
        let flags = interrupt.take();
        if flags.is_idle() {
            return false;
        }
        if flags.terminate {
            self.begin_termination();
            return true;
        }
        if flags.sample {
            self.profile_tick(true);
        }
        if flags.collect {
            self.gc_pending = true;
            self.jit.ring();
        }
        if !flags.requested {
            return false;
        }
        if !callback {
            // Asked again, for the next safepoint to answer.
            if let Some(interrupt) = &self.interrupt {
                interrupt.request();
            }
            return false;
        }
        // A request runs the host's callback, taken out meanwhile so it may reenter.
        if let Some(mut run) = self.on_interrupt.take() {
            self.in_host(|engine| run(engine));
            self.on_interrupt = self.on_interrupt.take().or(Some(run));
        }
        false
    }
}
