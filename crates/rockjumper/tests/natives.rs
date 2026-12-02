// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `%`-named functions a measuring host calls (`rockjumper::host::natives`).
//!
//! Switched on per process by `--allow-natives-syntax --runtime-call-stats` in the host's
//! `--js-flags` (`Config::with_js_flags`), so they are tried in a binary of their own where no
//! other test parses a `%`.

use rockjumper::host::Config;
use rockjumper::{Api, Engine};

/// Runs `source` and answers what it evaluated to, as text.
fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source) {
        Ok(value) => engine.to_rust_string(value).expect("a printable result"),
        Err(thrown) => {
            let text = engine
                .to_rust_string(thrown)
                .unwrap_or_else(|_| "something unprintable".into());
            panic!("`{source}` threw {text}");
        }
    }
}

#[test]
fn js_flags_give_every_realm_the_measuring_functions() {
    let (config, unapplied) =
        Config::default().with_js_flags("--allow-natives-syntax --runtime-call-stats");
    assert!(unapplied.is_empty(), "{unapplied:?}");
    let mut engine = Engine::with_config(config);
    let first = run(
        &mut engine,
        "function f(x) { return x + 1; } %GetAndResetRuntimeCallStats()",
    );
    assert!(first.starts_with("Runtime Function/C++ Builtin"), "{first}");
    assert!(
        first.lines().any(|line| line.starts_with("Parse ")),
        "{first}"
    );
    let again = run(&mut engine, "%GetAndResetRuntimeCallStats()");
    // The header, its rule, the closing rule and the total, rows only for what ran in between,
    // which is this program's own parse and compile.
    assert!(again.lines().count() <= 7, "{again}");
    let realm = engine.create_realm();
    let status = engine.in_realm(realm, |engine| {
        run(engine, "function g(x) { return x * 2; } for (let i = 0; i < 100000; i++) g(i); typeof %GetOptimizationStatus(g)")
    });
    assert_eq!(status, "number");
    assert_eq!(run(&mut engine, "typeof %IsBeingInterpreted()"), "boolean");
}

#[test]
fn get_undetectable_answers_an_object_typeof_calls_undefined() {
    let (config, unapplied) = Config::default().with_js_flags("--allow-natives-syntax");
    assert!(unapplied.is_empty(), "{unapplied:?}");
    let mut engine = Engine::with_config(config);
    let out = run(
        &mut engine,
        "const u = %GetUndetectable(), v = %GetUndetectable();
         [typeof u, u == null, u === undefined, !u, u === v, Object.keys(u).length].join()",
    );
    assert_eq!(out, "undefined,true,false,true,false,0");
}
