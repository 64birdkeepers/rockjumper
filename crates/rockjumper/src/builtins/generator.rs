// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The three intrinsics a generator needs, and the two prototypes above them.
//!
//! `function* f() {}` produces an object whose prototype chain is
//! `f.prototype`, `%GeneratorPrototype%`, `%IteratorPrototype%`, `Object.prototype`, and whose
//! constructor's chain is `f`, `%GeneratorFunction.prototype%`, `Function.prototype`.

use crate::JsResult;
use crate::engine::Engine;
use crate::generator::{Flags, Resume};
use crate::heap::object::ObjectId;
use crate::heap::shape::Attributes;
use crate::ops::property::Property;
use crate::value::Value;

/// Builds the generator intrinsics.
pub(super) fn install(engine: &mut Engine) {
    // `%GeneratorPrototype%`, what a generator *object* inherits, and where `next` lives.
    let prototype = engine.new_object(engine.realm.iterator_prototype);
    engine.realm.generator_prototype = prototype;
    engine.to_string_tag(prototype, "Generator");

    let next = engine.method(prototype, "next", 1, |engine, this, args| {
        step(engine, this, Engine::arg(args, 0), Resume::Next)
    });
    engine.realm.generator_next = next;
    engine.method(prototype, "return", 1, |engine, this, args| {
        step(engine, this, Engine::arg(args, 0), Resume::Return)
    });
    engine.method(prototype, "throw", 1, |engine, this, args| {
        step(engine, this, Engine::arg(args, 0), Resume::Throw)
    });

    // `%GeneratorFunction.prototype%`, what a generator *function* inherits.
    let function_prototype = engine.new_object(engine.realm.function_prototype);
    engine.realm.generator_function_prototype = function_prototype;
    engine.to_string_tag(function_prototype, "GeneratorFunction");
    let key = engine.key("prototype");
    let property = Property::data(Value::object(prototype.raw()), Attributes::CONFIGURABLE);
    engine.define_known(function_prototype, key, property);
    let key = engine.key("constructor");
    let property = Property::data(
        Value::object(function_prototype.raw()),
        Attributes::CONFIGURABLE,
    );
    engine.define_known(prototype, key, property);

    // `GeneratorFunction` itself, which is not a global name, it is found only as
    // `Object.getPrototypeOf(function* () {}).constructor`.
    engine.realm.generator_function_constructor = super::function::hidden_constructor(
        engine,
        "GeneratorFunction",
        function_prototype,
        |engine, _, args| super::function::dynamic_function(engine, args, "function*"),
    );
}

/// One `next`, `return` or `throw`, and the `{value, done}` it reports.
fn step(engine: &mut Engine, this: Value, sent: Value, mode: Resume) -> JsResult {
    // `GeneratorValidate`, a generator's own, which an async generator is not.
    let object = if this.is_object() {
        ObjectId::from_raw(this.as_handle())
    } else {
        ObjectId::NONE
    };
    if engine
        .generator(object)
        .is_none_or(|(flags, _)| flags.has(Flags::ASYNC))
    {
        let method = match mode {
            Resume::Next => "[Generator].prototype.next",
            Resume::Return => "[Generator].prototype.return",
            Resume::Throw => "[Generator].prototype.throw",
        };
        let shown = engine.describe(this);
        return engine.throw_type_error(
            crate::message::Message::IncompatibleMethodReceiver,
            &[method, &shown],
        );
    }
    let (value, why) = engine.resume_generator(object, sent, mode)?;
    // A `yield*` hands back what the inner iterator answered, object and all.
    if why == crate::generator::Suspend::YieldResult {
        return Ok(value);
    }
    Ok(engine.iter_result(value, why == crate::generator::Suspend::Done))
}
