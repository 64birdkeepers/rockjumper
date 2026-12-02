// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Natives syntax switched on while an engine runs, as node's `v8.setFlagsFromString` does.
//!
//! A binary of its own, so the process-wide switch is off when its engine is made.

use rockjumper::{Api, Engine};

/// Runs `source` and answers what it evaluated to, or what it threw, as text.
fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source) {
        Ok(value) => engine.to_rust_string(value).expect("a printable result"),
        Err(thrown) => format!("!! {}", engine.to_rust_string(thrown).expect("printable")),
    }
}

#[test]
fn switching_natives_on_at_run_time_gives_every_live_realm_the_percent_functions() {
    let mut engine = Engine::new();
    let other = engine.create_realm_handle();
    let ask = "typeof globalThis['%GetUndetectable']";
    assert_eq!(run(&mut engine, ask), "undefined");
    engine.switch_natives(true);
    assert_eq!(run(&mut engine, "typeof %GetUndetectable()"), "undefined");
    assert_eq!(run(&mut engine, ask), "function");
    assert_eq!(
        engine.in_realm(other.index(), |engine| run(engine, ask)),
        "function"
    );
    // Switched on again, the functions a realm has stay the ones it had.
    run(
        &mut engine,
        "globalThis.kept = globalThis['%GetUndetectable']",
    );
    engine.switch_natives(true);
    assert_eq!(
        run(&mut engine, "kept === globalThis['%GetUndetectable']"),
        "true"
    );
    // Switched off, `%` no longer parses, the functions left as V8 leaves its runtime.
    engine.switch_natives(false);
    assert!(run(&mut engine, "%GetUndetectable()").starts_with("!! SyntaxError"));
}
