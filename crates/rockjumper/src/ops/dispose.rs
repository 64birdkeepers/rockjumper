// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `using`, `await using`, and the two disposable stacks.
//!
//! All three hold resources in the order added, each with its disposal method, and dispose of them
//! backwards. A disposal that throws while another error is under way makes a `SuppressedError` of
//! the two, nesting innermost first.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::table::{Disposable, Internal};
use crate::message::Message;
use crate::realm::{NativeError, WellKnown};
use crate::value::Value;

/// Which of the two dispose methods a resource is asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hint {
    /// `Symbol.dispose`.
    Sync,
    /// `Symbol.asyncDispose`, falling back to a wrapped `Symbol.dispose`.
    Async,
}

impl Engine {
    /// A fresh, empty `[[DisposeCapability]]`, as an object nothing but the engine can reach.
    pub(crate) fn new_disposal(&mut self) -> Value {
        let index = self.alloc_internal(Internal::Disposal(Box::default()));
        let object = self.new_object(ObjectId::NONE);
        self.attach_internal(object, index);
        Value::object(object.raw())
    }

    /// The side-table slot behind a disposal list, if this value is one.
    pub(crate) fn disposal_of(&self, list: Value) -> Option<u32> {
        if !list.is_object() {
            return None;
        }
        let object = ObjectId::from_raw(list.as_handle());
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        matches!(
            self.internals.get(index as usize),
            Some(Internal::Disposal(_))
        )
        .then_some(index)
    }

    /// `AddDisposableResource`, records what disposing this value will take.
    ///
    /// `null` and `undefined` are recorded with nothing to call, because `using x = null` is
    /// legal and does nothing. Anything else must be an object with the method the hint names.
    ///
    /// # Errors
    /// A `TypeError` for a value that is not an object or has no dispose method, and whatever
    /// reading the method throws.
    pub(crate) fn add_disposable(&mut self, list: Value, value: Value, hint: Hint) -> JsResult<()> {
        let Some(index) = self.disposal_of(list) else {
            return Ok(());
        };
        let (value, method) = if value.is_nullish() {
            (Value::UNDEFINED, Value::EMPTY)
        } else {
            if !value.is_object() {
                return self.throw_type_error(Message::ExpectAnObjectWithUsing, &[]);
            }
            let method = self.dispose_method(value, hint)?;
            if method.is_undefined() {
                let error = self.dispose_not_callable(hint);
                return Err(error);
            }
            (value, method)
        };
        let waiting = hint == Hint::Async;
        if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
            state.resources.push(Disposable {
                value,
                method,
                waiting,
            });
        }
        Ok(())
    }

    /// Records a method to call with no receiver, which is what `defer` and `adopt` add.
    pub(crate) fn add_disposable_callback(&mut self, list: Value, method: Value, hint: Hint) {
        let Some(index) = self.disposal_of(list) else {
            return;
        };
        if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
            state.resources.push(Disposable {
                value: Value::UNDEFINED,
                method,
                waiting: hint == Hint::Async,
            });
        }
    }

    /// `GetDisposeMethod`.
    ///
    /// # Errors
    /// Whatever reading the property throws.
    fn dispose_method(&mut self, value: Value, hint: Hint) -> JsResult {
        if hint == Hint::Sync {
            return self.dispose_hook(value, Hint::Sync);
        }
        let method = self.dispose_hook(value, Hint::Async)?;
        if !method.is_undefined() {
            return Ok(method);
        }
        // An object with only a synchronous `Symbol.dispose` can still be `await using`d, the
        // method is wrapped in one that calls it and hands back an already-resolved promise.
        let sync = self.dispose_hook(value, Hint::Sync)?;
        if sync.is_undefined() {
            return Ok(Value::UNDEFINED);
        }
        let wrapper = self.make_native("", 0, |engine, this, _| {
            let method = engine.slot_of_running("dispose")?;
            let promise = crate::builtins::new_promise_for_host(engine);
            // The synchronous `Symbol.dispose` runs next, and the promise it will settle is in a
            // Rust local while it does.
            engine.root_object(promise);
            match engine.call(method, this, &[]) {
                Ok(_) => crate::builtins::resolve_host_promise(engine, promise, Value::UNDEFINED),
                Err(error) => crate::builtins::reject_host_promise(engine, promise, error),
            }
            Ok(Value::object(promise.raw()))
        });
        self.set_internal_slot(wrapper, "dispose", sync);
        Ok(Value::object(wrapper.raw()))
    }

    /// `Symbol.dispose` or `Symbol.asyncDispose`, as a disposal reads it.
    ///
    /// The method or `undefined`, and a refusal naming the symbol for one not callable.
    fn dispose_hook(&mut self, value: Value, hint: Hint) -> JsResult {
        let which = if hint == Hint::Sync {
            WellKnown::Dispose
        } else {
            WellKnown::AsyncDispose
        };
        let found = self.get_on_value(value, PropertyKey::Symbol(self.realm.symbol(which)))?;
        if found.is_nullish() {
            return Ok(Value::UNDEFINED);
        }
        if !self.is_callable(found) {
            return Err(self.dispose_not_callable(hint));
        }
        Ok(found)
    }

    /// The `TypeError` for a resource with no disposal method that can be called.
    fn dispose_not_callable(&mut self, hint: Hint) -> Value {
        let which = if hint == Hint::Sync {
            WellKnown::Dispose
        } else {
            WellKnown::AsyncDispose
        };
        let symbol = self.describe_key(PropertyKey::Symbol(self.realm.symbol(which)));
        self.new_type_error(Message::NotCallable, &[&symbol])
    }

    /// `GetMethod`, the property, or `undefined` for a nullish one.
    ///
    /// Anything else must be callable.
    ///
    /// # Errors
    /// Whatever the read throws, and a `TypeError` for a present non-callable value.
    pub(crate) fn get_method(&mut self, value: Value, key: PropertyKey) -> JsResult {
        let found = self.get_on_value(value, key)?;
        if found.is_nullish() {
            return Ok(Value::UNDEFINED);
        }
        if !self.is_callable(found) {
            // `GetMethod`'s refusal, which names what was found, under what, and on what.
            let (shown, name, holder) = (
                self.describe(found),
                self.describe_key(key),
                self.describe(value),
            );
            return self.throw_type_error(Message::PropertyNotFunction, &[&shown, &name, &holder]);
        }
        Ok(found)
    }

    /// Takes the resources off a list, newest first, and empties it.
    pub(crate) fn take_disposables(&mut self, list: Value) -> Vec<Disposable> {
        let Some(index) = self.disposal_of(list) else {
            return Vec::new();
        };
        let Some(Internal::Disposal(state)) = self.internals.get_mut(index as usize) else {
            return Vec::new();
        };
        let mut taken = std::mem::take(&mut state.resources);
        taken.reverse();
        taken
    }

    /// Whether a `DisposableStack` has been disposed of.
    pub(crate) fn disposal_is_done(&self, list: Value) -> bool {
        match self
            .disposal_of(list)
            .and_then(|index| self.internals.get(index as usize))
        {
            Some(Internal::Disposal(state)) => state.disposed,
            _ => false,
        }
    }

    /// Marks one as disposed of, so that everything on it refuses from then on.
    pub(crate) fn mark_disposal_done(&mut self, list: Value) {
        let Some(index) = self.disposal_of(list) else {
            return;
        };
        if let Some(Internal::Disposal(state)) = self.internals.get_mut(index as usize) {
            state.disposed = true;
        }
    }

    /// Moves one list's resources onto another and empties the first.
    pub(crate) fn move_disposables(&mut self, from: Value, to: Value) {
        let taken = {
            let Some(index) = self.disposal_of(from) else {
                return;
            };
            match self.internals.get_mut(index as usize) {
                Some(Internal::Disposal(state)) => std::mem::take(&mut state.resources),
                _ => return,
            }
        };
        let Some(index) = self.disposal_of(to) else {
            return;
        };
        if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
            state.resources = taken;
        }
    }

    /// `DisposeResources` for a list with nothing to wait for.
    ///
    /// `pending` is any error already leaving. Every resource is disposed of, and the last error
    /// wraps the ones it suppressed.
    ///
    /// # Errors
    /// The error the whole disposal amounts to, if there is one.
    pub(crate) fn dispose_resources(
        &mut self,
        list: Value,
        pending: Option<Value>,
    ) -> JsResult<()> {
        self.in_root_scope(|engine| engine.dispose_resources_inner(list, pending))
    }

    fn dispose_resources_inner(&mut self, list: Value, pending: Option<Value>) -> JsResult<()> {
        // Taken off the list, so a Rust vector alone holds these values and methods while each
        // disposal runs, as it does the error carried.
        let resources = self.take_disposables(list);
        for resource in &resources {
            self.root(resource.value);
            self.root(resource.method);
        }
        let mut completion = pending;
        if let Some(error) = completion {
            self.root(error);
        }
        for resource in resources {
            if resource.method.is_empty() {
                continue;
            }
            if let Err(error) = self.call(resource.method, resource.value, &[]) {
                let wrapped = self.suppress(error, completion)?;
                self.root(wrapped);
                completion = Some(wrapped);
            }
        }
        match completion {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// One step of a waiting disposal, up to the next resource to wait for.
    ///
    /// `None` when nothing is left. The loop is cut at its awaits, since a native cannot wait. A
    /// `null` resource's wait is paid once, as if waited for.
    pub(crate) fn dispose_step(&mut self, list: Value) -> Option<Value> {
        let depth = self.roots.len();
        let step = self.dispose_step_inner(list);
        self.roots.truncate(depth);
        step
    }

    fn dispose_step_inner(&mut self, list: Value) -> Option<Value> {
        let index = self.disposal_of(list)?;
        loop {
            let Some(Internal::Disposal(state)) = self.internal_mut(index) else {
                return None;
            };
            let Some(resource) = state.resources.last().copied() else {
                let owed = state.needs_await && !state.has_awaited;
                state.needs_await = false;
                return owed.then_some(Value::UNDEFINED);
            };
            if !resource.waiting && state.needs_await && !state.has_awaited {
                state.needs_await = false;
                return Some(Value::UNDEFINED);
            }
            state.resources.pop();
            if resource.method.is_empty() {
                state.needs_await |= resource.waiting;
                continue;
            }
            // Off the list, a resource is held by nothing but this frame while its method runs.
            self.root(resource.value);
            self.root(resource.method);
            let called = self.call(resource.method, resource.value, &[]);
            match called {
                Ok(result) if resource.waiting => {
                    if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
                        state.has_awaited = true;
                    }
                    return Some(result);
                }
                Ok(_) => {}
                Err(error) => self.record_disposal_failure(list, error),
            }
        }
    }

    /// An error the walk met, a throwing method or a rejected wait.
    ///
    /// Joined to the one it was already carrying.
    pub(crate) fn record_disposal_failure(&mut self, list: Value, error: Value) {
        let Some(index) = self.disposal_of(list) else {
            return;
        };
        let carried = match self.internals.get(index as usize) {
            Some(Internal::Disposal(state)) => state.pending,
            _ => None,
        };
        let depth = self.roots.len();
        self.root(error);
        if let Some(carried) = carried {
            self.root(carried);
        }
        let wrapped = self.suppress(error, carried).unwrap_or(error);
        self.roots.truncate(depth);
        if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
            state.pending = Some(wrapped);
        }
    }

    /// Sets the error a walk starts with, the one the block was leaving with.
    pub(crate) fn seed_disposal(&mut self, list: Value, error: Value) {
        let Some(index) = self.disposal_of(list) else {
            return;
        };
        if let Some(Internal::Disposal(state)) = self.internal_mut(index) {
            state.pending = Some(error);
        }
    }

    /// What a walk out of resources amounts to, the error it carried, if any.
    ///
    /// # Errors
    /// That error.
    pub(crate) fn finish_disposal(&mut self, list: Value) -> JsResult<()> {
        let Some(index) = self.disposal_of(list) else {
            return Ok(());
        };
        let pending = match self.internal_mut(index) {
            Some(Internal::Disposal(state)) => {
                state.needs_await = false;
                state.has_awaited = false;
                state.pending.take()
            }
            _ => None,
        };
        match pending {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// `DisposeResources` for `disposeAsync`, waiting by promise reactions.
    ///
    /// Settles `capability` in the last wait's reaction, where the specification's function
    /// returns.
    pub(crate) fn dispose_async(&mut self, list: Value, capability: ObjectId) {
        // Both are held by nothing else until a reaction is arranged, and disposing of a resource
        // is a program that runs in between.
        let depth = self.roots.len();
        self.root(list);
        self.root_object(capability);
        self.dispose_async_walk(list, capability);
        self.roots.truncate(depth);
    }

    fn dispose_async_walk(&mut self, list: Value, capability: ObjectId) {
        loop {
            let Some(awaited) = self.dispose_step(list) else {
                match self.finish_disposal(list) {
                    Ok(()) => {
                        crate::builtins::resolve_host_promise(self, capability, Value::UNDEFINED);
                    }
                    Err(error) => crate::builtins::reject_host_promise(self, capability, error),
                }
                return;
            };
            // What is waited for may be a thenable, and asking it for its `then` is another
            // program, a `PromiseResolve` that throws is an `Await` that threw.
            self.root(awaited);
            let promise = match crate::builtins::promise_resolve(self, awaited) {
                Ok(promise) if promise.is_object() => ObjectId::from_raw(promise.as_handle()),
                Ok(_) => continue,
                Err(error) => {
                    self.record_disposal_failure(list, error);
                    continue;
                }
            };
            let next = self.make_native("", 1, |engine, _, _| {
                engine.resume_disposal(false, Value::UNDEFINED)
            });
            let failed = self.make_native("", 1, |engine, _, args| {
                engine.resume_disposal(true, Engine::arg(args, 0))
            });
            for helper in [next, failed] {
                self.set_internal_slot(helper, "list", list);
                self.set_internal_slot(helper, "capability", Value::object(capability.raw()));
            }
            let (ok, err) = (Value::object(next.raw()), Value::object(failed.raw()));
            crate::builtins::host_then(self, promise, ok, err);
            return;
        }
    }

    /// Carries an asynchronous disposal on from the reaction that was waiting for one.
    ///
    /// # Errors
    /// Never, everything it could go wrong with settles the promise instead.
    fn resume_disposal(&mut self, failed: bool, error: Value) -> JsResult {
        let list = self.slot_of_running("list")?;
        let capability = self.slot_of_running("capability")?;
        if failed {
            self.record_disposal_failure(list, error);
        }
        self.dispose_async(list, ObjectId::from_raw(capability.as_handle()));
        Ok(Value::UNDEFINED)
    }

    /// One error thrown over another, a `SuppressedError` holding both, or just the new one.
    ///
    /// # Errors
    /// Never in practice, as building it touches nothing a program can intercept.
    pub(crate) fn suppress(&mut self, error: Value, suppressed: Option<Value>) -> JsResult {
        let Some(suppressed) = suppressed else {
            return Ok(error);
        };
        let made = self.make_error(
            NativeError::Suppressed,
            "an error was suppressed by another",
        );
        if made.is_object() {
            let object = ObjectId::from_raw(made.as_handle());
            let attributes = crate::heap::shape::Attributes::BUILTIN;
            for (name, value) in [("error", error), ("suppressed", suppressed)] {
                let key = self.key(name);
                let property = crate::ops::property::Property::data(value, attributes);
                self.define_own_property(object, key, property)?;
            }
        }
        Ok(made)
    }
}
