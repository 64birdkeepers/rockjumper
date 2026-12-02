// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Iterator`, and the helpers that make one a pipeline.
//!
//! A helper is another iterator pulling one element at a time from the one below, so
//! `it.map(f).take(2)` calls `f` twice. A helper that stops early closes the iterator underneath by
//! calling its `return`, so an abandoned generator is not left suspended.

use crate::JsResult;
use crate::engine::{Engine, RootGuard};
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::WellKnown;
use crate::value::Value;

/// Builds `Iterator`, its prototype's helpers, and `%IteratorHelperPrototype%`.
pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.realm.iterator_prototype;

    // `Iterator` itself cannot be constructed, only inherited from. `new Iterator()` is a
    // `TypeError` and `class X extends Iterator {}` is not.
    let constructor = engine.make_constructor_unlinked("Iterator", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    engine.set_construct(constructor, |engine, this, _| {
        let target = engine.native_new_target;
        if !target.is_object()
            || ObjectId::from_raw(target.as_handle()) == engine.realm.iterator_constructor
        {
            return engine.throw_type_error(Message::ConstructAbstractClass, &["Iterator"]);
        }
        Ok(this)
    });
    engine.realm.iterator_constructor = constructor;

    // `Symbol.toStringTag` on `Iterator.prototype` is an accessor, not a value, and its setter
    // refuses rather than throwing, which is what lets a subclass define its own.
    tolerant_accessor(engine, prototype, WellKnown::ToStringTag, "Iterator");
    let constructor_key = engine.key("constructor");
    let getter = engine.make_free_native("get constructor", 0, |engine, _, _| {
        Ok(Value::object(engine.realm.iterator_constructor.raw()))
    });
    let setter = engine.make_native("set constructor", 1, |engine, this, args| {
        let home = Value::object(engine.realm.iterator_prototype.raw());
        let key = engine.string_value("constructor");
        let key = engine.to_property_key(key)?;
        super::set_ignoring_prototype(engine, this, home, key, Engine::arg(args, 0))
    });
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, constructor_key, property);

    engine.free_method(constructor, "from", 1, |engine, _, args| {
        let value = Engine::arg(args, 0);
        // `GetIteratorFlattenable(value, iterate-string-primitives)`, a string is iterated as any
        // iterable is, and every other primitive is refused.
        if !value.is_object() && !value.is_string() {
            return engine.throw_type_error(Message::CalledOnNonObject, &["Iterator.from"]);
        }
        let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
        let hook = engine.get_on_value(value, key)?;
        // Without a `Symbol.iterator`, the object is taken to be an iterator itself.
        let iterator = if hook.is_nullish() {
            value
        } else {
            // `GetMethod`, a `Symbol.iterator` that is neither absent nor callable is a mistake,
            // not a reason to treat the object as a bare iterator.
            if !engine.is_callable(hook) {
                let holder = engine.to_object(value)?;
                return Err(property_not_function(engine, hook, key, holder));
            }
            engine.call(hook, value, &[])?
        };
        if !iterator.is_object() {
            let shown = engine.describe(value);
            return engine.throw_type_error(Message::NotIterable, &[&shown]);
        }
        engine.root(iterator);
        let next = iterator_direct(engine, iterator)?;
        // `OrdinaryHasInstance(%Iterator%, iterator)`, asked as a program would, through a proxy's
        // `getPrototypeOf`.
        let mut at = ObjectId::from_raw(iterator.as_handle());
        let mut hops = 0;
        loop {
            at = engine.prototype_step(at, &mut hops)?;
            if at.is_none() {
                break;
            }
            if at == engine.realm.iterator_prototype {
                return Ok(iterator);
            }
        }
        Ok(wrap_valid(engine, iterator, next))
    });
    engine.free_method(constructor, "concat", 0, |engine, _, args| {
        // Every item is checked and its `Symbol.iterator` read now, and each is opened only once
        // the one before it has run out.
        let mut iterables = Vec::with_capacity(args.len() * 2);
        for &item in args {
            if !item.is_object() {
                return engine.throw_type_error(Message::CalledOnNonObject, &["Iterator.concat"]);
            }
            let object = ObjectId::from_raw(item.as_handle());
            let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
            let method = engine.get(object, key)?;
            if method.is_nullish() {
                let shown = engine.describe(item);
                return engine.throw_type_error(Message::NotIterable, &[&shown]);
            }
            if !engine.is_callable(method) {
                return Err(property_not_function(engine, method, key, object));
            }
            engine.push_rooted(&mut iterables, item);
            engine.push_rooted(&mut iterables, method);
        }
        let count = iterables.len() / 2;
        let list = engine.new_array(iterables);
        // No source of its own, so `return` before the first `next` has nothing to close.
        let helper = wrap(engine, Value::UNDEFINED, Value::UNDEFINED, Helper::Concat);
        let object = ObjectId::from_raw(helper.as_handle());
        engine.set_internal_slot(object, ITERABLES, Value::object(list.raw()));
        engine.set_internal_slot(object, "total", Value::from(count));
        engine.set_internal_slot(object, "count", Value::int(0));
        Ok(helper)
    });
    wrapper_prototype(engine, constructor);

    // the helpers
    helper_prototype(engine);
    engine.free_method(prototype, "map", 1, |engine, this, args| {
        make(engine, this, args, Helper::Map)
    });
    engine.free_method(prototype, "filter", 1, |engine, this, args| {
        make(engine, this, args, Helper::Filter)
    });
    engine.free_method(prototype, "take", 1, |engine, this, args| {
        make(engine, this, args, Helper::Take)
    });
    engine.free_method(prototype, "drop", 1, |engine, this, args| {
        make(engine, this, args, Helper::Drop)
    });
    engine.free_method(prototype, "flatMap", 1, |engine, this, args| {
        make(engine, this, args, Helper::FlatMap)
    });

    // the ones that run the pipeline to the end
    engine.free_method(prototype, "toArray", 0, |engine, this, _| {
        let values = drain(engine, this)?;
        let array = engine.new_array(values);
        Ok(Value::object(array.raw()))
    });
    engine.free_method(prototype, "forEach", 1, |engine, this, args| {
        consume::<CONSUME_FOR_EACH>(engine, this, args)
    });
    engine.free_method(prototype, "some", 1, consume::<CONSUME_SOME>);
    engine.free_method(prototype, "every", 1, consume::<CONSUME_EVERY>);
    engine.free_method(prototype, "find", 1, consume::<CONSUME_FIND>);
    engine.free_method(prototype, "includes", 1, includes);
    engine.free_method(prototype, "join", 1, join);
    engine.free_method(prototype, "reduce", 1, |engine, this, args| {
        if !this.is_object() {
            return Err(called_on_non_object(engine));
        }
        let callback = Engine::arg(args, 0);
        if !engine.is_callable(callback) {
            // A bad argument closes the iterator before it reports, exactly as the helpers do.
            close_iterator(engine, this);
            return Err(super::array::callback_not_callable(engine, callback));
        }
        let next = iterator_direct(engine, this)?;
        let held = engine.root(Value::UNDEFINED);
        // One value at a time, a reducer that throws stops the walk there, with the iterator closed
        // and nothing further pulled from it.
        let (mut total, mut index) = if args.len() > 1 {
            (args[1], 0usize)
        } else {
            match pull(engine, this, next, held)? {
                Some(first) => (first, 1usize),
                None => return engine.throw_type_error(Message::IteratorReduceNoInitial, &[]),
            }
        };
        // The running total is the reducer's own answer from last time, and pulling the next value
        // is a whole program, nothing but this local holds it in between.
        let total_held = engine.root(total);
        let callback = engine.prepare_callback(callback);
        loop {
            engine.count_step()?;
            let Some(value) = pull(engine, this, next, held)? else {
                return Ok(total);
            };
            let at = Value::from(index);
            match engine.call_prepared_callback(&callback, Value::UNDEFINED, &[total, value, at]) {
                Ok(answer) => {
                    engine.replace_root(total_held, answer);
                    total = answer;
                }
                Err(error) => return Err(closing(engine, this, error)),
            }
            index += 1;
        }
    });
}

/// Which helper an object is.
///
/// One kind rather than five prototypes, because they share every part but the one line in `next`
/// that decides what to do with an element.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Helper {
    /// `map`.
    Map,
    /// `filter`.
    Filter,
    /// `take`.
    Take,
    /// `drop`.
    Drop,
    /// `flatMap`.
    FlatMap,
    /// `Iterator.concat`, which has no source, only the iterables it opens one after another.
    Concat,
}

impl Helper {
    /// The number the object records, since a slot holds a value, not a Rust enum.
    const fn tag(self) -> u32 {
        self as u32
    }

    /// The other way round.
    const fn from_tag(tag: u32) -> Self {
        match tag {
            0 => Self::Map,
            1 => Self::Filter,
            2 => Self::Take,
            3 => Self::Drop,
            4 => Self::FlatMap,
            _ => Self::Concat,
        }
    }
}

/// Where an `Iterator.concat` helper keeps its items, each followed by its `Symbol.iterator`.
const ITERABLES: &str = "iterables";

/// `%IteratorHelperPrototype%`, one `next` for all five, and a `return` that closes the chain.
fn helper_prototype(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.realm.iterator_helper_prototype = prototype;
    tolerant_accessor(engine, prototype, WellKnown::ToStringTag, "Iterator Helper");

    engine.receiver_method(prototype, "next", 0, |engine, this, _| {
        let object = require_helper(engine, this)?;
        // A helper is a generator in every way that matters, including that asking it for a value
        // from inside its own callback is an error rather than a reentrant pull.
        if engine.slot_of_running_object(object, "running")? == Value::TRUE {
            return engine.throw_type_error(Message::GeneratorRunning, &[]);
        }
        engine.set_internal_slot(object, "running", Value::TRUE);
        let result = step(engine, object);
        engine.set_internal_slot(object, "running", Value::FALSE);
        result
    });
    engine.receiver_method(prototype, "return", 0, |engine, this, _| {
        let object = require_helper(engine, this)?;
        // A helper that has already finished forwards nothing, the iterator underneath was closed
        // when it finished, and closing it twice would call its `return` twice.
        if engine.slot_of_running_object(object, "done")? == Value::TRUE {
            return Ok(engine.iter_result(Value::UNDEFINED, true));
        }
        if engine.slot_of_running_object(object, "running")? == Value::TRUE {
            return engine.throw_type_error(Message::GeneratorRunning, &[]);
        }
        // A helper never started completes first and closes after, and a started one resumes with a
        // return and runs while the iterators close (`GeneratorResumeAbrupt`).
        let started = engine
            .slot_of_running_object(object, "seen")?
            .to_number()
            .unwrap_or(0.0)
            > 0.0;
        if started {
            engine.set_internal_slot(object, "running", Value::TRUE);
        } else {
            finish(engine, object);
        }
        let closed = close_helper(engine, object);
        if started {
            engine.set_internal_slot(object, "running", Value::FALSE);
            finish(engine, object);
        }
        closed?;
        Ok(engine.iter_result(Value::UNDEFINED, true))
    });
}

/// Closes what a helper is walking, a `flatMap`'s inner iterator first, then the source.
///
/// A normal completion, so what the source's `return` throws is thrown.
fn close_helper(engine: &mut Engine, object: ObjectId) -> JsResult<()> {
    let inner = engine.slot_of_running_object(object, "inner")?;
    let source = engine.slot_of_running_object(object, "source")?;
    if inner.is_object() {
        engine.set_internal_slot(object, "inner", Value::UNDEFINED);
        // What the inner `return` throws is thrown, once the source is closed as well
        // (`IfAbruptCloseIterator`).
        if let Err(error) = engine.close_iterator(inner) {
            close_iterator(engine, source);
            return Err(error);
        }
    }
    engine.close_iterator(source)
}

/// Builds one helper over the receiver.
fn make(engine: &mut Engine, this: Value, args: &[Value], kind: Helper) -> JsResult {
    if !this.is_object() {
        return Err(called_on_non_object(engine));
    }
    let argument = Engine::arg(args, 0);
    match kind {
        Helper::Take | Helper::Drop => {
            // The count is read and checked *now*, before anything is pulled, and a bad one closes
            // the iterator rather than leaving it open.
            let number = match engine.to_number(argument) {
                Ok(number) => number,
                Err(error) => return Err(closing(engine, this, error)),
            };
            // `NaN`, a finite count past the largest safe integer, or a negative one after
            // truncation, so `drop(-0.5)` is `drop(0)`.
            let refused =
                number.is_nan() || (number.is_finite() && number > 9_007_199_254_740_991.0);
            if refused || number.trunc() < 0.0 {
                close_iterator(engine, this);
                let shown = engine.describe(argument);
                return engine.throw_range_error(Message::MustBePositive, &[&shown]);
            }
            let next = match iterator_direct(engine, this) {
                Ok(next) => next,
                Err(error) => return Err(closing(engine, this, error)),
            };
            let helper = wrap(engine, this, next, kind);
            let object = ObjectId::from_raw(helper.as_handle());
            engine.set_internal_slot(object, "count", Value::number(number.trunc()));
            Ok(helper)
        }
        _ => {
            if !engine.is_callable(argument) {
                close_iterator(engine, this);
                // `flatMap` names itself here, where the other helpers name the value.
                if matches!(kind, Helper::FlatMap) {
                    return engine.throw_type_error(
                        Message::CalledNonCallable,
                        &["Iterator.prototype.flatMap"],
                    );
                }
                return Err(super::array::callback_not_callable(engine, argument));
            }
            let next = match iterator_direct(engine, this) {
                Ok(next) => next,
                Err(error) => return Err(closing(engine, this, error)),
            };
            let helper = wrap(engine, this, next, kind);
            let object = ObjectId::from_raw(helper.as_handle());
            engine.set_internal_slot(object, "callback", argument);
            Ok(helper)
        }
    }
}

/// `%WrapForValidIteratorPrototype%`, what `Iterator.from` makes of a foreign iterator.
///
/// Its `next` and `return` hand on whatever the iterator underneath answers.
fn wrapper_prototype(engine: &mut Engine, constructor: ObjectId) {
    let prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.receiver_method(prototype, "next", 0, |engine, this, _| {
        let (iterator, next) = require_wrapper(engine, this)?;
        engine.call(next, iterator, &[])
    });
    engine.receiver_method(prototype, "return", 0, |engine, this, _| {
        let (iterator, _) = require_wrapper(engine, this)?;
        let base = ObjectId::from_raw(iterator.as_handle());
        let key = engine.key("return");
        let hook = engine.get(base, key)?;
        if hook.is_nullish() {
            return Ok(engine.iter_result(Value::UNDEFINED, true));
        }
        if !engine.is_callable(hook) {
            return Err(property_not_function(engine, hook, key, base));
        }
        // Called with nothing, the argument `return` was given is not passed on.
        engine.call(hook, iterator, &[])
    });
    engine.set_internal_slot(
        constructor,
        WRAPPER_PROTOTYPE,
        Value::object(prototype.raw()),
    );
}

/// Where [`wrapper_prototype`] keeps it, and the two slots a wrapper holds.
const WRAPPER_PROTOTYPE: &str = "wrapper prototype";
const ITERATED: &str = "iterated";
const ITERATED_NEXT: &str = "iterated next";

/// A wrapper over `iterator`, with the `next` read off it once.
fn wrap_valid(engine: &mut Engine, iterator: Value, next: Value) -> Value {
    let key = engine.internal_slot_key(WRAPPER_PROTOTYPE);
    let prototype = engine
        .ordinary_own_property(engine.realm.iterator_constructor, key)
        .map_or(engine.realm.iterator_prototype, |held| {
            ObjectId::from_raw(held.value.as_handle())
        });
    let object = engine.new_object(prototype);
    engine.set_internal_slot(object, ITERATED, iterator);
    engine.set_internal_slot(object, ITERATED_NEXT, next);
    Value::object(object.raw())
}

/// A wrapper's iterator and `next`, `RequireInternalSlot(O, [[Iterated]])`, from any realm.
fn require_wrapper(engine: &mut Engine, this: Value) -> JsResult<(Value, Value)> {
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        let key = engine.internal_slot_key(ITERATED);
        if let Some(held) = engine.ordinary_own_property(object, key) {
            let key = engine.internal_slot_key(ITERATED_NEXT);
            let next = engine
                .ordinary_own_property(object, key)
                .map_or(Value::UNDEFINED, |held| held.value);
            return Ok((held.value, next));
        }
    }
    let method = format!(
        "%WrapForValidIteratorPrototype%.{}",
        engine.name_of_function(engine.running_native)
    );
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[&method, &shown])
}

/// The object a helper is, the iterator underneath, its `next`, the kind, and a counter.
fn wrap(engine: &mut Engine, source: Value, next: Value, kind: Helper) -> Value {
    let object = engine.new_object(engine.realm.iterator_helper_prototype);
    engine.set_internal_slot(object, "source", source);
    engine.set_internal_slot(object, "next", next);
    engine.set_internal_slot(object, "kind", Value::from(kind.tag()));
    engine.set_internal_slot(object, "seen", Value::int(0));
    engine.set_internal_slot(object, "done", Value::FALSE);
    engine.set_internal_slot(object, "running", Value::FALSE);
    // The iterator a `flatMap` is part-way through, and its `next`.
    engine.set_internal_slot(object, "inner", Value::UNDEFINED);
    engine.set_internal_slot(object, "innerNext", Value::UNDEFINED);
    Value::object(object.raw())
}

/// `GetIteratorDirect`, the object and its `next`, read exactly once.
///
/// So an accessor returning a fresh function each read is asked only when the helper is made.
///
/// # Errors
/// Whatever reading `next` throws.
fn iterator_direct(engine: &mut Engine, source: Value) -> JsResult<Value> {
    if !source.is_object() {
        return Err(called_on_non_object(engine));
    }
    let object = ObjectId::from_raw(source.as_handle());
    // Read once, at the start, and then used for the whole walk, during which the object it was
    // read off is free to drop it. Every caller keeps it in a Rust local, so it is held here.
    let next = engine.get(object, engine.realm.keys.next)?;
    engine.root(next);
    Ok(next)
}

/// `GetIteratorFlattenable`, what a `flatMap`'s mapper handed back, as an iterator and its `next`.
///
/// A primitive is refused, a string too, so a `flatMap` over words gives words and not letters.
///
/// # Errors
/// A `TypeError` for a primitive or a non-object iterator, and whatever the reads throw.
fn iterator_flattenable(engine: &mut Engine, value: Value) -> JsResult<(Value, Value)> {
    if !value.is_object() {
        return engine
            .throw_type_error(Message::CalledOnNonObject, &["Iterator.prototype.flatMap"]);
    }
    let object = ObjectId::from_raw(value.as_handle());
    let key = PropertyKey::Symbol(engine.realm.symbol(WellKnown::Iterator));
    let method = engine.get(object, key)?;
    // No `Symbol.iterator` at all means the object is already the iterator.
    let iterator = if method.is_nullish() {
        value
    } else {
        if !engine.is_callable(method) {
            return Err(property_not_function(engine, method, key, object));
        }
        engine.call(method, value, &[])?
    };
    if !iterator.is_object() {
        let shown = engine.describe(value);
        return engine.throw_type_error(Message::NotIterable, &[&shown]);
    }
    engine.root(iterator);
    let next = iterator_direct(engine, iterator)?;
    Ok((iterator, next))
}

/// One step of any helper.
fn step(engine: &mut Engine, helper: ObjectId) -> JsResult {
    if engine.slot_of_running_object(helper, "done")? == Value::TRUE {
        return Ok(engine.iter_result(Value::UNDEFINED, true));
    }
    let source = engine.slot_of_running_object(helper, "source")?;
    let source_next = engine.slot_of_running_object(helper, "next")?;
    let tag = engine
        .slot_of_running_object(helper, "kind")?
        .to_number()
        .unwrap_or(0.0) as u32;
    let kind = Helper::from_tag(tag);
    if kind == Helper::Concat {
        return step_concat(engine, helper);
    }
    let held = engine.root(Value::UNDEFINED);

    loop {
        engine.count_step()?;
        // A `flatMap` part-way through an inner iterator takes from it first, one value at a time,
        // so an infinite inner sequence works.
        let inner = engine.slot_of_running_object(helper, "inner")?;
        if inner.is_object() {
            let inner_next = engine.slot_of_running_object(helper, "innerNext")?;
            match pull(engine, inner, inner_next, held) {
                Ok(Some(value)) => return Ok(engine.iter_result(value, false)),
                Ok(None) => {
                    engine.set_internal_slot(helper, "inner", Value::UNDEFINED);
                    engine.set_internal_slot(helper, "innerNext", Value::UNDEFINED);
                }
                Err(error) => {
                    engine.set_internal_slot(helper, "inner", Value::UNDEFINED);
                    return close_and_fail(engine, helper, source, error);
                }
            }
        }
        // What `drop` skips it steps over as `IteratorStep` does, reading each result's `done` and
        // never its `value`.
        if kind == Helper::Drop {
            let left = engine
                .slot_of_running_object(helper, "count")?
                .to_number()
                .unwrap_or(0.0);
            if left > 0.0 {
                engine.set_internal_slot(helper, "count", Value::number(left - 1.0));
                match step_over(engine, source, source_next) {
                    Ok(false) => continue,
                    Ok(true) => {
                        finish(engine, helper);
                        return Ok(engine.iter_result(Value::UNDEFINED, true));
                    }
                    Err(error) => {
                        finish(engine, helper);
                        return Err(error);
                    }
                }
            }
        }
        // `take` stops on the count rather than on the source.
        if kind == Helper::Take {
            let left = engine
                .slot_of_running_object(helper, "count")?
                .to_number()
                .unwrap_or(0.0);
            if left <= 0.0 {
                finish(engine, helper);
                // Closed on a *normal* completion, so what `return` throws is thrown, there is no
                // earlier failure for it to be less important than.
                close_iterator_loudly(engine, source)?;
                return Ok(engine.iter_result(Value::UNDEFINED, true));
            }
            engine.set_internal_slot(helper, "count", Value::number(left - 1.0));
        }
        // A source whose `next` throws, or answers with no object, ends the helper as a generator
        // ends by throwing, its closure completed, and it is not closed, it is what failed.
        let pulled = match pull(engine, source, source_next, held) {
            Ok(pulled) => pulled,
            Err(error) => {
                finish(engine, helper);
                return Err(error);
            }
        };
        let Some(value) = pulled else {
            finish(engine, helper);
            return Ok(engine.iter_result(Value::UNDEFINED, true));
        };
        let seen = engine
            .slot_of_running_object(helper, "seen")?
            .to_number()
            .unwrap_or(0.0);
        engine.set_internal_slot(helper, "seen", Value::number(seen + 1.0));
        let index = Value::number(seen);

        match kind {
            Helper::Take | Helper::Drop => return Ok(engine.iter_result(value, false)),
            Helper::Map => {
                let callback = engine.slot_of_running_object(helper, "callback")?;
                match engine.call(callback, Value::UNDEFINED, &[value, index]) {
                    Ok(mapped) => return Ok(engine.iter_result(mapped, false)),
                    Err(error) => return close_and_fail(engine, helper, source, error),
                }
            }
            Helper::Filter => {
                let callback = engine.slot_of_running_object(helper, "callback")?;
                match engine.call(callback, Value::UNDEFINED, &[value, index]) {
                    Ok(answer) => {
                        if engine.to_boolean(answer) {
                            return Ok(engine.iter_result(value, false));
                        }
                    }
                    Err(error) => return close_and_fail(engine, helper, source, error),
                }
            }
            Helper::FlatMap => {
                let callback = engine.slot_of_running_object(helper, "callback")?;
                let mapped = match engine.call(callback, Value::UNDEFINED, &[value, index]) {
                    Ok(mapped) => mapped,
                    Err(error) => return close_and_fail(engine, helper, source, error),
                };
                // One level, lazily, the inner iterator kept between calls, an empty one falling
                // through to the next pull. Its roots are let go once the helper holds it, or a
                // pull passing empty ones without end would grow the root list with every one.
                let depth = engine.roots.len();
                let opened = match iterator_flattenable(engine, mapped) {
                    Ok(opened) => opened,
                    Err(error) => return close_and_fail(engine, helper, source, error),
                };
                engine.set_internal_slot(helper, "inner", opened.0);
                engine.set_internal_slot(helper, "innerNext", opened.1);
                engine.roots.truncate(depth);
            }
            // Turned off before the loop, it has no source to pull from.
            Helper::Concat => return step_concat(engine, helper),
        }
    }
}

/// One step of an `Iterator.concat` helper, the open iterator first, the next item opened after.
///
/// What fails ends the helper without closing anything, as its closure ends on a thrown `?`.
fn step_concat(engine: &mut Engine, helper: ObjectId) -> JsResult {
    let held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        let inner = engine.slot_of_running_object(helper, "inner")?;
        if inner.is_object() {
            let inner_next = engine.slot_of_running_object(helper, "innerNext")?;
            let pulled = pull(engine, inner, inner_next, held);
            if !matches!(pulled, Ok(Some(_))) {
                engine.set_internal_slot(helper, "inner", Value::UNDEFINED);
                engine.set_internal_slot(helper, "innerNext", Value::UNDEFINED);
            }
            match pulled {
                // Suspended at a yield from here on, which `return` reads off `seen`.
                Ok(Some(value)) => {
                    engine.set_internal_slot(helper, "seen", Value::int(1));
                    return Ok(engine.iter_result(value, false));
                }
                Ok(None) => {}
                Err(error) => {
                    finish(engine, helper);
                    return Err(error);
                }
            }
        }
        let at = engine
            .slot_of_running_object(helper, "count")?
            .to_number()
            .unwrap_or(0.0) as u32;
        let total = engine
            .slot_of_running_object(helper, "total")?
            .to_number()
            .unwrap_or(0.0) as u32;
        if at >= total {
            finish(engine, helper);
            return Ok(engine.iter_result(Value::UNDEFINED, true));
        }
        engine.set_internal_slot(helper, "count", Value::from(at + 1));
        let list = engine.slot_of_running_object(helper, ITERABLES)?;
        let list = ObjectId::from_raw(list.as_handle());
        let item = engine.get(list, PropertyKey::Index(2 * at))?;
        let method = engine.get(list, PropertyKey::Index(2 * at + 1))?;
        // As for `flatMap`, the opened iterator's roots last until the helper holds it.
        let depth = engine.roots.len();
        let opened = engine.call(method, item, &[]).and_then(|iterator| {
            if !iterator.is_object() {
                return engine.throw_type_error(Message::SymbolIteratorInvalid, &[]);
            }
            engine.root(iterator);
            Ok((iterator, iterator_direct(engine, iterator)?))
        });
        match opened {
            Ok((iterator, next)) => {
                engine.set_internal_slot(helper, "inner", iterator);
                engine.set_internal_slot(helper, "innerNext", next);
                engine.roots.truncate(depth);
            }
            Err(error) => {
                finish(engine, helper);
                return Err(error);
            }
        }
    }
}

/// Pulls one value from an iterator by the `next` read when the helper was made.
///
/// The answer of `next` takes `held`, a slot the caller roots once for its whole walk, as a root
/// per pull would grow the root list by one with every turn of a walk that never ends.
fn pull(
    engine: &mut Engine,
    source: Value,
    next: Value,
    held: RootGuard,
) -> JsResult<Option<Value>> {
    let step = next_result(engine, source, next)?;
    // What `next` gave back is read twice with a getter's worth of JavaScript in between, and it
    // is nowhere but this local by then.
    engine.replace_root(held, Value::object(step.raw()));
    let done = engine.get(step, engine.realm.keys.done)?;
    if engine.to_boolean(done) {
        return Ok(None);
    }
    Ok(Some(engine.get(step, engine.realm.keys.value)?))
}

/// `IteratorStep`, whether the source's next result is done, its value left unread.
fn step_over(engine: &mut Engine, source: Value, next: Value) -> JsResult<bool> {
    let step = next_result(engine, source, next)?;
    let done = engine.get(step, engine.realm.keys.done)?;
    Ok(engine.to_boolean(done))
}

/// What the source's `next` answers, which must be an object.
fn next_result(engine: &mut Engine, source: Value, next: Value) -> JsResult<ObjectId> {
    if !source.is_object() {
        return Err(called_on_non_object(engine));
    }
    let result = engine.call(next, source, &[])?;
    if !result.is_object() {
        let shown = engine.describe(result);
        return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
    }
    Ok(ObjectId::from_raw(result.as_handle()))
}

/// Marks a helper finished.
fn finish(engine: &mut Engine, helper: ObjectId) {
    engine.set_internal_slot(helper, "done", Value::TRUE);
}

/// Closes the source and reports the error that made it necessary.
///
/// The error is held while `return` runs, since it is otherwise only in a Rust local.
fn close_and_fail(engine: &mut Engine, helper: ObjectId, source: Value, error: Value) -> JsResult {
    engine.root(error);
    finish(engine, helper);
    close_iterator(engine, source);
    Err(error)
}

/// The same for methods without a helper object, `reduce`, `some`, `every` and `find`.
///
/// And the argument checks the helpers do before building one.
fn closing(engine: &mut Engine, iterator: Value, error: Value) -> Value {
    engine.root(error);
    close_iterator(engine, iterator);
    error
}

/// `IteratorClose`, calls `return` if there is one, and ignores whatever it does.
///
/// The reason for closing matters more than anything the close can say.
fn close_iterator(engine: &mut Engine, iterator: Value) {
    if !iterator.is_object() {
        return;
    }
    let object = ObjectId::from_raw(iterator.as_handle());
    let key = engine.key("return");
    let Ok(hook) = engine.get(object, key) else {
        return;
    };
    if engine.is_callable(hook) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "closing drops what return() says, because the error that closed it outranks it"
        )]
        let _ = engine.call(hook, iterator, &[]);
    }
}

/// The same, for a close that is not covering for an earlier failure.
///
/// # Errors
/// Whatever `return` throws, and whatever it answers with if that is not an object.
fn close_iterator_loudly(engine: &mut Engine, iterator: Value) -> JsResult<()> {
    if !iterator.is_object() {
        return Ok(());
    }
    let object = ObjectId::from_raw(iterator.as_handle());
    let key = engine.key("return");
    let hook = engine.get(object, key)?;
    if !engine.is_callable(hook) {
        return Ok(());
    }
    let answer = engine.call(hook, iterator, &[])?;
    if !answer.is_object() {
        return engine.throw_type_error(Message::CalledOnNonObject, &["return"]);
    }
    Ok(())
}

/// The receiver of a helper method, insisting it is one.
///
/// Naming the method as `Iterator Helper.prototype.next`.
fn require_helper(engine: &mut Engine, this: Value) -> JsResult<ObjectId> {
    // `RequireInternalSlot`, what the object holds, not what it inherits from, a helper another
    // realm made is one, and `Object.create` of the prototype is not.
    if this.is_object() {
        let object = ObjectId::from_raw(this.as_handle());
        let key = engine.internal_slot_key("kind");
        if engine.ordinary_own_property(object, key).is_some() {
            return Ok(object);
        }
    }
    let method = format!(
        "Iterator Helper.prototype.{}",
        engine.name_of_function(engine.running_native)
    );
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[&method, &shown])
}

/// An `Iterator.prototype` method called on a non-object.
///
/// Naming the running method, as `Iterator.prototype.map called on non-object`.
fn called_on_non_object(engine: &mut Engine) -> Value {
    let method = format!(
        "Iterator.prototype.{}",
        engine.name_of_function(engine.running_native)
    );
    engine.new_type_error(Message::CalledOnNonObject, &[&method])
}

/// A method read off an object that is no function.
///
/// Naming the value, the key and the object.
fn property_not_function(
    engine: &mut Engine,
    found: Value,
    key: PropertyKey,
    object: ObjectId,
) -> Value {
    let (shown, name, holder) = (
        engine.describe(found),
        engine.describe_key(key),
        engine.describe(Value::object(object.raw())),
    );
    engine.new_type_error(Message::PropertyNotFunction, &[&shown, &name, &holder])
}

/// A `Symbol.toStringTag` that a subclass may replace, an accessor whose setter refuses quietly.
fn tolerant_accessor(engine: &mut Engine, target: ObjectId, which: WellKnown, text: &str) {
    let value = engine.string_value(text);
    let getter = engine.make_native("", 0, move |engine, _, _| engine.slot_of_running("tag"));
    engine.set_internal_slot(getter, "tag", value);
    let setter = engine.make_native("", 1, |engine, this, args| {
        let home = engine.slot_of_running("home")?;
        let key = engine.slot_of_running("key")?;
        let key = engine.to_property_key(key)?;
        super::set_ignoring_prototype(engine, this, home, key, Engine::arg(args, 0))
    });
    let key = PropertyKey::Symbol(engine.realm.symbol(which));
    engine.set_internal_slot(setter, "home", Value::object(target.raw()));
    let name = Value::symbol(engine.realm.symbol(which).raw());
    engine.set_internal_slot(setter, "key", name);
    let property = Property::accessor(
        Value::object(getter.raw()),
        Value::object(setter.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(target, key, property);
}

/// `forEach`.
const CONSUME_FOR_EACH: u8 = 0;
/// `some`.
const CONSUME_SOME: u8 = 1;
/// `every`.
const CONSUME_EVERY: u8 = 2;
/// `find`.
const CONSUME_FIND: u8 = 3;

/// The four that walk the pipeline and answer without building one.
fn consume<const WHICH: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    if !this.is_object() {
        return Err(called_on_non_object(engine));
    }
    let callback = Engine::arg(args, 0);
    if !engine.is_callable(callback) {
        close_iterator(engine, this);
        return Err(super::array::callback_not_callable(engine, callback));
    }
    // `next` is read once here too, before the walk, `IteratorStepValue` uses the record the method
    // opened with, not whatever the object says on each turn.
    let next = iterator_direct(engine, this)?;
    let mut index = 0usize;
    let callback = engine.prepare_callback(callback);
    let held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        let Some(value) = pull(engine, this, next, held)? else {
            break;
        };
        let answer = match engine.call_prepared_callback(
            &callback,
            Value::UNDEFINED,
            &[value, Value::from(index)],
        ) {
            Ok(answer) => answer,
            Err(error) => return Err(closing(engine, this, error)),
        };
        index += 1;
        // Stopping early is a normal completion, so a throwing `return` throws out, but a throwing
        // callback's close keeps the callback's error.
        match WHICH {
            CONSUME_SOME if engine.to_boolean(answer) => {
                engine.close_iterator(this)?;
                return Ok(Value::TRUE);
            }
            CONSUME_EVERY if !engine.to_boolean(answer) => {
                engine.close_iterator(this)?;
                return Ok(Value::FALSE);
            }
            CONSUME_FIND if engine.to_boolean(answer) => {
                // What a getter answered is held by nothing else while `return` runs.
                engine.replace_root(held, value);
                engine.close_iterator(this)?;
                return Ok(value);
            }
            _ => {}
        }
    }
    Ok(match WHICH {
        CONSUME_SOME => Value::FALSE,
        CONSUME_EVERY => Value::TRUE,
        _ => Value::UNDEFINED,
    })
}

/// `Iterator.prototype.includes`, `SameValueZero` past the first `skippedElements` values.
fn includes(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    if !this.is_object() {
        return Err(called_on_non_object(engine));
    }
    let (search, skipped) = (Engine::arg(args, 0), Engine::arg(args, 1));
    // The count is a Number taken as given, never converted, and integral or infinite. A bad one
    // closes the iterator before its `next` is read.
    let to_skip = if skipped.is_undefined() {
        0.0
    } else {
        let whole = skipped
            .to_number()
            .filter(|number| number.is_infinite() || number.trunc() == *number);
        let Some(number) = whole else {
            close_iterator(engine, this);
            return engine.throw_type_error(
                Message::ArgumentIsNotUndefinedOrInteger,
                &["The skippedElements"],
            );
        };
        number
    };
    // `-0` is not below `-0`, so it skips nothing, and `+∞` skips everything.
    if to_skip < 0.0 {
        close_iterator(engine, this);
        let shown = engine.describe(skipped);
        return engine.throw_range_error(Message::MustBePositive, &[&shown]);
    }
    if to_skip.is_finite() && to_skip > 9_007_199_254_740_991.0 {
        close_iterator(engine, this);
        return engine.throw_range_error(Message::InvalidIndex, &[]);
    }
    let next = iterator_direct(engine, this)?;
    let mut passed = 0.0;
    let held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        let Some(value) = pull(engine, this, next, held)? else {
            return Ok(Value::FALSE);
        };
        if passed < to_skip {
            passed += 1.0;
        } else if engine.same_value_zero(value, search) {
            // Found is a normal completion, so what `return` throws is thrown.
            engine.close_iterator(this)?;
            return Ok(Value::TRUE);
        }
    }
}

/// `Iterator.prototype.join`, `Array.prototype.join` over what the iterator yields.
fn join(engine: &mut Engine, this: Value, args: &[Value]) -> JsResult {
    use super::array::Separator;
    if !this.is_object() {
        return Err(called_on_non_object(engine));
    }
    // The separator is converted before `next` is read, and a conversion that throws closes the
    // iterator.
    let given = Engine::arg(args, 0);
    let separator = if given.is_undefined() {
        Separator::Comma
    } else {
        match engine.to_string_value(given) {
            Ok(text) => {
                engine.root(Value::string(text.raw()));
                Separator::Text(text)
            }
            Err(error) => return Err(closing(engine, this, error)),
        }
    };
    let between = match separator {
        Separator::Comma => 1,
        Separator::Text(text) => u64::from(engine.strings.len_of(text)),
    };
    let next = iterator_direct(engine, this)?;
    let mut pieces = Vec::new();
    let mut total = 0u64;
    let held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        let Some(value) = pull(engine, this, next, held)? else {
            break;
        };
        // `undefined` and `null` are empty, as in an array, and anything else is `ToString`ed,
        // which can throw, a symbol for one, closing the iterator.
        let piece = if value.is_nullish() {
            engine.strings.empty()
        } else {
            match engine.to_string_value(value) {
                Ok(text) => text,
                Err(error) => return Err(closing(engine, this, error)),
            }
        };
        total +=
            u64::from(engine.strings.len_of(piece)) + if pieces.is_empty() { 0 } else { between };
        // Refused as it grows rather than at the end, an endless iterator is one this never ends.
        if total > u64::from(crate::heap::string::MAX_LENGTH) {
            let error = engine.new_range_error(Message::InvalidStringLength, &[]);
            return Err(closing(engine, this, error));
        }
        if total * 2 > engine.memory_budget() as u64 {
            let error =
                engine.range_error("out of memory: the joined string is larger than the heap");
            return Err(closing(engine, this, error));
        }
        engine.push_rooted(&mut pieces, Value::string(piece.raw()));
    }
    let glue = separator.glue(&mut engine.strings);
    super::array::join_strings(engine, &pieces, glue)
}

/// Every remaining value of an iterator.
fn drain(engine: &mut Engine, this: Value) -> JsResult<Vec<Value>> {
    let next = iterator_direct(engine, this)?;
    let mut out = Vec::new();
    let held = engine.root(Value::UNDEFINED);
    loop {
        engine.count_step()?;
        engine.gathered(out.len())?;
        let Some(value) = pull(engine, this, next, held)? else {
            return Ok(out);
        };
        engine.push_rooted(&mut out, value);
    }
}
