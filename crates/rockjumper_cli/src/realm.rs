// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's `Realm` object, realms by number, the first being the shell's own.
//!
//! Each realm but the shell's has a global proxy, which `Realm.navigate` points at a new realm and
//! `Realm.detachGlobal` detaches. A realm trusts only its own security token unless it was made
//! to allow access across realms.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rockjumper::host::{Exotic, GlobalProxyKind, HostClass, HostExotic, Persistent, RealmHandle};
use rockjumper::{Api, Descriptor, Engine, JsResult, ObjectId, Property, PropertyKey, Value};

/// One of the shell's realms.
struct Slot {
    /// The engine's realm.
    realm: usize,
    /// Its global proxy, kept across navigation. `None` for the shell's own realm.
    proxy: Option<Persistent>,
    /// Keeps the realm alive until `Realm.dispose`. `None` for the shell's own realm.
    handle: Option<RealmHandle>,
}

thread_local! {
    /// The realms by number, `None` once disposed. One list per thread, as each worker is a shell.
    static REALMS: RefCell<Vec<Option<Slot>>> = const { RefCell::new(Vec::new()) };
    /// The last security token handed out.
    static LAST_TOKEN: Cell<u64> = const { Cell::new(0) };
    /// The class of the global proxies, registered with the first realm.
    static PROXY_CLASS: Cell<Option<HostClass>> = const { Cell::new(None) };
    /// The realm `Realm.switch` selected, kept alive while selected.
    static SWITCHED: Cell<Option<usize>> = const { Cell::new(None) };
    /// The realms running a `Realm.eval`, innermost last.
    static EVALUATING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// `Realm.shared`, a value every realm can read and write.
    static SHARED: RefCell<Option<Persistent>> = const { RefCell::new(None) };
}

/// Forgets the realms of the thread's previous engine, as a new engine starts on the same thread.
pub(crate) fn reset() {
    REALMS.with(|realms| realms.borrow_mut().clear());
    LAST_TOKEN.set(0);
    PROXY_CLASS.set(None);
    SWITCHED.set(None);
    EVALUATING.with(|evaluating| evaluating.borrow_mut().clear());
    SHARED.with(|shared| shared.borrow_mut().take());
}

/// The realm number an argument names, or the error to throw.
fn index_at(engine: &mut Engine, at: Value) -> Result<usize, Value> {
    if !at.is_number() {
        return Err(engine.plain_error("Invalid argument"));
    }
    let index = engine.to_number(at)?;
    let held = (index >= 0.0 && index.fract() == 0.0)
        && REALMS.with(|realms| {
            realms
                .borrow()
                .get(index as usize)
                .is_some_and(Option::is_some)
        });
    if held {
        Ok(index as usize)
    } else {
        Err(engine.plain_error("Invalid realm index"))
    }
}

/// The engine's realm for a number [`index_at`] checked.
fn realm_of(index: usize) -> usize {
    REALMS.with(|realms| realms.borrow()[index].as_ref().map_or(0, |slot| slot.realm))
}

/// The global proxy of realm `index`, if it has one.
fn proxy_of(index: usize) -> Option<ObjectId> {
    REALMS.with(|realms| {
        realms.borrow()[index]
            .as_ref()
            .and_then(|slot| slot.proxy.as_ref()?.get().as_object())
    })
}

/// The number of the engine's realm `realm`, if it has one.
fn number_of(realm: usize) -> Option<usize> {
    REALMS.with(|realms| {
        realms
            .borrow()
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|slot| slot.realm == realm))
    })
}

/// Refuses to navigate, detach or dispose a protected realm.
///
/// That is the shell's own, the running one, the selected one, or one running a `Realm.eval`.
fn unrestricted(engine: &mut Engine, index: usize) -> Result<(), Value> {
    let restricted = index == 0
        || number_of(engine.current_realm()) == Some(index)
        || SWITCHED.get() == Some(index)
        || EVALUATING.with(|stack| stack.borrow().contains(&index));
    if restricted {
        Err(engine.plain_error("Invalid realm index"))
    } else {
        Ok(())
    }
}

/// The security token of the engine's realm `realm`, assigned on first use.
fn token_of(engine: &mut Engine, realm: usize) -> u64 {
    if let Some(token) = engine.security_token(realm) {
        return token;
    }
    let token = LAST_TOKEN.get() + 1;
    LAST_TOKEN.set(token);
    engine.set_security_token(realm, token);
    token
}

/// The access check of a global proxy, refusing code with another security token.
struct AccessCheck;

impl AccessCheck {
    /// Whether the running realm may touch `proxy`.
    fn allowed(engine: &Engine, proxy: ObjectId) -> bool {
        let owner = REALMS.with(|realms| {
            realms
                .borrow()
                .iter()
                .flatten()
                .find(|slot| {
                    slot.proxy
                        .as_ref()
                        .is_some_and(|held| held.get() == Value::from_object(proxy))
                })
                .map(|slot| slot.realm)
        });
        owner.is_some_and(|realm| engine.same_origin(realm, engine.current_realm()))
    }

    /// Throws `no access` unless the running realm may touch `proxy`.
    fn check(engine: &mut Engine, proxy: ObjectId) -> JsResult<()> {
        if Self::allowed(engine, proxy) {
            Ok(())
        } else {
            engine.throw_type("no access")
        }
    }
}

impl HostExotic for AccessCheck {
    // A refused proxy has no well-known symbol properties instead of throwing, so
    // `Object.prototype.toString` works on it.
    fn get_own_property(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        if !Self::allowed(engine, object) && engine.is_well_known_symbol(key) {
            return Ok(Exotic::Answer(None));
        }
        Self::check(engine, object).map(|()| Exotic::Ordinary)
    }

    fn define_own_property(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        _: PropertyKey,
        _: &Descriptor,
    ) -> JsResult<Exotic<bool>> {
        Self::check(engine, object).map(|()| Exotic::Ordinary)
    }

    fn set(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        _: PropertyKey,
        _: Value,
        _: Value,
    ) -> JsResult<Exotic<bool>> {
        Self::check(engine, object).map(|()| Exotic::Ordinary)
    }

    fn delete(
        &self,
        engine: &mut Engine,
        object: ObjectId,
        _: PropertyKey,
    ) -> JsResult<Exotic<bool>> {
        Self::check(engine, object).map(|()| Exotic::Ordinary)
    }

    fn own_keys(&self, engine: &mut Engine, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        Self::check(engine, object).map(|()| Vec::new())
    }

    // A refused caller sees no prototype, so `instanceof` is `false` instead of an error.
    fn get_prototype_of(
        &self,
        engine: &mut Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<ObjectId>> {
        Ok(if Self::allowed(engine, object) {
            Exotic::Ordinary
        } else {
            Exotic::Answer(ObjectId::NONE)
        })
    }

    fn check_private_access(&self, engine: &mut Engine, object: ObjectId) -> JsResult<()> {
        Self::check(engine, object)
    }
}

/// The class of the global proxies.
fn proxy_class(engine: &mut Engine) -> HostClass {
    if let Some(class) = PROXY_CLASS.get() {
        return class;
    }
    let class =
        engine.register_global_proxy_class(Some(Rc::new(AccessCheck)), GlobalProxyKind::Plain);
    PROXY_CLASS.set(Some(class));
    class
}

/// A new realm behind a global proxy, with `token`'s origin or its own.
///
/// It has the shell's globals. `proxy` is the existing one on navigation, `None` for a new one.
fn make_realm(
    engine: &mut Engine,
    token: Option<u64>,
    proxy: Option<ObjectId>,
) -> JsResult<(RealmHandle, ObjectId)> {
    let class = proxy_class(engine);
    let handle = engine.create_realm_handle();
    let made = handle.index();
    let proxy = match proxy {
        Some(proxy) => engine
            .retarget_global_proxy(proxy, class, made)
            .map(|()| proxy),
        None => engine.make_global_proxy(class, made),
    };
    let Ok(proxy) = proxy else {
        return Err(engine.plain_error("Invalid argument"));
    };
    // Before anything runs, since compiled code takes the global `this` as a constant.
    engine.set_global_this(made, proxy);
    if let Some(token) = token {
        engine.set_security_token(made, token);
    }
    engine.in_realm(made, crate::host::install);
    Ok((handle, proxy))
}

/// `Realm.create` and `Realm.createAllowCrossRealmAccess`, with their own or the caller's origin.
fn create(engine: &mut Engine, token: Option<u64>) -> JsResult<Value> {
    // Harnesses dispose a realm while still holding what it made, so disposed realms are settled
    // here, or when the script ends.
    engine.settle_disposed_realms();
    let (handle, proxy) = make_realm(engine, token, None)?;
    let proxy = engine.persist(Value::from_object(proxy));
    let at = REALMS.with(|realms| {
        let mut realms = realms.borrow_mut();
        realms.push(Some(Slot {
            realm: handle.index(),
            proxy: Some(proxy),
            handle: Some(handle),
        }));
        realms.len() - 1
    });
    Ok(Value::number(at as f64))
}

/// `Realm.navigate` and `Realm.navigateSameOrigin`, a new realm behind realm `at`'s proxy.
///
/// The old realm is disposed, or detached for the same origin.
fn navigate(engine: &mut Engine, at: Value, same_origin: bool) -> JsResult<Value> {
    let index = index_at(engine, at)?;
    unrestricted(engine, index)?;
    let old = realm_of(index);
    let Some(proxy) = proxy_of(index) else {
        return Err(engine.plain_error("Invalid realm index"));
    };
    let token = same_origin.then(|| token_of(engine, old));
    let (handle, _) = make_realm(engine, token, Some(proxy))?;
    if !same_origin {
        engine.realm_disposed(old);
    }
    // The old realm lives while anything reaches it, like a document navigated away from.
    REALMS.with(|realms| {
        if let Some(slot) = realms.borrow_mut()[index].as_mut() {
            slot.realm = handle.index();
            slot.handle = Some(handle);
        }
    });
    // The number stays the same, as in d8.
    Ok(Value::number(index as f64))
}

/// Detaches realm `index`'s proxy, if it has one.
fn detach(engine: &mut Engine, index: usize) {
    if let Some(proxy) = proxy_of(index) {
        let class = proxy_class(engine);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a realm whose proxy is already detached has nothing left to detach"
        )]
        let _ = engine.detach_global_proxy(proxy, class);
    }
}

/// The first argument, or `undefined`.
fn first(args: &[Value]) -> Value {
    args.first().copied().unwrap_or(Value::UNDEFINED)
}

/// Installs `Realm` in the running realm.
pub(crate) fn install(engine: &mut Engine) {
    REALMS.with(|realms| {
        let mut realms = realms.borrow_mut();
        if realms.is_empty() {
            realms.push(Some(Slot {
                realm: engine.current_realm(),
                proxy: None,
                handle: None,
            }));
        }
    });
    let realm = engine.new_ordinary_object();
    engine.method(realm, "current", 0, |engine, _, _| {
        Ok(number_of(engine.current_realm())
            .map_or(Value::UNDEFINED, |at| Value::number(at as f64)))
    });
    engine.method(realm, "global", 1, |engine, _, args| {
        let index = index_at(engine, first(args))?;
        Ok(engine.in_realm(realm_of(index), |engine| engine.global_this()))
    });
    engine.method(realm, "create", 0, |engine, _, _| create(engine, None));
    engine.method(realm, "createAllowCrossRealmAccess", 0, |engine, _, _| {
        let token = token_of(engine, engine.current_realm());
        create(engine, Some(token))
    });
    engine.method(realm, "navigate", 1, |engine, _, args| {
        navigate(engine, first(args), false)
    });
    engine.method(realm, "navigateSameOrigin", 1, |engine, _, args| {
        navigate(engine, first(args), true)
    });
    engine.method(realm, "detachGlobal", 1, |engine, _, args| {
        let index = index_at(engine, first(args))?;
        unrestricted(engine, index)?;
        detach(engine, index);
        Ok(Value::UNDEFINED)
    });
    // Detaches the proxy, drops the callbacks its registries owe, and frees the number.
    engine.method(realm, "dispose", 1, |engine, _, args| {
        let index = index_at(engine, first(args))?;
        unrestricted(engine, index)?;
        detach(engine, index);
        engine.realm_disposed(realm_of(index));
        REALMS.with(|realms| realms.borrow_mut()[index] = None);
        Ok(Value::UNDEFINED)
    });
    // `Realm.switch(i)` selects the realm for the next interactive input.
    engine.method(realm, "switch", 1, |engine, _, args| {
        let index = index_at(engine, first(args))?;
        SWITCHED.set(Some(index));
        Ok(Value::UNDEFINED)
    });
    // `Realm.eval(i, source, options)` runs a script in realm `i`. A function's source is used, and
    // options are read first, since reading them may dispose the realm.
    engine.method(realm, "eval", 2, |engine, _, args| {
        index_at(engine, first(args))?;
        let source = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        if let Some(&options) = args.get(2)
            && options.is_object()
        {
            let key = engine.key("type");
            engine.get_on_value(options, key)?;
        }
        let index = index_at(engine, first(args))?;
        let text = if engine.is_callable(source) {
            format!("({})()", engine.to_rust_string(source)?)
        } else if source.is_string() {
            engine.to_rust_string(source)?
        } else {
            return Err(engine.plain_error("Invalid argument"));
        };
        // Named after the file `read` returned, else anonymous, not after the last `load`.
        let before = engine.source_name().to_owned();
        engine.set_source_name(
            &crate::host::name_of_text(&text).unwrap_or_else(|| String::from("<anonymous>")),
        );
        EVALUATING.with(|stack| stack.borrow_mut().push(index));
        let answer = engine.in_realm(realm_of(index), |engine| engine.eval(&text));
        EVALUATING.with(|stack| stack.borrow_mut().pop());
        engine.set_source_name(&before);
        answer
    });
    // `Realm.owner(object)`, the realm that made it, whose global or global `this` it is, or whose
    // `Object.prototype` ends its chain.
    engine.method(realm, "owner", 1, |engine, _, args| {
        let object = first(args);
        if !object.is_object() {
            return Err(engine.plain_error("Invalid argument"));
        }
        let mut root = object.as_object().expect("an object");
        for _ in 0..1024 {
            match Api::get_prototype_of(engine, root) {
                Ok(above) if !above.is_none() => root = above,
                _ => break,
            }
        }
        let realms: Vec<(usize, usize)> = REALMS.with(|realms| {
            realms
                .borrow()
                .iter()
                .enumerate()
                .filter_map(|(at, slot)| slot.as_ref().map(|slot| (at, slot.realm)))
                .collect()
        });
        // A detached proxy belongs to no realm.
        let class = proxy_class(engine);
        let detached = object.as_object().is_some_and(|proxy| {
            REALMS.with(|realms| {
                realms
                    .borrow()
                    .iter()
                    .flatten()
                    .any(|slot| slot.proxy.as_ref().is_some_and(|held| held.get() == object))
            }) && engine.global_proxy_target(proxy, class).is_none()
        });
        if detached {
            return Ok(Value::UNDEFINED);
        }
        for (at, realm) in realms {
            let (global, this, base) = engine.in_realm(realm, |engine| {
                (
                    engine.global_object(),
                    engine.global_this(),
                    engine.object_prototype(),
                )
            });
            if Value::from_object(global) == object || this == object || base == root {
                return Ok(Value::number(at as f64));
            }
        }
        Ok(Value::UNDEFINED)
    });
    let shared = engine.make_host_function("get shared", 0, |_, _, _| {
        Ok(SHARED.with(|held| {
            held.borrow()
                .as_ref()
                .map_or(Value::UNDEFINED, Persistent::get)
        }))
    });
    let share = engine.make_host_function("set shared", 1, |engine, _, args| {
        let value = engine.persist(first(args));
        SHARED.with(|held| *held.borrow_mut() = Some(value));
        Ok(Value::UNDEFINED)
    });
    let key = engine.key("shared");
    let accessor = Property::accessor(
        Value::from_object(shared),
        Value::from_object(share),
        rockjumper::Attributes::CONFIGURABLE,
    );
    let defined = engine.define_own_property(realm, key, accessor);
    debug_assert!(
        matches!(defined, Ok(true)),
        "the shell's own object takes every property"
    );
    let global = engine.global_object();
    let key = engine.key("Realm");
    engine.define_builtin(global, key, Value::from_object(realm));
}

#[cfg(test)]
mod tests {
    use rockjumper::Engine;

    #[test]
    fn navigating_a_realm_answers_its_number_as_d8_does() {
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        let answer = engine
            .eval_to_string(
                "const a = Realm.create(), b = Realm.createAllowCrossRealmAccess();\n\
                 [Realm.navigate(a) === a, Realm.navigateSameOrigin(b) === b, Realm.eval(a, '1 + 1')].join()",
            )
            .expect("it runs");
        assert_eq!(answer, "'true,true,2'");
    }

    #[test]
    fn a_text_realm_eval_runs_is_named_after_the_file_it_was_read_from() {
        let dir = std::env::temp_dir().join(format!("rj-realm-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        let path = dir.join("thrower.js");
        std::fs::write(&path, "function thrower() { throw new Error('x'); }\n").expect("the file");
        let mut engine = Engine::new();
        crate::host::install(&mut engine);
        engine.set_source_name("other.js");
        let source = format!(
            "var r = Realm.create(); Realm.eval(r, read({:?})); var read_stack = Realm.eval(r, 'try {{ thrower() }} catch (e) {{ e.stack }}'); \
             Realm.eval(r, 'function plain() {{ throw new Error(1) }}'); read_stack + '|' + Realm.eval(r, 'try {{ plain() }} catch (e) {{ e.stack }}')",
            path.display().to_string()
        );
        let stacks = engine.eval_to_string(&source).expect("the stacks");
        let (read_stack, plain_stack) = stacks.split_once('|').expect("two stacks");
        assert!(
            read_stack.contains("thrower.js:1"),
            "named after its file: {read_stack}"
        );
        assert!(
            !plain_stack.contains("other.js"),
            "not after the last name: {plain_stack}"
        );
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a directory left behind only takes space"
        )]
        let _ = std::fs::remove_dir_all(&dir);
    }
}
