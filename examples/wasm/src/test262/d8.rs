// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The part of d8's shell that test262.fyi's runtime uses, as `rockjumper_cli` has it.

use std::cell::RefCell;

use rockjumper::{Api, Engine, JsResult, Value};

thread_local! {
    static REALMS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The security token every realm shares, so each reaches into the others.
const ONE_ORIGIN: u64 = 1;

pub(crate) fn install(engine: &mut Engine) {
    let realm = engine.current_realm();
    REALMS.with(|realms| *realms.borrow_mut() = vec![realm]);
    install_in_realm(engine);
}

fn install_in_realm(engine: &mut Engine) {
    let realm = engine.current_realm();
    engine.set_security_token(realm, ONE_ORIGIN);
    install_template(engine);
    install_output(engine);
    install_timers(engine);
    install_performance(engine);
    install_realm(engine);
    install_natives(engine);
    install_worker(engine);
}

/// d8's template object between the global and `Object.prototype`, and `onerror`.
fn install_template(engine: &mut Engine) {
    let global = engine.global_object();
    let template = engine.new_ordinary_object();
    let done = engine.set_prototype_of(global, template);
    debug_assert!(
        matches!(done, Ok(true)),
        "a fresh global takes its template"
    );
    let key = engine.key("onerror");
    let done = engine.set(global, key, Value::NULL);
    debug_assert!(done.is_ok(), "a fresh global takes the property");
}

fn install_output(engine: &mut Engine) {
    engine.host_function("print", 1, |engine, _, args| {
        let mut line = String::new();
        for (at, &value) in args.iter().enumerate() {
            if at > 0 {
                line.push(' ');
            }
            // What came before a throw stays printed.
            match described(engine, value) {
                Ok(text) => line.push_str(&text),
                Err(error) => {
                    super::write(&line);
                    return Err(error);
                }
            }
        }
        line.push('\n');
        super::write(&line);
        Ok(Value::UNDEFINED)
    });
    // `--expose-gc`.
    engine.host_function("gc", 0, |engine, _, _| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
}

/// `ToString`, but describing a symbol.
fn described(engine: &mut Engine, value: Value) -> JsResult<String> {
    if let Some(symbol) = value.as_symbol() {
        return Ok(match engine.symbol_description(symbol) {
            Some(text) => format!("Symbol({text})"),
            None => "Symbol()".to_string(),
        });
    }
    engine.to_rust_string(value)
}

/// d8's timers, each due at once in the order set, whatever its delay.
fn install_timers(engine: &mut Engine) {
    engine.host_function("setTimeout", 2, |engine, _, args| {
        let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
        let rest = args.get(2..).unwrap_or(&[]).to_vec();
        let id = engine.set_timer(0.0, callback, rest);
        Ok(Value::number(id as f64))
    });
    engine.host_function("clearTimeout", 1, |engine, _, args| {
        let id = engine.to_number(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        engine.clear_timer(id as u64);
        Ok(Value::UNDEFINED)
    });
}

/// `performance.now()`, which tests of timed waits read.
fn install_performance(engine: &mut Engine) {
    let object = engine.new_ordinary_object();
    engine.method(object, "now", 0, |_, _, _| {
        Ok(Value::number(crate::abi::monotonic()))
    });
    let global = engine.global_object();
    let key = engine.key("performance");
    engine.define_builtin(global, key, Value::from_object(object));
}

fn realm_argument(engine: &mut Engine, args: &[Value]) -> JsResult<usize> {
    let at = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !at.is_number() {
        return Err(engine.plain_error("Invalid argument"));
    }
    let number = engine.to_number(at)?;
    let realm = REALMS.with(|realms| {
        (number >= 0.0 && number.fract() == 0.0)
            .then(|| realms.borrow().get(number as usize).copied())
            .flatten()
    });
    realm.ok_or_else(|| engine.plain_error("Invalid realm index"))
}

/// `Realm`, as far as the runtime's `createRealm` and `evalScript` use it.
fn install_realm(engine: &mut Engine) {
    let object = engine.new_ordinary_object();
    engine.method(object, "current", 0, |engine, _, _| {
        let realm = engine.current_realm();
        let number = REALMS.with(|realms| realms.borrow().iter().position(|&held| held == realm));
        Ok(number.map_or(Value::UNDEFINED, |number| Value::number(number as f64)))
    });
    engine.method(object, "createAllowCrossRealmAccess", 0, |engine, _, _| {
        let realm = engine.create_realm();
        engine.in_realm(realm, install_in_realm);
        let number = REALMS.with(|realms| {
            let mut realms = realms.borrow_mut();
            realms.push(realm);
            realms.len() - 1
        });
        Ok(Value::number(number as f64))
    });
    engine.method(object, "global", 1, |engine, _, args| {
        let realm = realm_argument(engine, args)?;
        Ok(Value::from_object(engine.global_object_of(realm)))
    });
    engine.method(object, "eval", 2, |engine, _, args| {
        let realm = realm_argument(engine, args)?;
        let source = engine.to_rust_string(args.get(1).copied().unwrap_or(Value::UNDEFINED))?;
        engine.in_realm(realm, |engine| engine.eval(&source))
    });
    let global = engine.global_object();
    let key = engine.key("Realm");
    engine.define_builtin(global, key, Value::from_object(object));
}

/// The natives the runtime calls, with `--allow-natives-syntax`.
fn install_natives(engine: &mut Engine) {
    engine.host_function("%GetUndetectable", 0, |engine, _, _| {
        let undetectable = engine.make_host_function("undetectable", 0, |_, _, _| Ok(Value::NULL));
        engine.mark_html_dda(undetectable);
        Ok(Value::from_object(undetectable))
    });
    engine.host_function("%GetAbstractModuleSource", 0, |engine, _, _| {
        Ok(engine.abstract_module_source())
    });
    engine.host_function("%DefineModuleSource", 1, |engine, _, args| {
        let specifier = engine.to_rust_string(args.first().copied().unwrap_or(Value::UNDEFINED))?;
        let source = engine.new_module_source("HostModuleSource");
        engine.define_module_source(&specifier, source);
        Ok(Value::UNDEFINED)
    });
}

/// `Worker`, for the runtime's `detachArrayBuffer`, which transfers to an empty one.
fn install_worker(engine: &mut Engine) {
    let prototype = engine.new_ordinary_object();
    engine.method(prototype, "postMessage", 2, |engine, _, args| {
        let transfer = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        if transfer.is_object() {
            for buffer in engine.iterate_to_vec(transfer)? {
                engine.detach_array_buffer(buffer, Value::UNDEFINED)?;
            }
        }
        Ok(Value::UNDEFINED)
    });
    engine.method(prototype, "terminate", 0, |_, _, _| Ok(Value::UNDEFINED));
    engine.method(prototype, "getMessage", 0, |_, _, _| Ok(Value::UNDEFINED));
    let worker = engine.make_host_constructor("Worker", 2, prototype, move |engine, _, args| {
        let source = args.first().copied().unwrap_or(Value::UNDEFINED);
        if engine.new_target().is_undefined() {
            return Err(engine.plain_error("Worker must be constructed with new"));
        }
        if !engine.to_rust_string(source)?.is_empty() {
            return Err(engine.plain_error(
                "a Worker with a script is an agent, a thread sharing memory, \
                 which a page opened from a file cannot have",
            ));
        }
        let made = engine.prototype_for_new_target(prototype)?;
        Ok(Value::from_object(engine.new_object(made)))
    });
    let global = engine.global_object();
    let key = engine.key("Worker");
    engine.define_builtin(global, key, Value::from_object(worker));
}
