// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the host is told about promises, unhandled rejections and where a callback came from.
//!
//! A rejection with no handler is reported after the microtask checkpoint, and a handler attached
//! later is [`Rejection::HandlerAdded`]. Request-scoped contexts are told when a promise is made
//! ([`PromiseEvent::Init`]) and before a reaction runs ([`PromiseEvent::Before`]), as V8's promise
//! hooks tell them. Unset hooks cost one branch per promise.

use crate::heap::object::ObjectId;
use crate::value::Value;

/// A promise rejected with nothing attached, waiting for the end of the checkpoint.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingRejection {
    /// The promise.
    pub(crate) promise: ObjectId,
    /// The realm HTML's tracker keeps, the running script's or else the running one.
    pub(crate) realm: u32,
    /// The source and position it was rejected at, read while the frames were there.
    pub(crate) place: Option<(crate::heap::string::StringId, u32)>,
    /// The host's context as it was rejected ([`crate::Engine::continuation_data`]).
    pub(crate) context: Value,
    /// For a reason that is no object, an error made as it was rejected, whose trace is the frames
    /// it was rejected in, else `undefined`.
    pub(crate) frames: Value,
}

/// Something that happened to a promise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum PromiseEvent {
    /// A promise was made, with its parent, else [`ObjectId::NONE`], as V8's `kInit` has them.
    ///
    /// The moment a host records whatever context is current, so that it can be restored when this
    /// promise's reactions run. The parent of `then`'s promise is its receiver. An `await` under a
    /// hook makes a promise of its own whose parent is the awaited promise, and a value that is no
    /// promise is awaited through one whose parent is the async function's.
    Init(ObjectId, ObjectId),
    /// A promise was settled, fulfilled or rejected, V8's `kResolve`.
    ///
    /// A promise resolved with a thenable is settled when the thenable answers.
    Settled(ObjectId),
    /// A reaction of this promise is about to run, or the job that adopts a thenable for it.
    ///
    /// The moment a host puts back the context it recorded at [`Self::Init`].
    Before(ObjectId),
    /// A reaction of this promise has finished.
    ///
    /// Always paired with a [`Self::Before`], including when the reaction threw.
    After(ObjectId),
}

impl PromiseEvent {
    /// Which promise it was about.
    #[must_use]
    pub fn promise(self) -> ObjectId {
        match self {
            Self::Init(promise, _)
            | Self::Settled(promise)
            | Self::Before(promise)
            | Self::After(promise) => promise,
        }
    }

    /// Its kind's bit in [`PromiseEvents::bits`].
    #[inline]
    const fn bit(self) -> u8 {
        match self {
            Self::Init(..) => PromiseEvents::INIT,
            Self::Settled(_) => PromiseEvents::SETTLED,
            Self::Before(_) => PromiseEvents::BEFORE,
            Self::After(_) => PromiseEvents::AFTER,
        }
    }
}

/// Which kinds of [`PromiseEvent`] a host hears of, as V8 keeps a hook of each kind apart.
///
/// An event of a kind left out costs one test, where V8 calls no hook for it either.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct PromiseEvents {
    /// [`PromiseEvent::Init`].
    pub init: bool,
    /// [`PromiseEvent::Settled`].
    pub settled: bool,
    /// [`PromiseEvent::Before`].
    pub before: bool,
    /// [`PromiseEvent::After`].
    pub after: bool,
}

impl PromiseEvents {
    /// Every kind.
    pub const ALL: Self = Self {
        init: true,
        settled: true,
        before: true,
        after: true,
    };

    const INIT: u8 = 1;
    pub(crate) const SETTLED: u8 = 2;
    const BEFORE: u8 = 4;
    const AFTER: u8 = 8;

    /// The kinds as the engine keeps them, a bit each.
    const fn bits(self) -> u8 {
        (if self.init { Self::INIT } else { 0 })
            | (if self.settled { Self::SETTLED } else { 0 })
            | (if self.before { Self::BEFORE } else { 0 })
            | (if self.after { Self::AFTER } else { 0 })
    }
}

/// A rejection the host should know about.
#[derive(Clone, Copy, Debug)]
#[expect(
    variant_size_differences,
    reason = "handed to the host's hook once per rejection and never stored"
)]
pub enum Rejection {
    /// Rejected, with nothing attached to hear of it by the end of the turn.
    ///
    /// What a runtime warns about, or ends the process over.
    Unhandled {
        /// The promise.
        promise: ObjectId,
        /// What it was rejected with.
        reason: Value,
        /// The realm that rejected it, the running script's, or the running realm's without one.
        ///
        /// HTML's `HostPromiseRejectionTracker` keeps that settings object, and
        /// `unhandledrejection` fires at its global.
        realm: usize,
        /// Whether it is the last rejection this checkpoint reports.
        ///
        /// HTML fires one checkpoint's events in a task of their own, so a host collects until
        /// this.
        last: bool,
        /// The host's context as it was rejected ([`crate::Engine::continuation_data`]).
        ///
        /// Node hands it to its `unhandledRejection` handling, which sees the request it came from.
        context: Value,
    },
    /// A handler was attached to a promise whose rejection had already been reported.
    ///
    /// What lets a host take back the warning it printed, the rejection was handled after all, just
    /// late.
    HandlerAdded {
        /// The promise.
        promise: ObjectId,
    },
}

impl Rejection {
    /// Which promise it was about.
    #[must_use]
    pub fn promise(self) -> ObjectId {
        match self {
            Self::Unhandled { promise, .. } | Self::HandlerAdded { promise } => promise,
        }
    }
}

/// What a promise has come to, with its result in the settled arms.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PromiseState {
    /// Not settled yet.
    Pending,
    /// Fulfilled, with this value.
    Fulfilled(Value),
    /// Rejected, with this reason.
    Rejected(Value),
}

/// What a host asked to be told about every promise.
pub type OnPromise = Box<dyn FnMut(&mut crate::Engine, PromiseEvent)>;

/// What a host asked to be told about rejections nobody handled.
pub type OnRejection = Box<dyn FnMut(&mut crate::Engine, Rejection)>;

/// Promises and their rejections.
impl crate::Engine {
    /// Asks to be told about every promise, made, settled, and around every reaction.
    ///
    /// The callback may do anything a native may, but must be fast, as every `await` makes a
    /// promise.
    pub fn set_on_promise(&mut self, hook: OnPromise) {
        self.set_on_promise_for(PromiseEvents::ALL, hook);
    }

    /// Asks to be told about the kinds of promise event in `events` alone.
    ///
    /// Every promise is made as under [`Self::set_on_promise`], an `await`'s own included, so a
    /// host that hears of some kinds sees the same promises V8 shows hooks of those kinds.
    pub fn set_on_promise_for(&mut self, events: PromiseEvents, hook: OnPromise) {
        self.on_promise = Some(hook);
        self.on_promise_events = events.bits();
        self.on_promise_changes = self.on_promise_changes.wrapping_add(1);
        // Every `await` is the hook's to hear about, none queues its own resume, nor does the jobs
        // thunk take one.
        self.jit_promise_unplain();
        self.owe_between_jobs();
    }

    /// Stops being told.
    pub fn clear_on_promise(&mut self) {
        self.on_promise = None;
        self.on_promise_events = 0;
        self.on_promise_changes = self.on_promise_changes.wrapping_add(1);
    }

    /// Asks to be told about rejections nothing handled.
    ///
    /// Called at the end of a microtask checkpoint, which is the moment after which the code that
    /// made the promise can no longer attach a handler to it.
    pub fn set_on_rejection(&mut self, hook: OnRejection) {
        self.on_rejection = Some(hook);
    }

    /// A promise the host settles later.
    ///
    /// For work finishing outside the program, settled by [`Self::resolve_promise`] or
    /// [`Self::reject_promise`]. Root it while the work runs ([`Api::root_object`]).
    ///
    /// [`Api::root_object`]: crate::Api::root_object
    pub fn new_pending_promise(&mut self) -> ObjectId {
        crate::builtins::new_promise_for_host(self)
    }

    /// Resolves a promise, as an executor's resolve function.
    ///
    /// A thenable is adopted from a job. A settled promise stays. Answers `false` for a
    /// non-promise.
    pub fn resolve_promise(&mut self, promise: ObjectId, value: Value) -> bool {
        self.door_object(promise);
        self.door(value);
        if !crate::builtins::is_host_promise(self, Value::from_object(promise)) {
            return false;
        }
        // Resolving reads `then` off the value, which may be a getter, which may collect.
        let guard = self.root_all(&[Value::from_object(promise), value]);
        crate::builtins::resolve_host_promise(self, promise, value);
        self.unroot(guard);
        true
    }

    /// Rejects a promise.
    ///
    /// A settled promise stays as it was. Answers `false` for a non-promise.
    pub fn reject_promise(&mut self, promise: ObjectId, reason: Value) -> bool {
        self.door_object(promise);
        self.door(reason);
        if !crate::builtins::is_host_promise(self, Value::from_object(promise)) {
            return false;
        }
        crate::builtins::reject_host_promise(self, promise, reason);
        true
    }

    /// What a promise has come to.
    ///
    /// `None` where the value is not a promise.
    #[must_use]
    pub fn promise_state(&self, promise: Value) -> Option<PromiseState> {
        if !self.admits(promise) || !crate::builtins::is_host_promise(self, promise) {
            return None;
        }
        Some(match crate::builtins::settled_host_promise(self, promise) {
            None => PromiseState::Pending,
            Some(Ok(value)) => PromiseState::Fulfilled(value),
            Some(Err(reason)) => PromiseState::Rejected(reason),
        })
    }

    /// Says the host has dealt with a promise's rejection, so it is not reported as unhandled.
    ///
    /// For a promise the host waits on itself, as a loader waits on a hook's answer. One already
    /// reported is taken back with [`Rejection::HandlerAdded`](crate::host::Rejection), as a
    /// handler added late is. Nothing happens to a value that is not a promise.
    pub fn mark_promise_handled(&mut self, promise: Value) {
        if !self.admits(promise) || !crate::builtins::is_host_promise(self, promise) {
            return;
        }
        crate::builtins::promise::mark_handled(self, promise);
    }

    /// The host's context, which every job carries from where it was made, `undefined` unset.
    ///
    /// V8's continuation-preserved embedder data. A `then`, an `await`, a thenable's adoption and a
    /// queued call keep what this is as they are made, and their job runs with it put back. A
    /// rejection nothing handles keeps it too ([`Rejection::Unhandled`]). A host keeps its
    /// request-scoped state here, an `AsyncLocalStorage`, with no hook on every promise.
    #[must_use]
    #[inline]
    pub fn continuation_data(&self) -> Value {
        Value::from_bits(self.context_word())
    }

    /// Sets the host's context, which jobs made from now on keep ([`Self::continuation_data`]).
    ///
    /// The engine holds it as a root. A checkpoint gives back the context it began with.
    ///
    /// # Panics
    /// Where `value` is not one of this engine's, as every value a host hands in is checked.
    #[inline]
    #[track_caller]
    pub fn set_continuation_data(&mut self, value: Value) {
        self.door(value);
        self.set_context_word(value.bits());
    }

    /// Tells the host what happened to a promise, if it asked for events of that kind.
    ///
    /// The kind is tested inline, as a host that hears some kinds is not told of the rest.
    #[inline]
    pub(crate) fn promise_event(&mut self, event: PromiseEvent) {
        if self.on_promise_events & event.bit() != 0 {
            self.promise_event_heard(event);
        }
    }

    /// Whether a settled promise is told of, a hook hearing [`PromiseEvent::Settled`].
    #[inline]
    pub(crate) fn hears_settled(&self) -> bool {
        self.on_promise_events & PromiseEvents::SETTLED != 0
    }

    /// [`Self::promise_event`] for a kind the host hears of.
    ///
    /// Takes the hook out for the length of the call, so that a hook which itself makes a promise
    /// does not reenter itself.
    #[inline(never)]
    fn promise_event_heard(&mut self, event: PromiseEvent) {
        let Some(mut hook) = self.on_promise.take() else {
            return;
        };
        // The hook may run the program, and a collection there frees a promise only a local holds.
        // The parent's root above the promise's goes with it.
        let held = self.root_object(event.promise());
        if let PromiseEvent::Init(_, parent) = event
            && parent.is_some()
        {
            self.root_object(parent);
        }
        let changes = self.on_promise_changes;
        self.in_host(|engine| hook(engine, event));
        self.unroot(held);
        // Back, unless the hook set or cleared one while it ran, a host that changed its mind
        // inside its own callback meant what it said, a hook stopped inside its call included.
        if self.on_promise_changes == changes {
            self.on_promise = Some(hook);
        }
        // An `await` the hook ran found no hook installed, and may have let compiled code queue
        // its own resumes again.
        self.jit_promise_unplain();
    }

    /// Tells a hook its handler installed of the reaction's end, as V8 asks for a hook at each point.
    #[cold]
    #[inline(never)]
    pub(crate) fn after_unseen(&mut self, target: ObjectId, resolve: Value) {
        let about = crate::builtins::promise::reaction_promise(self, target, resolve);
        if about.is_some() {
            self.promise_event(PromiseEvent::After(about));
        }
    }

    /// Notes a promise that was rejected with nothing attached to hear about it.
    ///
    /// Reported at the end of the checkpoint, as a handler has until the end of the turn to arrive.
    /// A promise settles once, so it is noted at most once.
    pub(crate) fn note_rejection(&mut self, promise: ObjectId) {
        if self.on_rejection.is_none() {
            return;
        }
        // The running script's realm, or the running realm where no script runs, what HTML's
        // tracker keeps as the promise is rejected.
        let realm = self
            .incumbent_realm()
            .unwrap_or_else(|| self.current_realm());
        // The rejection's message is made, now, since the frames are gone by the end of the turn.
        // The report waits for the host where that costs no allocation.
        let reason = crate::builtins::promise::unhandled_reason(self, promise);
        let place = reason.and_then(|reason| self.raw_rejection_place(reason));
        // A reason that is no object has no trace of its own, so the frames are kept now, as V8
        // keeps them in the rejection's message.
        let frames = if reason.is_some_and(|reason| !reason.is_object()) {
            let held = self.root_object(promise);
            // The engine's own `reject` a built-in called is no frame V8 shows, its trace starts
            // at `Promise.reject`, but a resolving function the program called is one.
            let by_native = self
                .stacks
                .natives
                .last()
                .is_some_and(|waiting| waiting.below == self.frames.len());
            let error = if by_native {
                self.plain_error_past_native("Unhandled Promise.")
            } else {
                self.plain_error("Unhandled Promise.")
            };
            self.unroot(held);
            error
        } else {
            Value::UNDEFINED
        };
        self.pending_rejections.push(PendingRejection {
            promise,
            realm: u32::try_from(realm).expect("a realm index"),
            place,
            context: self.continuation_data(),
            frames,
        });
    }

    /// The report of the rejection the host is told of, made as it was rejected.
    ///
    /// Where the program was, which the end of the turn no longer knows. Taken once.
    pub fn take_rejection_report(&mut self) -> Option<crate::host::ErrorReport> {
        self.report_in_hand.take()
    }

    /// Notes that a promise has been given a handler after all.
    ///
    /// One still waiting to be reported is passed over by the report, which sees it handled. The
    /// host is told if it has already been reported.
    pub(crate) fn note_handled(&mut self, promise: ObjectId) {
        if self.on_rejection.is_none() {
            return;
        }
        let Some(held) = self.reported_rejections.remove(&promise) else {
            return;
        };
        // A dead entry was another promise's, whose id this one has since been given.
        if held.get() == Some(Value::object(promise.raw())) {
            self.rejection_event(Rejection::HandlerAdded { promise });
        }
    }

    /// Reports every rejection still unhandled at the end of a checkpoint.
    ///
    /// Says whether it reported any, because a host's handler is arbitrary JavaScript and may have
    /// queued more work, so the checkpoint goes round again.
    pub(crate) fn report_rejections(&mut self) -> bool {
        if self.pending_rejections.is_empty() {
            return false;
        }
        // Prune the ones whose promise has since been collected, nothing can attach a handler to a
        // promise nothing holds, so there is nobody left to take the report back. Only once the
        // table has doubled, so a turn's few reports do not walk every one kept from before.
        if self.reported_rejections.len() >= (self.reported_live * 2).max(64) {
            self.reported_rejections.retain(|_, held| held.is_live());
            self.reported_live = self.reported_rejections.len();
        }
        let owed = self.pending_rejections.take();
        // Those still unhandled, first, so that the last of them can say it is.
        let owed: Vec<_> = owed
            .into_iter()
            .filter_map(|pending| {
                crate::builtins::promise::unhandled_reason(self, pending.promise)
                    .map(|reason| (pending, reason))
            })
            .collect();
        let reported = !owed.is_empty();
        let count = owed.len();
        // Off the list the collector reads, and a hook that runs the program may collect. A reason
        // is its promise's, the host's context each pending one keeps is only here.
        let promises: Vec<Value> = owed
            .iter()
            .flat_map(|(pending, _)| {
                [
                    Value::from_object(pending.promise),
                    pending.context,
                    pending.frames,
                ]
            })
            .collect();
        let held = self.root_all(&promises);
        for (at, (pending, reason)) in owed.into_iter().enumerate() {
            let promise = pending.promise;
            let weak = self.persist_weak(Value::object(promise.raw()));
            self.reported_rejections.insert(promise, weak);
            let mut report = self.rejection_report_at(reason, pending.place);
            report.stack = self.frames_of(pending.frames);
            self.report_in_hand = Some(report);
            self.rejection_event(Rejection::Unhandled {
                promise,
                reason,
                realm: pending.realm as usize,
                last: at + 1 == count,
                context: pending.context,
            });
            self.report_in_hand = None;
        }
        self.unroot(held);
        reported
    }

    /// Tells the host about one rejection, the hook taken out during the call.
    fn rejection_event(&mut self, rejection: Rejection) {
        let Some(mut hook) = self.on_rejection.take() else {
            return;
        };
        self.in_host(|engine| hook(engine, rejection));
        self.on_rejection = self.on_rejection.take().or(Some(hook));
    }
}
