// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ShadowRealm`.
//!
//! A second set of intrinsics over the same heap, across which only primitives and wrapped
//! functions cross. The running realm is [`Engine::realm`] and the others wait in
//! [`Engine::realms`], so entering a shadow realm swaps the two and nothing else needs telling.

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::string::StringId;
use crate::heap::table::Internal;
use crate::message::Message;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let prototype = engine.new_object(engine.realm.object_prototype);
    let constructor = engine.make_constructor("ShadowRealm", 0, prototype, |engine, _, _| {
        engine.throw_requires_new()
    });
    // A realm made is the engine's to keep, and one of the few constructors with more to it than
    // an object (`crate::function::Effects`).
    engine.set_effects(constructor, crate::function::Effects::Any);
    engine.set_construct(constructor, |engine, this, _| {
        let object = engine.this_object(this, "ShadowRealm")?;
        // A whole second bootstrap, the running realm put aside while an empty one is filled, then
        // swapped back. The new realm is collectable, its object its one owner.
        let index = engine.create_collectable_realm();
        engine
            .realm_lives
            .mark_shadow(index as u32, engine.realm_index);
        let held = engine.alloc_internal(Internal::ShadowRealm(index as u32));
        engine.attach_internal(object, held);
        // Filled, it is held by its object alone.
        let running = engine.realm_index;
        engine.realm_lives.left_shadow(index as u32, running);
        Ok(Value::object(object.raw()))
    });
    engine.to_string_tag(prototype, "ShadowRealm");

    engine.method(prototype, "evaluate", 1, |engine, this, args| {
        let index = realm_of(engine, this, "ShadowRealm.prototype.evaluate")?;
        let source = Engine::arg(args, 0);
        if !source.is_string() {
            return engine.throw_type_error(Message::InvalidShadowRealmEvaluateSourceText, &[]);
        }
        // `HostEnsureCanCompileStrings`, asked first as `PerformShadowRealmEval` does, since this
        // is text becoming code exactly as an indirect `eval`, asked in the calling realm.
        if let Some(error) = engine.code_generation_refused() {
            return Err(error);
        }
        // As WTF-8, a lone surrogate in a string literal of the source kept as the parser reads it.
        let text = engine
            .strings
            .to_wtf8(StringId::from_raw(source.as_handle()));
        if let Some(error) =
            engine.code_generation_check_text(crate::host::script::CodeKind::Eval, &text, false)
        {
            return Err(error);
        }
        // Run as an `eval` is, code of no file whose frames say where it was asked for, by a
        // built-in calling into JavaScript (`at ShadowRealm.evaluate (<anonymous>)`).
        let mut compiled = false;
        let outcome = engine.waiting_on_callbacks(|engine| {
            engine.as_evalled(|engine| {
                // The text is compiled first, because a syntax error in it is *this* realm's
                // `SyntaxError` and not something the other realm threw.
                let parsed = crossing(engine, index, |engine, _| compile_in_realm(engine, &text));
                let code = match parsed {
                    Ok(code) => code,
                    Err(message) => {
                        return Err(engine.make_error(crate::realm::NativeError::Syntax, &message));
                    }
                };
                compiled = true;
                crossing(engine, index, |engine, _| engine.run_script(code))
            })
        });
        // Nothing the other realm throws comes out as itself, whatever it was, it is described and
        // thrown again as a `TypeError` of *this* realm.
        let value = match outcome {
            Ok(value) => value,
            Err(error) if !compiled => return Err(error),
            Err(error) => {
                return Err(super::error::shadow_realm_type_error(
                    engine,
                    error,
                    Message::CallShadowRealmEvaluateThrew,
                ));
            }
        };
        wrap(engine, value, index)
    });
    engine.method(prototype, "importValue", 2, |engine, this, args| {
        let index = realm_of(engine, this, "ShadowRealm.prototype.importValue")?;
        let specifier = Engine::arg(args, 0);
        let name = Engine::arg(args, 1);
        let specifier = engine.to_rust_string(specifier)?;
        if !name.is_string() {
            return engine.throw_type("the export name must be a string");
        }
        let promise = crate::builtins::new_promise_for_host(engine);
        let answer = Value::object(promise.raw());
        // Importing a module is a great deal of JavaScript, and the promise it will settle is in
        // a Rust local for all of it.
        engine.root(answer);
        engine.root(name);
        // `import(specifier)` as the realm itself would write it, with no referrer, its promise is
        // the shadow realm's, and what comes of it is wrapped into this one.
        let text = engine.string_value(&specifier);
        let inner = crossing(engine, index, |engine, _| {
            engine.import_without_referrer = true;
            let inner = engine.dynamic_import(
                crate::module::NO_MODULE,
                text,
                Value::UNDEFINED,
                rockjumper_syntax::ast::ImportPhase::Evaluation,
            );
            engine.import_without_referrer = false;
            inner
        });
        let on_ok = engine.make_native("", 1, |engine, _, args| {
            let outer = ObjectId::from_raw(engine.slot_of_running("promise")?.as_handle());
            let name = engine.slot_of_running("name")?;
            let specifier = engine.slot_of_running("specifier")?;
            let index = engine.slot_of_running("realm")?.to_number().unwrap_or(0.0) as usize;
            let namespace = Engine::arg(args, 0);
            // The export is read inside the realm, a getter-like binding that is still in its dead
            // zone is that realm's `ReferenceError`, which comes out as the import's `TypeError`.
            let read = crossing(engine, index, |engine, _| {
                let object = ObjectId::from_raw(namespace.as_handle());
                let key = engine.to_property_key(name)?;
                match engine.has_property(object, key) {
                    Ok(true) => engine.get(object, key).map(Some),
                    Ok(false) => Ok(None),
                    Err(error) => Err(error),
                }
            });
            let settled = match read {
                Ok(Some(value)) => wrap(engine, value, index),
                Ok(None) => {
                    let (specifier, name) = (
                        engine.to_rust_string(specifier)?,
                        engine.to_rust_string(name)?,
                    );
                    Err(engine.new_type_error(Message::UnresolvableExport, &[&specifier, &name]))
                }
                Err(error) => Err(super::error::shadow_realm_type_error(
                    engine,
                    error,
                    Message::ImportShadowRealmRejected,
                )),
            };
            match settled {
                Ok(value) => crate::builtins::resolve_host_promise(engine, outer, value),
                Err(error) => crate::builtins::reject_host_promise(engine, outer, error),
            }
            Ok(Value::UNDEFINED)
        });
        // Both are Rust locals until they are somewhere the collector looks, and making one
        // allocates.
        engine.root_object(on_ok);
        let on_err = engine.make_native("", 1, |engine, _, args| {
            let outer = ObjectId::from_raw(engine.slot_of_running("promise")?.as_handle());
            let error = super::error::shadow_realm_type_error(
                engine,
                Engine::arg(args, 0),
                Message::ImportShadowRealmRejected,
            );
            crate::builtins::reject_host_promise(engine, outer, error);
            Ok(Value::UNDEFINED)
        });
        engine.root_object(on_err);
        let specifier = engine.string_value(&specifier);
        engine.root(specifier);
        for helper in [on_ok, on_err] {
            engine.set_internal_slot(helper, "promise", answer);
            engine.set_internal_slot(helper, "name", name);
            engine.set_internal_slot(helper, "specifier", specifier);
            engine.set_internal_slot(helper, "realm", Value::from(index));
        }
        let (ok, err) = (Value::object(on_ok.raw()), Value::object(on_err.raw()));
        crate::builtins::host_then(engine, ObjectId::from_raw(inner.as_handle()), ok, err);
        Ok(answer)
    });

    engine.global_property("ShadowRealm", Value::object(constructor.raw()));
}

/// Parses and compiles a script in the realm that is running, describing what went wrong.
fn compile_in_realm(engine: &mut Engine, source: &[u8]) -> Result<crate::function::CodeId, String> {
    engine.arm_stack_floor();
    let lazy = engine.reads_lazily();
    let parsed = rockjumper_syntax::Parser::new(
        source,
        &mut engine.interner,
        rockjumper_syntax::SourceKind::Script,
    )
    .lazy(lazy)
    .parse();
    if let Some(error) = parsed.errors.reported() {
        return Err(error.message.clone());
    }
    crate::compile::compile_indirect_eval(
        engine,
        parsed.ast,
        source,
        false,
        crate::source::Held::Nothing,
    )
    .map_err(|error| error.message)
}

/// Which realm a `ShadowRealm` object stands for.
///
/// Anything else is refused as an incompatible receiver, naming `method`.
fn realm_of(engine: &mut Engine, this: Value, method: &str) -> JsResult<usize> {
    if this.is_object()
        && let ObjectData::Internal(index) = *engine
            .objects
            .get(ObjectId::from_raw(this.as_handle()))
            .data()
        && let Some(Internal::ShadowRealm(realm)) = engine.internals.get(index as usize)
    {
        return Ok(*realm as usize);
    }
    let shown = engine.describe(this);
    engine.throw_type_error(Message::IncompatibleMethodReceiver, &[method, &shown])
}

/// Runs `body` in realm `index` and comes back, handing it the realm left behind.
///
/// A `ShadowRealm`'s realm once left is held only by what reaches it
/// ([`RealmLives::left_shadow`]).
///
/// [`RealmLives::left_shadow`]: crate::host::realm::RealmLives::left_shadow
fn crossing<R>(engine: &mut Engine, index: usize, body: impl FnOnce(&mut Engine, u32) -> R) -> R {
    let held = engine.enter_realm(index as u32);
    let out = body(engine, held);
    engine.enter_realm(held);
    engine.realm_lives.left_shadow(index as u32, held);
    out
}

/// `GetWrappedValue`, what may cross the boundary, and in what form.
///
/// A primitive is itself, a function becomes a forwarding function of this realm, and nothing else
/// crosses.
fn wrap(engine: &mut Engine, value: Value, from: usize) -> JsResult {
    if !value.is_object() {
        return Ok(value);
    }
    // Refused, as a call of something that is no function.
    if !engine.is_callable(value) {
        let shown = engine.describe(value);
        return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
    }
    let wrapper = engine.make_native("", 0, |engine, this, args| {
        let target = engine.slot_of_running("wrapped target")?;
        let held = engine.slot_of_running("realm")?;
        let index = held.to_number().unwrap_or(0.0) as usize;
        // `GetFunctionRealm(target)` comes first, and a revoked proxy on the way is its
        // `TypeError`, saying that `apply` was refused.
        engine.function_realm_or_throw(ObjectId::from_raw(target.as_handle()), "apply")?;
        // The arguments are wrapped from the caller's side into the target's, refused before
        // entering, and the receiver crosses as an argument does (`OrdinaryWrappedFunctionCall`).
        if let Some(&refused) = args
            .iter()
            .chain(std::iter::once(&this))
            .find(|&&argument| argument.is_object() && !engine.is_callable(argument))
        {
            let shown = engine.describe(refused);
            return engine.throw_type_error(Message::CalledNonCallable, &[&shown]);
        }
        let (called, trouble) = crossing(engine, index, |engine, held| {
            let mut wrapped = Vec::with_capacity(args.len());
            let mut trouble = None;
            for &argument in args {
                match wrap(engine, argument, held as usize) {
                    Ok(value) => wrapped.push(value),
                    Err(error) => {
                        trouble = Some(error);
                        break;
                    }
                }
            }
            let receiver = if trouble.is_some() {
                Value::UNDEFINED
            } else {
                match wrap(engine, this, held as usize) {
                    Ok(value) => value,
                    Err(error) => {
                        trouble = Some(error);
                        Value::UNDEFINED
                    }
                }
            };
            let called = if trouble.is_some() {
                Err(Value::UNDEFINED)
            } else {
                engine.call(target, receiver, &wrapped)
            };
            (called, trouble)
        });
        // An argument that could not cross is refused as it was, in this realm.
        if let Some(error) = trouble {
            return Err(error);
        }
        let value = match called {
            Ok(value) => value,
            Err(error) => {
                return Err(super::error::shadow_realm_type_error(
                    engine,
                    error,
                    Message::CallWrappedFunctionThrew,
                ));
            }
        };
        wrap(engine, value, index)
    });
    engine.set_internal_slot(wrapper, "wrapped target", value);
    engine.set_internal_slot(wrapper, "realm", Value::from(from));
    // Reading the target's `length` and `name` can be a getter or a proxy trap, and the wrapper
    // being built is held by nothing else while they run.
    engine.root_object(wrapper);
    // `length` and `name` are copied across (`CopyNameAndLength`), and a target that refuses to say
    // is the `TypeError` of `WrappedFunctionCreate`, which says what the refusal was.
    let target = ObjectId::from_raw(value.as_handle());
    let length_key = engine.length_key();
    // `HasOwnProperty` first, and then the read, a proxy gets asked both ways round, and either
    // refusal is a `TypeError` here rather than whatever the trap threw.
    let copied = copy_name_and_length(engine, wrapper, target, length_key);
    if let Err(error) = copied {
        let shown = engine.describe(error);
        return engine.throw_type_error(Message::CannotWrap, &[&shown]);
    }
    Ok(Value::object(wrapper.raw()))
}

/// `CopyNameAndLength(wrapper, target)`, what the wrapper says of itself is what the target says.
fn copy_name_and_length(
    engine: &mut Engine,
    wrapper: ObjectId,
    target: ObjectId,
    length_key: crate::heap::object::PropertyKey,
) -> JsResult<()> {
    let length = if engine.get_own_property(target, length_key)?.is_some() {
        let length = engine.get(target, length_key)?;
        if length.is_number() {
            length.as_number().trunc().max(0.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let attributes = crate::heap::shape::Attributes::CONFIGURABLE;
    let property = crate::ops::property::Property::data(Value::number(length), attributes);
    engine.define_own_property(wrapper, length_key, property)?;
    let name_key = engine.key("name");
    let name = engine.get(target, name_key)?;
    let name = if name.is_string() {
        name
    } else {
        engine.string_value("")
    };
    engine.root(name);
    let property = crate::ops::property::Property::data(name, attributes);
    engine.define_own_property(wrapper, name_key, property)?;
    Ok(())
}

/// `ShadowRealm` imports.
impl Engine {
    /// Whether the import being resolved was written by no script.
    ///
    /// As `ShadowRealm`'s `importValue` asks for a module with no referrer.
    #[must_use]
    pub fn imports_without_referrer(&self) -> bool {
        self.import_without_referrer
    }
}
