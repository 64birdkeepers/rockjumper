// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The door, where what a host hands in is checked once, on the way in.
//!
//! Reads through an id are unchecked ([`Cells::get`]), so every id or value a
//! host hands in, or answers with, is checked here first. [`Engine::admits`] asks whether a live
//! cell of the id's kind begins at its handle in this engine's cage. A failure is the host's bug
//! and panics at its line, and [`Value::EMPTY`] may not be handed in either.
//!
//! [`Cells::get`]: crate::heap::cells::Cells::get

use crate::function::CodeId;
use crate::heap::object::{ObjectId, PropertyKey, SymbolId};
use crate::heap::string::StringId;
use crate::host::exotic::Exotic;
use crate::ops::Property;
use crate::ops::property::Descriptor;
use crate::value::Value;
use crate::{Engine, JsResult};

/// Checking what the host hands in.
impl Engine {
    /// Whether a value is this engine's, a primitive or a live handle of its heap.
    ///
    /// Not [`Value::EMPTY`] or a dispatch-chain mark.
    #[inline(always)]
    #[must_use]
    pub fn admits(&self, value: Value) -> bool {
        // A number, a boolean, `undefined` or `null` first, one test, and the commonest answer.
        if !value.is_heap() {
            return !value.is_empty() && !value.is_mark();
        }
        // An object next, in place at every door, its start bit read in a few instructions.
        if let Some(object) = value.as_object() {
            return self.objects.holds(object);
        }
        self.admits_other(value)
    }

    /// [`Self::admits`] for a string, a symbol or a big integer.
    #[inline(never)]
    fn admits_other(&self, value: Value) -> bool {
        if let Some(string) = value.as_string() {
            self.strings.is_live(string)
        } else if let Some(symbol) = value.as_symbol() {
            self.symbols.holds(symbol)
        } else {
            value
                .as_bigint()
                .is_some_and(|bigint| self.bigints.is_live(bigint))
        }
    }

    /// The value whose [`Value::bits`] these are, if it is one of this engine's.
    ///
    /// For a host that hands bits out and back, as a C interface does. Bits that are no value, a
    /// freed handle, another engine's or an internal mark no program holds, answer `None`.
    #[inline]
    #[must_use]
    pub fn value_from_bits(&self, bits: u64) -> Option<Value> {
        let value = Value::from_bits(bits);
        // Only a kind of value a program holds, since `admits` lets the engine's marks through.
        let program = value.is_number()
            || value.is_undefined()
            || value.is_null()
            || value.is_bool()
            || value.is_object()
            || value.is_string()
            || value.is_symbol()
            || value.is_bigint();
        (program && value.is_well_formed() && self.admits(value)).then_some(value)
    }

    /// Whether an object is one of this engine's, live.
    #[inline]
    #[must_use]
    pub(crate) fn admits_object(&self, object: ObjectId) -> bool {
        self.objects.holds(object)
    }

    /// Whether a property key is readable here, an index or a live name or symbol.
    #[inline]
    #[must_use]
    pub(crate) fn admits_key(&self, key: PropertyKey) -> bool {
        match key {
            PropertyKey::Index(_) => true,
            PropertyKey::Name(string) => self.strings.is_live(string),
            PropertyKey::Symbol(symbol) | PropertyKey::Private(symbol) => {
                self.symbols.holds(symbol)
            }
        }
    }

    /// Lets a value in, or stops the host that handed it.
    #[inline]
    #[track_caller]
    pub(crate) fn door(&self, value: Value) {
        if !self.admits(value) {
            refused("a value");
        }
    }

    /// Lets every one of `values` in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_all(&self, values: &[Value]) {
        for &value in values {
            self.door(value);
        }
    }

    /// Lets an object in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_object(&self, object: ObjectId) {
        if !self.objects.holds(object) {
            refused("an object");
        }
    }

    /// Lets an object in, or [`ObjectId::NONE`], where it means "none", as a prototype does.
    #[inline]
    #[track_caller]
    pub(crate) fn door_object_or_none(&self, object: ObjectId) {
        if object.is_some() {
            self.door_object(object);
        }
    }

    /// Lets every one of `objects` in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_objects(&self, objects: &[ObjectId]) {
        for &object in objects {
            self.door_object(object);
        }
    }

    /// Lets a string in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_string(&self, string: StringId) {
        if !self.strings.is_live(string) {
            refused("a string");
        }
    }

    /// Lets a symbol in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_symbol(&self, symbol: SymbolId) {
        if !self.symbols.holds(symbol) {
            refused("a symbol");
        }
    }

    /// Lets a property key in, an index as a number, else as itself.
    #[inline]
    #[track_caller]
    pub(crate) fn door_key(&self, key: PropertyKey) {
        if !self.admits_key(key) {
            refused("a property key");
        }
    }

    /// Lets a compiled body in.
    #[inline]
    #[track_caller]
    pub(crate) fn door_code(&self, code: CodeId) {
        if !self.codes.holds(code) {
            refused("a compiled body");
        }
    }

    /// Lets a property in, its value or its getter and setter.
    ///
    /// Either may be [`Value::EMPTY`] for one the property lacks.
    #[inline]
    #[track_caller]
    pub(crate) fn door_property(&self, property: &Property) {
        if !self.admits_property(property) {
            refused("a property");
        }
    }

    /// Lets a descriptor in, whichever of its value, getter and setter it has.
    #[inline]
    #[track_caller]
    pub(crate) fn door_descriptor(&self, descriptor: &Descriptor) {
        for value in [descriptor.value, descriptor.get, descriptor.set]
            .into_iter()
            .flatten()
        {
            self.door(value);
        }
    }
}

impl Engine {
    /// Runs host code, which may give back only the roots it takes itself ([`Engine::unroot`]).
    ///
    /// The engine may hold roots of its own across the call, below where the host's begin. The
    /// code runs behind a catch, as a host function does (`host::native`), so a panic ends the
    /// program and marks the engine dead ([`Engine::is_dead`]) rather than unwinding through the
    /// engine's own frames, which would leave them half done.
    #[inline]
    pub(crate) fn in_host<T: HostAnswer>(&mut self, call: impl FnOnce(&mut Self) -> T) -> T {
        let floor = std::mem::replace(&mut self.root_floor, self.roots.len());
        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(self)));
        self.root_floor = floor;
        answer.unwrap_or_else(|_| T::unanswered(self.die()))
    }

    /// Lets a release of roots back to `depth` in, one keeping every root the engine took before
    /// the running host code began.
    #[inline]
    #[track_caller]
    pub(crate) fn door_guard(&self, depth: usize) {
        if depth < self.root_floor {
            refused_guard();
        }
    }

    /// Lets in what host code handed back, an answer, a throw or a lazy value.
    ///
    /// With no host line to point at, the panic says whose answer it was.
    #[inline]
    pub(crate) fn door_answer(&self, value: Value, whose: &str) {
        if !self.admits(value) {
            refused_answer(whose);
        }
    }

    /// Lets in an exotic object's internal method's answer or throw.
    ///
    /// And whatever `check` finds wrong with the answer itself.
    #[inline]
    pub(crate) fn door_exotic<T>(
        &self,
        answer: &JsResult<Exotic<T>>,
        check: impl FnOnce(&Self, &T) -> bool,
    ) {
        match answer {
            Err(thrown) => self.door_answer(*thrown, "what a host exotic object threw"),
            Ok(Exotic::Answer(found)) if !check(self, found) => {
                refused_answer("a host exotic object's answer")
            }
            Ok(_) => {}
        }
    }

    /// Lets in the keys an exotic object listed, or what it threw.
    #[inline]
    pub(crate) fn door_keys_answer(&self, answer: &JsResult<Vec<PropertyKey>>) {
        match answer {
            Err(thrown) => self.door_answer(*thrown, "what a host exotic object threw"),
            Ok(keys) if !keys.iter().all(|&key| self.admits_key(key)) => {
                refused_answer("a host exotic object's key")
            }
            Ok(_) => {}
        }
    }

    /// The same, for a whole list or none ([`HostExotic::all_own_keys`]).
    ///
    /// [`HostExotic::all_own_keys`]: crate::host::HostExotic::all_own_keys
    pub(crate) fn door_all_keys_answer(&self, answer: &JsResult<Exotic<Vec<PropertyKey>>>) {
        match answer {
            Err(thrown) => self.door_answer(*thrown, "what a host exotic object threw"),
            Ok(Exotic::Answer(keys)) if !keys.iter().all(|&key| self.admits_key(key)) => {
                refused_answer("a host exotic object's key");
            }
            Ok(_) => {}
        }
    }

    /// Whether a host-answered property is one this engine can hold.
    ///
    /// Its value, or getter and setter, each a value of its own or [`Value::EMPTY`].
    #[must_use]
    pub(crate) fn admits_property(&self, property: &Property) -> bool {
        [property.value, property.setter]
            .into_iter()
            .all(|value| value.is_empty() || self.admits(value))
    }
}

/// Stops the host that handed in what is not one of this engine's live values.
#[cold]
#[inline(never)]
#[track_caller]
fn refused(what: &str) -> ! {
    panic!(
        "rockjumper: {what} that is not one of this engine's — none, one the collector has freed, or another engine's"
    )
}

thread_local! {
    /// Whether host code run with no engine in hand panicked ([`quietly`]).
    static PANICKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs host code that has no engine in hand, a finalizer or the drop of a host's value, behind a
/// catch.
///
/// The collector runs such code in its sweep, which a panic would leave half done. The panic is
/// noted instead and ends the program once the collection is over
/// ([`Engine::die_if_host_panicked`]), `None` standing for what the code answered.
pub(crate) fn quietly<T>(run: impl FnOnce() -> T) -> Option<T> {
    let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    if answer.is_err() {
        PANICKED.set(true);
    }
    answer.ok()
}

impl Engine {
    /// Ends the program where host code [`quietly`] ran panicked, as a host function's panic does.
    pub(crate) fn die_if_host_panicked(&mut self) {
        if PANICKED.take() {
            self.die();
        }
    }
}

/// What stands for the answer of host code that panicked ([`Engine::in_host`]).
///
/// The engine is dead by then and ends the program at its next step, so nothing takes this for the
/// host's answer.
pub(crate) trait HostAnswer {
    /// The stand in, `ended` the termination the program now ends with.
    fn unanswered(ended: Value) -> Self;
}

impl HostAnswer for () {
    fn unanswered(_: Value) {}
}

impl<T> HostAnswer for Result<T, Value> {
    fn unanswered(ended: Value) -> Self {
        Err(ended)
    }
}

impl<T> HostAnswer for Result<T, String> {
    fn unanswered(_: Value) -> Self {
        Err("the host's code panicked".to_string())
    }
}

impl<T> HostAnswer for Result<T, crate::host::LoadError> {
    fn unanswered(ended: Value) -> Self {
        Err(crate::host::LoadError::thrown(ended))
    }
}

impl HostAnswer for crate::host::LoadError {
    fn unanswered(ended: Value) -> Self {
        Self::thrown(ended)
    }
}

impl<T> HostAnswer for Option<T> {
    fn unanswered(_: Value) -> Self {
        None
    }
}

/// A heap limit hook's raised budget, none.
impl HostAnswer for usize {
    fn unanswered(_: Value) -> Self {
        0
    }
}

impl HostAnswer for crate::host::Resume {
    fn unanswered(_: Value) -> Self {
        Self::Continue
    }
}

impl HostAnswer for Value {
    fn unanswered(ended: Value) -> Self {
        ended
    }
}

impl HostAnswer for Property {
    fn unanswered(ended: Value) -> Self {
        Self::data(ended, crate::heap::shape::Attributes::default())
    }
}

/// Stops the host that gave back roots the engine took before its code began.
#[cold]
#[inline(never)]
#[track_caller]
fn refused_guard() -> ! {
    panic!(
        "rockjumper: a root guard made before the running host code began, kept past its call or carried into a callback"
    )
}

/// Stops the engine where host code answered with no live value of its own.
#[cold]
#[inline(never)]
fn refused_answer(whose: &str) -> ! {
    panic!(
        "rockjumper: {whose} is not one of this engine's values — none, one the collector has freed, or another engine's"
    )
}
