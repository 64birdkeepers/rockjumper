// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Computed member access by a symbol or a name, which a site's own line and compiled code answer.
//!
//! The program in `data/keyed-access.js` checks every answer against `Reflect`. It runs
//! interpreted, compiled after a few calls, compiled at the first look so that every bet loses, and
//! under collections that free the keys.

use rockjumper::{Api, Engine};

#[derive(Clone, Copy)]
struct Mode {
    compile_after: Option<u32>,
    stress_gc: Option<usize>,
    major: bool,
}

fn run(mode: Mode) -> String {
    let mut engine = Engine::new();
    if let Some(calls) = mode.compile_after {
        engine.stress_jit(calls);
    }
    if let Some(every) = mode.stress_gc {
        engine.stress_gc(every);
    }
    if mode.major {
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect_major();
            Ok(rockjumper::Value::UNDEFINED)
        });
    } else {
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect();
            Ok(rockjumper::Value::UNDEFINED)
        });
    }
    let source = concat!(
        include_str!("data/keyed-access.js"),
        "\nglobalThis.keyedAccessResult"
    );
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn a_site_that_serves_a_key_answers_as_reflect_does_interpreted() {
    for major in [false, true] {
        let mode = Mode {
            compile_after: None,
            stress_gc: None,
            major,
        };
        assert_eq!(run(mode), "keyed ok", "major {major}");
    }
}

#[test]
fn a_site_that_serves_a_key_answers_as_reflect_does_compiled() {
    for after in [7, 1] {
        let mode = Mode {
            compile_after: Some(after),
            stress_gc: None,
            major: true,
        };
        assert_eq!(run(mode), "keyed ok", "compiled after {after}");
    }
}

#[test]
fn a_site_that_serves_a_key_answers_as_reflect_does_under_collections() {
    for after in [None, Some(7)] {
        let mode = Mode {
            compile_after: after,
            stress_gc: Some(64),
            major: false,
        };
        assert_eq!(run(mode), "keyed ok", "compiled after {after:?}");
    }
}

#[test]
fn a_loop_over_one_symbol_runs_compiled_and_answers_as_the_interpreter_does() {
    let source = r"
const k = Symbol('state');
function drive(o, n) { let t = 0; for (let i = 0; i < n; i++) { o[k] = i; t = (t + o[k]) | 0; } return t; }
const o = { a: 1, [k]: 0 };
drive(o, 50); drive(o, 50);
globalThis.answer = drive(o, 200000);
";
    let mut engine = Engine::new();
    engine.stress_jit(1);
    assert!(engine.eval(source).is_ok(), "the program runs");
    assert_eq!(engine.eval_to_string("answer").unwrap(), "-1474936480");
    assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the loop never ran compiled"
    );
}

#[test]
fn a_fresh_string_key_whose_twin_is_a_name_is_answered_in_compiled_code() {
    // Each key is cut fresh from a longer string, as a scanner cuts names, so no read meets its
    // string twice. Compiled code finds the canonical twin out of line and asks the shared table
    // by it, for reads, writes, `in` and `hasOwnProperty`, handing the engine none of the reads.
    let source = r#"
const text = "alpha beta gamma delta";
const cut = (from, to) => text.substring(from, to);
function read(t, from, to) { return t[cut(from, to)]; }
function write(t, from, to, v) { t[cut(from, to)] = v; }
function has(t, from, to) { return cut(from, to) in t; }
function own(t, from, to) { return t.hasOwnProperty(cut(from, to)); }
function drive(t, n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    write(t, 6, 10, i);
    s += read(t, 0, 5) + read(t, 6, 10) - i + read(t, 11, 16);
    if (read(t, 17, 22) !== undefined || !has(t, 0, 5) || has(t, 17, 22) || !own(t, 11, 16)) s = -1e9;
  }
  return s;
}
const t = { alpha: 1, beta: 2, gamma: 3 };
drive(t, 3000);
"#;
    let mut engine = Engine::new();
    engine.stress_jit(1);
    assert!(engine.eval(source).is_ok(), "the program runs");
    let before = engine.jit_counters().keyed_reads;
    assert_eq!(engine.eval_to_string("drive(t, 2000)").unwrap(), "8000");
    let handed = engine.jit_counters().keyed_reads - before;
    assert!(
        handed < 100,
        "compiled code handed the engine {handed} reads"
    );
}

#[test]
fn a_fresh_string_key_the_shared_table_forgot_reads_up_the_chain() {
    // Every table has a layout of its own, more than the shared table holds, so a read by a cut
    // string finds the twin and walks the chain. An inherited value, a getter called on the
    // reader, an absence and a proxy's trap each answer as `Reflect.get` does.
    let source = r#"
const names = { kind: 0, spare: 0, ghost: 0, trapped: 0 };
const text = "kind spare ghost trapped";
const cut = (from, to) => text.substring(from, to);
const proto = { kind: "inherited" };
Object.defineProperty(proto, "spare", { get() { return this.own; } });
const trapping = new Proxy({}, { get(target, key) { return key === "trapped" ? "trap" : undefined; } });
const tables = [];
for (let i = 0; i < 6000; i++) {
  const t = Object.create(i % 5 === 0 ? trapping : proto);
  t.own = i;
  t["k" + i] = i;
  tables.push(t);
}
function read(t, from, to) { return t[cut(from, to)]; }
function check() {
  let wrong = 0;
  for (const t of tables) {
    const spans = [[0, 4], [5, 10], [11, 16], [17, 24]];
    for (const [from, to] of spans) {
      if (read(t, from, to) !== Reflect.get(t, cut(from, to))) wrong++;
    }
  }
  return wrong;
}
"#;
    for compile in [None, Some(1), Some(50)] {
        let mut engine = Engine::new();
        if let Some(calls) = compile {
            engine.stress_jit(calls);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        for _ in 0..3 {
            assert_eq!(engine.eval_to_string("check()").unwrap(), "0");
        }
        assert_eq!(
            engine
                .eval_to_string("[read(tables[1], 0, 4), read(tables[1], 5, 10), read(tables[1], 11, 16), read(tables[5], 17, 24)].join()")
                .unwrap(),
            "'inherited,1,,trap'"
        );
    }
}

#[test]
fn a_fresh_string_key_adding_a_property_writes_as_the_general_write_does() {
    // Writes by cut strings to objects of layouts of their own, plain additions, a setter and a
    // read-only property up the chain, a function in the chain with its `caller`, and a frozen
    // object, compiled and interpreted alike.
    let source = r#"
"use strict";
const names = { fresh: 0, spare: 0, fixed: 0, caller: 0 };
const text = "fresh spare fixed caller";
const cut = (from, to) => text.substring(from, to);
const proto = {};
Object.defineProperty(proto, "spare", { set(v) { this.seen = v; }, configurable: true });
Object.defineProperty(proto, "fixed", { value: 1, writable: false });
function write(t, from, to, v) {
  try { t[cut(from, to)] = v; return "ok"; } catch (e) { return e.constructor.name; }
}
function check() {
  const out = [];
  for (let i = 0; i < 3000; i++) {
    const t = i % 7 === 3 ? Object.create(function () {}) : Object.create(proto);
    t["k" + i] = i;
    if (i % 11 === 5) Object.freeze(t);
    const spans = [[0, 5], [6, 11], [12, 17], [18, 24]];
    for (const [from, to] of spans) {
      const said = write(t, from, to, i);
      const key = cut(from, to);
      out.push(said + ":" + Object.prototype.hasOwnProperty.call(t, key) + ":" + t.seen);
    }
  }
  return out.join(",");
}
"#;
    let mut plain = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    assert!(plain.eval(source).is_ok(), "the program runs");
    let expected = plain.eval_to_string("check()").unwrap();
    for compile in [Some(1), Some(50)] {
        let mut engine = Engine::new();
        if let Some(calls) = compile {
            engine.stress_jit(calls);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        for _ in 0..3 {
            assert_eq!(engine.eval_to_string("check()").unwrap(), expected);
        }
    }
}
