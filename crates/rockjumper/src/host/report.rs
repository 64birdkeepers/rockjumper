// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Exceptions nothing caught, told to the host.
//!
//! HTML's "report an exception", for one that reached the top of a script, a callback, a job or a
//! timer. [`ErrorReport`] is what an `ErrorEvent` carries, an error's `name`, `message` and first
//! frame or another value's text, built without running program code. A muted script's report is
//! the host's to reduce.

use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::source::Origin;
use crate::value::Value;

/// The span a rethrow is compiled with, see [`Engine::note_throw`].
///
/// [`Engine::note_throw`]: crate::Engine::note_throw
pub(crate) const RETHROW: u32 = u32::MAX;

/// What a page is told about an exception nothing caught.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ErrorReport {
    /// What an `ErrorEvent`'s `message` says, without a console's `Uncaught ` prefix.
    pub message: String,
    /// The file it was thrown in, empty when the engine does not know.
    pub file: String,
    /// The line from one, zero when unknown or placed at no line.
    pub line: u32,
    /// The column in UTF-16 units, counting from one, zero when unknown.
    pub column: u32,
    /// The column just past what the report points at, as [`ErrorReport::column`] counts.
    ///
    /// Past a parsed `SyntaxError`'s offending text on its first line, else one past the column.
    pub end_column: u32,
    /// The text of that line without its break, which a console prints under the message.
    pub source_line: String,
    /// Where the first character of the source it was thrown in stands in its file, line and
    /// column from one, as the host placed it ([`Engine::set_source_start`]), `(1, 1)` for a
    /// source placed nowhere or no place known.
    ///
    /// A column on the source's first line counts from the file's start, so a host drawing a caret
    /// under [`ErrorReport::source_line`] there takes the column of the start away, as node's
    /// `GetErrorSource` takes `ScriptOrigin::ColumnOffset` away.
    ///
    /// [`Engine::set_source_start`]: crate::Engine::set_source_start
    pub source_start: (u32, u32),
    /// Where its script came from, [`Origin::muted`] cueing the host to say only `Script error.`
    pub origin: Origin,
    /// The value thrown, valid while the hook runs. A host that keeps it persists it.
    pub error: Value,
    /// Where the error is in WebAssembly, function and module byte offset.
    pub wasm: Option<(u32, u32)>,
    /// The global `this` of the realm the exception reached the top in.
    pub global: Value,
    /// For an unhandled rejection whose reason is no error, the frames it was rejected in, each a
    /// line `    at …` as an error's `stack` lists them, else empty and the error's own says.
    pub stack: String,
}

/// The hook told of an uncaught exception.
pub type OnUncaught = Box<dyn FnMut(&mut crate::Engine, &ErrorReport)>;

/// The hook that formats a stack, see [`Engine::set_stack_trace_hook`].
///
/// Handed the realm the error was made in, the error and its call sites. `None` leaves the stack to
/// that realm's `Error.prepareStackTrace`.
///
/// [`Engine::set_stack_trace_hook`]: crate::Engine::set_stack_trace_hook
pub type StackTraceHook =
    Box<dyn FnMut(&mut crate::Engine, usize, Value, Value) -> Option<crate::JsResult>>;

/// Uncaught exceptions and stack traces.
impl crate::Engine {
    /// Asks to be told of every exception nothing caught, from jobs, callbacks and timers.
    ///
    /// And any the host passes to [`Api::report_uncaught`]. Without a hook they are
    /// dropped.
    ///
    /// [`Api::report_uncaught`]: crate::Api::report_uncaught
    pub fn set_on_uncaught(&mut self, hook: OnUncaught) {
        self.on_uncaught = Some(hook);
    }

    /// Stops telling the host of uncaught exceptions.
    pub fn clear_on_uncaught(&mut self) {
        self.on_uncaught = None;
    }

    /// Formats every stack with `hook` before `Error.prepareStackTrace` is looked at, as V8's
    /// `SetPrepareStackTraceCallback` does.
    ///
    /// The hook is asked for an error of any realm, a `ShadowRealm`'s included, and is taken out
    /// of the engine during the call. A stack read inside it is written out the usual way.
    pub fn set_stack_trace_hook(&mut self, hook: StackTraceHook) {
        self.stack_trace_hook = Some(hook);
    }

    /// Whether realm `realm` is a `ShadowRealm`'s, which a host may format by its own rules.
    #[must_use]
    pub fn is_shadow_realm(&self, realm: usize) -> bool {
        self.realm_lives.token_realm(realm) != realm
    }

    /// The unchecked half of [`Api::report_uncaught`](crate::Api::report_uncaught).
    pub(crate) fn report_uncaught(&mut self, error: Value) {
        if self.terminating || self.on_uncaught.is_none() {
            return;
        }
        let guard = self.root(error);
        let report = self.error_report(error);
        // Taken out for the call, a hook that runs JavaScript which throws reports into a fresh
        // call, not into itself.
        if let Some(mut hook) = self.on_uncaught.take() {
            self.in_host(|engine| hook(engine, &report));
            if self.on_uncaught.is_none() {
                self.on_uncaught = Some(hook);
            }
        }
        self.unroot(guard);
    }

    /// The unchecked half of [`Api::error_report`](crate::Api::error_report).
    pub(crate) fn error_report(&mut self, error: Value) -> ErrorReport {
        let (message, at) = if error.is_object()
            && matches!(
                *self
                    .objects
                    .get(ObjectId::from_raw(error.as_handle()))
                    .data(),
                ObjectData::Error
            ) {
            let object = ObjectId::from_raw(error.as_handle());
            // Where it was thrown, a parsed `SyntaxError` its own place first.
            let at = if self.report_where_made {
                self.syntax_position(object)
                    .or_else(|| self.made_position(object))
                    .or_else(|| self.thrown_position(Some(error)))
                    .or_else(|| self.thrown_position(None))
            } else {
                self.syntax_position(object)
                    .or_else(|| self.thrown_position(Some(error)))
                    .or_else(|| self.error_position(object))
                    .or_else(|| self.thrown_position(None))
            };
            (self.error_message(object), at)
        } else {
            (self.thrown_text(error), self.thrown_position(None))
        };
        self.report_of(message, at, error)
    }

    /// A report made of a message and a place.
    fn report_of(&mut self, message: String, at: Option<Place>, error: Value) -> ErrorReport {
        let mut wasm_site = None;
        let mut source_start = (1, 1);
        let (file, line, column, end_column, origin, source_line) = match at {
            Some(Place {
                position,
                width,
                origin,
                source,
                wasm,
            }) => {
                wasm_site = wasm;
                let mut file = position.file;
                let text = if wasm.is_some() {
                    String::new()
                } else {
                    let (line, column) = self.sources.start(source);
                    source_start = (line + 1, column + 1);
                    // Named as its frames are, by what a `//# sourceURL=` comment called it, as
                    // V8 names a message's script by its name or its source URL.
                    if let Some(url) = self.sources.source_url(source) {
                        file = self.strings.to_rust_string(url);
                    }
                    self.source_line(source, position.line.max(1))
                        .unwrap_or_default()
                };
                (
                    file,
                    position.line,
                    position.column,
                    position.column + width,
                    origin,
                    text,
                )
            }
            None => (String::new(), 0, 0, 0, Origin::default(), String::new()),
        };
        let global = self.realm.global_this;
        ErrorReport {
            message,
            file,
            line,
            column,
            end_column,
            source_line,
            source_start,
            origin,
            error,
            wasm: wasm_site,
            global,
            stack: String::new(),
        }
    }

    /// The frames an error's `stack` lists after its first line, empty for none.
    pub(crate) fn frames_of(&mut self, error: Value) -> String {
        let Some(object) = error.as_object() else {
            return String::new();
        };
        let key = self.realm.keys.stack;
        let stack = match self.get(object, key) {
            Ok(stack) if stack.is_string() => stack,
            _ => return String::new(),
        };
        let text = self
            .strings
            .to_rust_string(crate::heap::string::StringId::from_raw(stack.as_handle()));
        text.split_once('\n')
            .map_or_else(String::new, |(_, frames)| frames.to_string())
    }

    /// The report for an unhandled rejection, made as it happens.
    ///
    /// The shell prints it when the run is over.
    pub(crate) fn rejection_report(&mut self, error: Value) -> ErrorReport {
        let place = self.raw_rejection_place(error);
        self.rejection_report_at(error, place)
    }

    /// Where a promise is being rejected, its value's first trace frame, else the running code.
    pub(crate) fn raw_rejection_place(
        &mut self,
        reason: Value,
    ) -> Option<(crate::heap::string::StringId, u32)> {
        if let Some(object) = reason.as_object()
            && let Some(place) = crate::builtins::error::first_frame_place(self, object)
        {
            return Some(place);
        }
        let frame = self
            .frames
            .iter()
            .rev()
            .find(|frame| frame.code.is_some())?;
        let body = self.codes.try_get(frame.code)?;
        let offset = body.spans.get(frame.pc.saturating_sub(1) as usize)?;
        (!body.source.is_none()).then_some((body.source, offset))
    }

    /// [`Engine::rejection_report`] of a rejection whose place was kept.
    ///
    /// See [`Engine::raw_rejection_place`](crate::Engine::raw_rejection_place).
    ///
    /// [`Engine::rejection_report`]: crate::Engine::rejection_report
    pub(crate) fn rejection_report_at(
        &mut self,
        error: Value,
        place: Option<(crate::heap::string::StringId, u32)>,
    ) -> ErrorReport {
        let object = error
            .is_object()
            .then(|| ObjectId::from_raw(error.as_handle()));
        let is_error = object
            .is_some_and(|object| matches!(*self.objects.get(object).data(), ObjectData::Error));
        let message = match object {
            Some(object) if is_error => self.error_message(object),
            _ => self.thrown_text(error),
        };
        let at = object
            .and_then(|object| self.syntax_position(object))
            .or_else(|| place.and_then(|(source, offset)| self.place_at(source, offset)))
            .or_else(|| object.and_then(|object| self.error_position(object)));
        self.report_of(message, at, error)
    }

    /// An offset of a source, as a place.
    fn place_at(&mut self, source: crate::heap::string::StringId, offset: u32) -> Option<Place> {
        let position = self.position_at(source, offset)?;
        let origin = self.sources.origin(source).unwrap_or_default();
        Some(Place {
            position,
            width: 1,
            origin,
            source,
            wasm: None,
        })
    }

    /// `name: message`, from an error's own data and its chain's, with no getter run.
    fn error_message(&mut self, object: ObjectId) -> String {
        let name_key = self.realm.keys.name;
        let message_key = self.realm.keys.message;
        let name = self
            .data_string_on_chain(object, name_key)
            .unwrap_or_else(|| "Error".to_string());
        let message = self
            .ordinary_own_property(object, message_key)
            .filter(|property| !property.is_accessor())
            .map(|property| property.value);
        match message {
            Some(text) if text.is_string() => {
                let text = self
                    .strings
                    .to_rust_string(crate::heap::string::StringId::from_raw(text.as_handle()));
                if text.is_empty() {
                    name
                } else {
                    format!("{name}: {text}")
                }
            }
            _ => name,
        }
    }

    /// The first string data property on an object's chain, skipping accessors.
    fn data_string_on_chain(&mut self, object: ObjectId, key: PropertyKey) -> Option<String> {
        let mut at = object;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() || self.answers_itself(at) {
                return None;
            }
            if let Some(property) = self.ordinary_own_property(at, key)
                && !property.is_accessor()
            {
                return property.value.is_string().then(|| {
                    self.strings
                        .to_rust_string(crate::heap::string::StringId::from_raw(
                            property.value.as_handle(),
                        ))
                });
            }
            at = self.ordinary_prototype_of(at);
        }
        None
    }

    /// Where a parsed `SyntaxError` is, asked before frames.
    ///
    /// See [`error::keep_place`]. One at [`rockjumper_syntax::Span::NOWHERE`] is
    /// at line zero.
    ///
    /// [`error::keep_place`]: crate::builtins::error::keep_place
    fn syntax_position(&mut self, object: ObjectId) -> Option<Place> {
        let (source, start, end) = crate::builtins::error::place(self, object)?;
        let origin = self.sources.origin(source).unwrap_or_default();
        if start == rockjumper_syntax::Span::NOWHERE.start {
            let file = self
                .sources
                .name(source)
                .map(|name| self.strings.to_rust_string(name))?;
            let position = crate::source::Position {
                file,
                line: 0,
                column: 0,
            };
            return Some(Place {
                position,
                width: 0,
                origin,
                source,
                wasm: None,
            });
        }
        let position = self.position_at(source, start)?;
        let width = self.units_between(source, start, end).unwrap_or(0);
        Some(Place {
            position,
            width,
            origin,
            source,
            wasm: None,
        })
    }

    /// Where an error was made, its first captured frame or its kept place.
    fn made_position(&mut self, object: ObjectId) -> Option<Place> {
        if let Some(place) = self.error_position(object) {
            return Some(place);
        }
        let (source, offset) = crate::builtins::error::made_place(self, object)?;
        self.place_at(source, offset)
    }

    /// Where an error was made and its source's origin, `None` once its `stack` was read.
    ///
    /// The caller then falls back on where it was thrown.
    fn error_position(&mut self, object: ObjectId) -> Option<Place> {
        let frames = crate::builtins::error::stack_frames(self, object)?;
        // The first frame with a place, a built-in's has none, and a wasm frame's is the function
        // and the byte offset in its module.
        let mut wasm_place = None;
        let found = frames
            .as_chunks::<{ crate::trace::STRIDE }>()
            .0
            .iter()
            .find_map(|frame| {
                let frame = crate::trace::Captured::of(frame);
                if frame.wasm() {
                    wasm_place = Some((frame.source, frame.offset.as_int()?));
                    return Some(None);
                }
                Some(Some((frame.source()?, frame.offset.as_int()?)))
            })?;
        let Some((source, offset)) = found else {
            let (url, offset) = wasm_place?;
            let url = if url.is_string() {
                self.strings
                    .to_rust_string(crate::heap::string::StringId::from_raw(url.as_handle()))
            } else {
                String::new()
            };
            let (file, index) = url
                .split_once(":wasm-function[")
                .unwrap_or((url.as_str(), "0]"));
            let index: u32 = index.trim_end_matches(']').parse().unwrap_or(0);
            let position = crate::source::Position {
                file: file.to_string(),
                line: 1,
                column: offset as u32 + 1,
            };
            return Some(Place {
                position,
                width: 1,
                origin: Origin::default(),
                source: crate::heap::string::StringId::NONE,
                wasm: Some((index, offset as u32)),
            });
        };
        let position = self.position_at(source, offset as u32)?;
        let origin = self.sources.origin(source).unwrap_or_default();
        Some(Place {
            position,
            width: 1,
            origin,
            source,
            wasm: None,
        })
    }

    /// What a thrown non-error prints as, running none of the program's `toString`.
    fn thrown_text(&mut self, value: Value) -> String {
        if value.is_string() {
            return self
                .strings
                .to_rust_string(crate::heap::string::StringId::from_raw(value.as_handle()));
        }
        if value.is_symbol() || value.is_object() {
            return if value.is_symbol() {
                "Symbol()".to_string()
            } else {
                "[object Object]".to_string()
            };
        }
        // A number, a boolean, `undefined`, `null` or a BigInt, printing one runs nothing.
        self.to_rust_string(value).unwrap_or_default()
    }

    /// Notes where a `throw` is, for a report of what it throws.
    ///
    /// A rethrow ([`RETHROW`]) leaves the place alone, reporting where it was first thrown.
    pub(crate) fn note_throw(&mut self, code: crate::function::CodeId, at: u32, value: Value) {
        let Some(body) = self.codes.try_get(code) else {
            return;
        };
        let Some(offset) = body.spans.get(at as usize) else {
            return;
        };
        if offset == RETHROW {
            return;
        }
        self.thrown_at = Some((body.source, offset, value.bits()));
    }

    /// A host function's thrown value, placed at the first program frame on the stack.
    ///
    /// Unless it is the value a program's `throw` threw last, whose place is nearer.
    pub(crate) fn note_host_throw(&mut self, value: Value) {
        if self
            .thrown_at
            .is_some_and(|(_, _, thrown)| thrown == value.bits())
        {
            return;
        }
        if let Some((source, offset)) = self.first_source_frame() {
            self.thrown_at = Some((source, offset, value.bits()));
        }
    }

    /// Where the last thrown value was thrown, if it is the one asked about.
    fn thrown_position(&mut self, of: Option<Value>) -> Option<Place> {
        let (source, offset, thrown) = self.thrown_at?;
        if of.is_some_and(|value| value.bits() != thrown) {
            return None;
        }
        self.place_at(source, offset)
    }

    /// Says whether reports say where an error was made or where it was thrown.
    pub fn set_report_where_made(&mut self, on: bool) {
        self.report_where_made = on;
    }

    /// The realm whose script runs nearest the top, HTML's incumbent realm, `None` when idle.
    #[must_use]
    pub fn incumbent_realm(&self) -> Option<usize> {
        if self.running_native.is_some() {
            return Some(self.native_caller_realm as usize);
        }
        self.frames
            .iter()
            .rev()
            .find(|frame| frame.code.is_some())
            .map(|frame| frame.realm as usize)
    }

    /// The machine stack left here above where recursion throws, `usize::MAX` before any run took a
    /// floor.
    ///
    /// Compiled code on the stack throws at its own limit, above the interpreter's floor. What a
    /// host asks before work whose own cost the engine cannot see, such as a report V8 makes
    /// through C++ frames that would not fit where a script ran out of stack.
    #[must_use]
    pub fn stack_room(&self) -> usize {
        let floor = if self.compiled_stack_top == 0 {
            self.stack_floor
        } else {
            self.compiled_stack_limit()
        };
        if floor == 0 {
            return usize::MAX;
        }
        rockjumper_syntax::stack_here().saturating_sub(floor)
    }
}

/// Where a report points, its position, width and source with its origin.
struct Place {
    position: crate::source::Position,
    width: u32,
    origin: Origin,
    source: crate::heap::string::StringId,
    /// For a place in WebAssembly, the function and the byte offset in its module.
    wasm: Option<(u32, u32)>,
}

/// What tells the host that `FinalizationRegistry` callbacks are owed.
pub type CleanupScheduler = Box<dyn FnMut(&mut crate::Engine)>;

/// `FinalizationRegistry` cleanups.
impl crate::Engine {
    /// Takes the scheduling of finalization callbacks, `HostEnqueueFinalizationRegistryCleanupJob`.
    ///
    /// The hook is told once that some are owed, and its task calls
    /// [`Engine::run_finalization_cleanups`].
    ///
    /// [`Engine::run_finalization_cleanups`]: crate::Engine::run_finalization_cleanups
    pub fn set_cleanup_scheduler(&mut self, scheduler: CleanupScheduler) {
        self.cleanup_scheduler = Some(scheduler);
    }

    /// Runs every owed finalization callback, reporting what each throws.
    pub fn run_finalization_cleanups(&mut self) {
        self.cleanup_scheduled = false;
        let owed = std::mem::take(&mut self.pending_cleanups);
        // Each registry is held while its callbacks run, out of the list the collector reads, so a
        // callback that collects cannot free it and hand its slot to another registry.
        let depth = self.roots.len();
        for &index in &owed {
            if let Some(&owner) = self.internal_owners.get(index as usize)
                && owner.is_some()
            {
                self.roots.push(Value::object(owner.raw()));
            }
        }
        for index in owed {
            if let Err(error) = self.run_cleanup(index, Value::UNDEFINED) {
                self.report_uncaught(error);
            }
        }
        self.roots.truncate(depth);
    }

    /// Tells the engine the host is done with a realm.
    ///
    /// Drops the `FinalizationRegistry` callbacks the realm's registries are owed, with its timers,
    /// its programs in the eval cache and what its `WeakRef`s handed out this turn.
    pub fn realm_disposed(&mut self, realm: usize) {
        let internals = &self.internals;
        self.pending_cleanups
            .retain(|&index| match internals.get(index as usize) {
                Some(crate::heap::table::Internal::Registry(state)) => {
                    state.realm as usize != realm
                }
                _ => true,
            });
        self.timers.retain(|timer| timer.realm as usize != realm);
        self.eval_cache
            .retain(|entry| entry.realm as usize != realm);
        self.kept.retain(|&(_, kept_in)| kept_in as usize != realm);
        self.kept_fresh
            .retain(|&(_, kept_in)| kept_in as usize != realm);
        // A realm no longer entered stops being a root, so a long run's realms are collected.
        self.realm_lives
            .dispose(u32::try_from(realm).unwrap_or(u32::MAX), self.realm_index);
        let running = realm == self.realm_index as usize;
        let held = if running {
            Some(&*self.realm)
        } else {
            self.realms.get(realm).and_then(Option::as_deref)
        };
        let born = held.map_or((usize::MAX, u64::MAX, u64::MAX), |held| {
            (
                held.old_at_birth,
                held.allocated_at_birth,
                held.wasm_at_birth,
            )
        });
        self.realms_disposed = Some(self.realms_disposed.map_or(born, |least| {
            (
                least.0.min(born.0),
                least.1.min(born.1),
                least.2.min(born.2),
            )
        }));
    }

    /// Tells the host's scheduler callbacks are owed, if not told since it last ran them.
    pub(crate) fn schedule_cleanups(&mut self) {
        if self.cleanup_scheduled {
            return;
        }
        let Some(mut scheduler) = self.cleanup_scheduler.take() else {
            return;
        };
        self.cleanup_scheduled = true;
        self.in_host(|engine| scheduler(engine));
        if self.cleanup_scheduler.is_none() {
            self.cleanup_scheduler = Some(scheduler);
        }
    }
}

/// Blocking and waking `Atomics.wait`.
impl crate::Engine {
    /// Says whether `Atomics.wait` may block this agent's thread, `[[CanBlock]]`.
    ///
    /// A window's agent may not, a worker's may.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.can_block = can_block;
    }

    /// Whether `Atomics.wait` may block this agent's thread, see [`Self::set_can_block`].
    #[must_use]
    pub fn can_block(&self) -> bool {
        self.can_block
    }

    /// Sets what wakes the host's loop when this agent's `Atomics.waitAsync` is notified.
    ///
    /// The host then runs a checkpoint, settling the waiter's promise.
    pub fn set_waiter_waker(&mut self, waker: crate::builtins::atomics::Waker) {
        self.waiter_waker = Some(waker);
    }

    /// Whether a notified `Atomics.waitAsync` waits for its checkpoint.
    ///
    /// What a loop woken by [`Self::set_waiter_waker`] asks before running one.
    #[must_use]
    pub fn has_woken_waiters(&self) -> bool {
        self.waiters
            .iter()
            .any(|waiter| waiter.signal.woken.lock().is_ok_and(|flag| *flag))
    }
}
