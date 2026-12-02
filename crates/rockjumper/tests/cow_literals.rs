// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Array literals whose arrays share one run, under `Config::cow_literals` for the whole process.
//!
//! Every test here runs with it, in a binary of its own.

use rockjumper::Engine;
use rockjumper::host::Config;

fn engine(after: u32) -> Engine {
    let mut engine = Engine::with_config(Config {
        cow_literals: true,
        ..Config::default()
    });
    engine.stress_jit(after);
    engine
}

#[test]
fn an_array_of_a_shared_literal_is_written_alone() {
    // Every kind of write on one array of a shared literal leaves another array of it as the
    // literal said, interpreted, compiled and across collections.
    let source = r#"
function lit() { return ({ a: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] }).a; }
const ops = [
  a => { a[0] = 42; }, a => { a.push(10); }, a => { a.pop(); }, a => { a.shift(); }, a => { a.unshift(-1); },
  a => { a.reverse(); }, a => { a.sort((x, y) => y - x); }, a => { a.length = 3; }, a => { a.splice(2, 3, "x"); },
  a => { a.fill(7); }, a => { a.copyWithin(0, 5); }, a => { delete a[4]; }, a => { a[20] = 1; }, a => { a[3] = 1.5; },
  a => { a[1] = {}; }, a => { Object.defineProperty(a, 2, { value: 9 }); }, a => { Object.freeze(a); },
  a => { a.length = 0; a.push(1); }, a => { for (let i = 0; i < 10; i++) a[i] *= 2; },
];
const out = [];
for (let round = 0; round < 40; round++) {
  for (const op of ops) {
    const a = lit(), b = lit();
    op(a);
    out.push(JSON.stringify(a) + "|" + b.join(""));
  }
  if (round == 20) gc();
}
let hash = 7;
for (const line of out) for (let i = 0; i < line.length; i++) hash = (hash * 31 + line.charCodeAt(i)) | 0;
globalThis.answer = [out.length, hash, out[0], out[18]].join(" ");
"#;
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        engine
            .eval("globalThis.gc = globalThis.gc || (() => {});")
            .unwrap();
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'760 -1071597529 [42,1,2,3,4,5,6,7,8,9]|0123456789 [0,2,4,6,8,10,12,14,16,18]|0123456789'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_compiled_copy_of_a_shared_literal_is_written_in_place() {
    // `slice()` of a shared run in compiled code is an array of its own, which the code goes on to
    // write, marked shared as its source is, every write of it left the code for the engine.
    let source = r"
function lit() { return ({ a: [1, 2, 3, 4] }).a; }
function grown(k) { const d = lit().slice(); for (let i = 4; i < 12; i++) d[i] = d[i - 4] ^ k; return d; }
// The loop in a function that has run to its end once. A script entered at its loop's fiftieth turn
// leaves at the first statement after it, which never ran, and that is no write's loss.
function drive(from, to) { let t = 0; for (let k = from; k < to; k++) t = (t + grown(k)[11] + grown(k).length) | 0; return t; }
globalThis.answer = (drive(0, 2) + drive(2, 400)) | 0;
";
    let mut engine = Engine::with_config(Config {
        cow_literals: true,
        compile_in_line: true,
        ..Config::default()
    });
    assert!(engine.eval(source).is_ok(), "the program runs");
    assert_eq!(engine.eval_to_string("answer").unwrap(), "6400");
    assert!(
        engine.jit_counters().entered > 0,
        "the code never ran compiled"
    );
    assert_eq!(
        engine.jit_counters().deopts,
        0,
        "the copies' writes left the code"
    );
}

#[test]
fn a_compiled_read_learns_a_shared_run_once() {
    // A read compiled for arrays of their own lets a literal's shared run through only once its
    // site has met one, met after the compile, it is one lost bet, not a body lost at every call.
    let source = r"
function lit() { return ({ a: [5, 6, 7] }).a; }
function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }
const plain = [1, 2, 3];
let t = 0;
for (let k = 0; k < 600; k++) t += sum(plain);
for (let k = 0; k < 600; k++) t += sum(lit());
globalThis.answer = t;
";
    let mut engine = Engine::with_config(Config {
        cow_literals: true,
        compile_in_line: true,
        ..Config::default()
    });
    assert!(engine.eval(source).is_ok(), "the program runs");
    assert_eq!(engine.eval_to_string("answer").unwrap(), "14400");
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts <= 3,
        "the read lost its bet on a shared run {deopts} times"
    );
}
