// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly in the interpreter only (`ROCKJUMPER_WASM_CODES` naming no body).
//!
//! What the interpreter writes into an old global or table survives the next minor collection
//! (`data/wasm-young.js`). A binary of its own, since the switch is read once per process.
#![expect(
    unsafe_code,
    reason = "the switches are set before any engine of this binary reads the environment"
)]

use rockjumper::{Api, Attributes, Engine, Property, Value};

/// `data/wasm-young.wat`.
const YOUNG: &[u8] = include_bytes!("data/wasm-young.wasm");

/// Whether this is the child running the test under `ROCKJUMPER_GC_VERIFY_HEAP`.
///
/// So a cell a minor collection left unmarked panics there. The parent asserts the child passed.
fn in_verified_child(test: &str) -> bool {
    if std::env::var_os("YOUNG_VERIFY_CHILD").is_some() {
        return true;
    }
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", test, "--nocapture"])
        .env("YOUNG_VERIFY_CHILD", "1")
        .env("ROCKJUMPER_GC_VERIFY_HEAP", "1")
        .output()
        .expect("the child runs");
    assert!(
        done.status.success(),
        "{}{}",
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr)
    );
    false
}

#[test]
fn a_minor_collection_keeps_what_the_interpreter_wrote_into_an_old_global_or_table() {
    // SAFETY: set before any engine reads it, and by the one test of this binary.
    unsafe { std::env::set_var("ROCKJUMPER_WASM_CODES", "4000000000-4000000000") };
    if !in_verified_child(
        "a_minor_collection_keeps_what_the_interpreter_wrote_into_an_old_global_or_table",
    ) {
        return;
    }
    let mut engine = Engine::new();
    let bytes = engine.new_array_buffer(YOUNG.to_vec());
    let global = engine.global_object();
    let key = engine.key("YOUNG");
    engine
        .define_own_property(global, key, Property::data(bytes, Attributes::DEFAULT))
        .expect("the bytes");
    engine.host_function("minor", 0, |engine, _, _| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
    let answer = engine
        .eval(include_str!("data/wasm-young.js"))
        .expect("the rounds run");
    assert_eq!(engine.to_rust_string(answer).expect("a string"), "40");
}
