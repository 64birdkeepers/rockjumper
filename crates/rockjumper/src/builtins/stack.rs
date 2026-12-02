// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `DisposableStack` and `AsyncDisposableStack`.
//!
//! A stack is the list a `using` block keeps, handed to the program, so `use`, `adopt` and
//! `defer` append to it ([`ops::dispose`]) and disposal walks it backwards.
//!
//! [`ops::dispose`]: crate::ops::dispose

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::dispose::Hint;
use crate::ops::property::Property;
use crate::realm::WellKnown;
use crate::value::Value;

/// Builds both stacks.
pub(super) fn install(engine: &mut Engine) {
    sync_stack(engine);
    async_stack(engine);
}

/// The list behind a stack, if this object is one of the right kind.
fn stack_of(engine: &mut Engine, this: Value, waiting: bool, method: &str) -> JsResult<Value> {
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        let key = engine.internal_slot_key(if waiting {
            "async disposables"
        } else {
            "disposables"
        });
        if let Some(property) = engine.ordinary_own_property(object, key) {
            return Ok(property.value);
        }
    }
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

/// The one both constructors share, a fresh object with an empty list on it.
fn build(engine: &mut Engine, this: Value, waiting: bool) -> JsResult {
    let object = engine.this_object(this, "a disposable stack")?;
    let list = engine.new_disposal();
    let key = engine.internal_slot_key(if waiting {
        "async disposables"
    } else {
        "disposables"
    });
    let property = Property::data(list, Attributes::NONE);
    engine.define_own_property(object, key, property)?;
    Ok(Value::object(object.raw()))
}

/// Refuses anything on a stack that has already been disposed of.
///
/// A `ReferenceError` and not a `TypeError`, the specification treats a spent stack as a resource
/// that is no longer there rather than as one of the wrong shape.
fn require_open(engine: &mut Engine, list: Value, method: &str) -> JsResult<()> {
    if engine.disposal_is_done(list) {
        return engine.throw_reference_error(Message::DisposableStackIsDisposed, &[method]);
    }
    Ok(())
}

fn sync_stack(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.disposable_stack_prototype = prototype;
    let constructor = engine.make_constructor("DisposableStack", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, _| build(engine, this, false));
    engine.to_string_tag(prototype, "DisposableStack");

    engine.getter(prototype, "disposed", |engine, this, _| {
        let list = stack_of(
            engine,
            this,
            false,
            "get DisposableStack.prototype.disposed",
        )?;
        Ok(Value::bool(engine.disposal_is_done(list)))
    });
    engine.receiver_method(prototype, "use", 1, |engine, this, args| {
        let list = stack_of(engine, this, false, "DisposableStack.prototype.use")?;
        require_open(engine, list, "DisposableStack.prototype.use")?;
        let value = Engine::arg(args, 0);
        engine.add_disposable(list, value, Hint::Sync)?;
        Ok(value)
    });
    engine.receiver_method(prototype, "adopt", 2, |engine, this, args| {
        let list = stack_of(engine, this, false, "DisposableStack.prototype.adopt")?;
        require_open(engine, list, "DisposableStack.prototype.adopt")?;
        let value = Engine::arg(args, 0);
        let on_dispose = Engine::arg(args, 1);
        if !engine.is_callable(on_dispose) {
            let shown = engine.describe(on_dispose);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        // The value is not asked for a dispose method, the caller supplied one, and it is called
        // with the value as its argument rather than as its receiver.
        let closure = engine.make_native("", 0, |engine, _, _| {
            let held = engine.slot_of_running("adopted")?;
            let method = engine.slot_of_running("onDispose")?;
            engine.call(method, Value::UNDEFINED, &[held])
        });
        engine.set_internal_slot(closure, "adopted", value);
        engine.set_internal_slot(closure, "onDispose", on_dispose);
        engine.add_disposable_callback(list, Value::object(closure.raw()), Hint::Sync);
        Ok(value)
    });
    engine.receiver_method(prototype, "defer", 1, |engine, this, args| {
        let list = stack_of(engine, this, false, "DisposableStack.prototype.defer")?;
        require_open(engine, list, "DisposableStack.prototype.defer")?;
        let on_dispose = Engine::arg(args, 0);
        if !engine.is_callable(on_dispose) {
            let shown = engine.describe(on_dispose);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        engine.add_disposable_callback(list, on_dispose, Hint::Sync);
        Ok(Value::UNDEFINED)
    });
    engine.receiver_method(prototype, "move", 0, |engine, this, _| {
        let list = stack_of(engine, this, false, "DisposableStack.prototype.move")?;
        require_open(engine, list, "DisposableStack.prototype.move")?;
        let made = engine.construct_stack(false)?;
        let other = stack_of(engine, made, false, "DisposableStack.prototype.move")?;
        engine.move_disposables(list, other);
        engine.mark_disposal_done(list);
        Ok(made)
    });
    let dispose = engine.receiver_method(prototype, "dispose", 0, |engine, this, _| {
        let list = stack_of(engine, this, false, "DisposableStack.prototype.dispose")?;
        if engine.disposal_is_done(list) {
            return Ok(Value::UNDEFINED);
        }
        engine.mark_disposal_done(list);
        engine.dispose_resources(list, None)?;
        Ok(Value::UNDEFINED)
    });
    let key = crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::Dispose));
    engine.define_builtin(prototype, key, Value::object(dispose.raw()));
    engine.global_property("DisposableStack", Value::object(constructor.raw()));
}

fn async_stack(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    engine.realm.async_disposable_stack_prototype = prototype;
    let constructor =
        engine.make_constructor("AsyncDisposableStack", 0, prototype, |engine, _, _| {
            engine.throw_requires_new()
        });
    engine.set_construct(constructor, |engine, this, _| build(engine, this, true));
    engine.to_string_tag(prototype, "AsyncDisposableStack");

    engine.getter(prototype, "disposed", |engine, this, _| {
        let list = stack_of(
            engine,
            this,
            true,
            "get AsyncDisposableStack.prototype.disposed",
        )?;
        Ok(Value::bool(engine.disposal_is_done(list)))
    });
    engine.receiver_method(prototype, "use", 1, |engine, this, args| {
        let list = stack_of(engine, this, true, "AsyncDisposableStack.prototype.use")?;
        require_open(engine, list, "AsyncDisposableStack.prototype.use")?;
        let value = Engine::arg(args, 0);
        engine.add_disposable(list, value, Hint::Async)?;
        Ok(value)
    });
    engine.receiver_method(prototype, "adopt", 2, |engine, this, args| {
        let list = stack_of(engine, this, true, "AsyncDisposableStack.prototype.adopt")?;
        require_open(engine, list, "AsyncDisposableStack.prototype.adopt")?;
        let value = Engine::arg(args, 0);
        let on_dispose = Engine::arg(args, 1);
        if !engine.is_callable(on_dispose) {
            let shown = engine.describe(on_dispose);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        let closure = engine.make_native("", 0, |engine, _, _| {
            let held = engine.slot_of_running("adopted")?;
            let method = engine.slot_of_running("onDispose")?;
            engine.call(method, Value::UNDEFINED, &[held])
        });
        engine.set_internal_slot(closure, "adopted", value);
        engine.set_internal_slot(closure, "onDispose", on_dispose);
        engine.add_disposable_callback(list, Value::object(closure.raw()), Hint::Async);
        Ok(value)
    });
    engine.receiver_method(prototype, "defer", 1, |engine, this, args| {
        let list = stack_of(engine, this, true, "AsyncDisposableStack.prototype.defer")?;
        require_open(engine, list, "AsyncDisposableStack.prototype.defer")?;
        let on_dispose = Engine::arg(args, 0);
        if !engine.is_callable(on_dispose) {
            let shown = engine.describe(on_dispose);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        engine.add_disposable_callback(list, on_dispose, Hint::Async);
        Ok(Value::UNDEFINED)
    });
    engine.receiver_method(prototype, "move", 0, |engine, this, _| {
        let list = stack_of(engine, this, true, "AsyncDisposableStack.prototype.move")?;
        require_open(engine, list, "AsyncDisposableStack.prototype.move")?;
        let made = engine.construct_stack(true)?;
        let other = stack_of(engine, made, true, "AsyncDisposableStack.prototype.move")?;
        engine.move_disposables(list, other);
        engine.mark_disposal_done(list);
        Ok(made)
    });
    let dispose = engine.method(prototype, "disposeAsync", 0, |engine, this, _| {
        let promise = crate::builtins::new_promise_for_host(engine);
        let answer = Value::object(promise.raw());
        // Nothing refers to it yet and everything below allocates.
        engine.root(answer);
        let list = match stack_of(
            engine,
            this,
            true,
            "AsyncDisposableStack.prototype.disposeAsync",
        ) {
            Ok(list) => list,
            Err(error) => {
                crate::builtins::reject_host_promise(engine, promise, error);
                return Ok(answer);
            }
        };
        if engine.disposal_is_done(list) {
            crate::builtins::resolve_host_promise(engine, promise, Value::UNDEFINED);
            return Ok(answer);
        }
        engine.mark_disposal_done(list);
        engine.dispose_async(list, promise);
        Ok(answer)
    });
    let key =
        crate::heap::object::PropertyKey::Symbol(engine.realm.symbol(WellKnown::AsyncDispose));
    engine.define_builtin(prototype, key, Value::object(dispose.raw()));
    engine.global_property("AsyncDisposableStack", Value::object(constructor.raw()));
}

impl Engine {
    /// A fresh stack of either kind, which is what `move` hands back.
    ///
    /// # Errors
    /// Never, the object is built here rather than by anything a program wrote.
    fn construct_stack(&mut self, waiting: bool) -> JsResult {
        let prototype = if waiting {
            self.realm.async_disposable_stack_prototype
        } else {
            self.realm.disposable_stack_prototype
        };
        let object = self.new_object(prototype);
        let list = self.new_disposal();
        let key = self.internal_slot_key(if waiting {
            "async disposables"
        } else {
            "disposables"
        });
        let property = Property::data(list, Attributes::NONE);
        self.define_own_property(object, key, property)?;
        Ok(Value::object(object.raw()))
    }
}
