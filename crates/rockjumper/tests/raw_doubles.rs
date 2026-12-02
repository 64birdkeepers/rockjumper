// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Double runs of doubles' own bits, under `Config::raw_doubles` for the whole process.
//!
//! Every test here runs with it, in a binary of its own, so no other test meets runs it did not
//! expect.

use rockjumper::Engine;
use rockjumper::host::Config;

fn engine(after: u32) -> Engine {
    let mut engine = Engine::with_config(Config {
        raw_doubles: true,
        ..Config::default()
    });
    engine.stress_jit(after);
    engine
}

#[test]
fn a_site_whose_arrays_become_double_runs_makes_double_runs_of_holes() {
    // The interpreted `new Array(n)` learns from its last array, so compiled code makes double runs
    // of holes that read back as made.
    let source = r"
function make(n) { const a = new Array(n); for (let i = 0; i < n - 1; i++) a[i] = i + 0.5; return a; }
function mixed(n, o) { const a = new Array(n); a[0] = 1.5; a[1] = o; return a; }
let sum = 0, holes = 0, inside = 0;
for (let r = 0; r < 300; r++) {
  const a = make(8);
  for (let i = 0; i < 7; i++) sum += a[i];
  if (a[7] === undefined) holes++;
  if (7 in a) inside++;
  a.push(r);
  sum += a[8] + a.length;
  const m = mixed(3, { x: r });
  sum += m[1].x + m[0];
  if (m[2] === undefined && !(2 in m)) holes++;
}
globalThis.answer = [sum, holes, inside].join();
";
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'100200,600,0'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_run_of_words_stays_one_of_values_and_a_fraction_makes_it_a_double_one() {
    // Words past 2³¹ keep a run one of numbers held as values, read back as they are, and a
    // fraction makes it a double run.
    let source = r"
function words(n, seed) { const a = []; for (let i = 0; i < n; i++) { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; a.push(seed); } return a; }
function mix(a, b) { const out = new Array(a.length); for (let i = 0; i < a.length; i++) out[i] = (a[i] ^ b[i]) >>> 0; return out; }
function fold(a) { let h = 0; for (let i = 0; i < a.length; i++) h = (h + (a[i] | 0)) | 0; return h; }
function partial(a) { a[a.length - 1] = a[a.length - 1] % 256 + 0x10000000000 * 8; return a; }
let sum = 0, frac = 0, high = 0;
for (let r = 0; r < 300; r++) {
  const a = words(16, r), b = partial(words(16, r + 7));
  const m = mix(a, b);
  sum = (sum + fold(m) + fold(a)) | 0;
  high += Math.round(b[15] / 0x10000000000);
  m[3] = m[3] + 0.5;
  frac += m[3] - Math.floor(m[3]);
  sum = (sum + (m[5] | 0) + (m[3] | 0) + fold(m)) | 0;
  const l = [4294967295, 1, 2147483648];
  sum = (sum + (l[0] >>> 16) + (l[2] >>> 31)) | 0;
}
globalThis.answer = [sum, frac, high].join();
";
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'1573848952,150,2400'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_literal_whose_arrays_became_double_runs_makes_double_runs() {
    // A literal learns what its arrays became, so `[x, y, 1]` and `[1, x]` become double runs, and
    // a string or object makes them runs of values.
    let source = r#"
function point(x, y) { return [x, y, 1]; }
function tagged(x) { return [1, x]; }
let sum = 0, strings = 0;
for (let r = 0; r < 300; r++) {
  const p = point(r + 0.5, r * 0.25);
  sum += p[0] + p[1] + p[2];
  if (r % 3 == 0) { p.push("x"); strings += p[3].length + p.length; }
  const t = tagged(r / 4);
  sum += t[0] + t[1];
  if (r % 50 == 7) { const q = point({ v: r }, 2); sum += q[0].v + q[1]; }
  if (r % 70 == 9) { const h = [r, , 2.5]; sum += h[0] + h[2] + (1 in h ? 100 : 0); }
}
globalThis.answer = [sum, strings].join();
"#;
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'69586.5,500'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_read_that_met_numbers_held_as_values_reads_a_run_of_smis_too() {
    // Numbers past an int32 are words held as values, and a site meeting only those reads a later
    // run of smis the same way, no lost bet.
    let source = r"
function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s = (s + (a[i] >>> 1)) | 0; return s; }
const wide = [0x9f216bee, 0x8a8c089a, 0xe2872c3b, 0xb8a09764];
const narrow = [0x7b2e0f1f, 0x5d322ac0, 0x1234, 7];
// The loops in a function that has run to its end once. A script entered at its first loop's
// fiftieth turn leaves at the statement after it, which never ran, and that is no read's loss.
function drive(a, n) { let t = 0; for (let k = 0; k < n; k++) t = (t + sum(a)) | 0; return t; }
drive(wide, 2);
globalThis.answer = (drive(wide, 598) + drive(narrow, 600)) | 0;
";
    let mut engine = Engine::with_config(Config {
        raw_doubles: true,
        compile_in_line: true,
        ..Config::default()
    });
    assert!(engine.eval(source).is_ok(), "the program runs");
    let expected = {
        let wide: [u32; 4] = [0x9f21_6bee, 0x8a8c_089a, 0xe287_2c3b, 0xb8a0_9764];
        let narrow: [u32; 4] = [0x7b2e_0f1f, 0x5d32_2ac0, 0x1234, 7];
        let sum = |a: &[u32]| a.iter().fold(0i32, |s, &v| s.wrapping_add((v >> 1) as i32));
        (0..598)
            .fold(0i32, |t, _| t.wrapping_add(sum(&wide)))
            .wrapping_add((0..600).fold(0i32, |t, _| t.wrapping_add(sum(&narrow))))
    };
    assert_eq!(
        engine.eval_to_string("answer").unwrap(),
        expected.to_string()
    );
    assert_eq!(
        engine.jit_counters().deopts,
        0,
        "the read lost its bet on a run of smis"
    );
}

#[test]
fn a_new_array_of_elements_learns_the_kind_its_arrays_are() {
    // `new Array(a, b, c)` of sums, the interpreter's arrays telling the site they are double runs,
    // which compiled code makes, while other kinds read back as made.
    let source = r#"
function add(v, w) { return new Array(v[0] + w[0], v[1] + w[1], v[2] + w[2]); }
function pair(a, b) { return new Array(a, b); }
let sum = 0, text = "";
const o = { k: 3 };
for (let r = 0; r < 400; r++) {
  const v = add([r, 0.25, 0.5], [1, 0.5, r]);
  sum += v[0] + v[1] + v[2] + v.length;
  const p = pair(r & 1 ? o : r, r);
  sum += (r & 1 ? p[0].k : p[0]) + p[1];
}
const w = add([1, 2, 3], [4, 5, 6]);
text = w.join() + ":" + pair(1.5, o)[1].k + ":" + Object.is(add([-0, 0, 0], [-0, 0, 0])[0], -0);
globalThis.answer = sum + " " + text;
"#;
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'281900 5,7,9:3:true'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_double_run_joins_as_its_numbers_print() {
    // Doubles, whole numbers among them, `-0`, NaN, the infinities and numbers that print with an
    // exponent, by every separator. A hole, which the prototype may answer, goes the long way.
    let source = r#"
function make(n) { const a = new Array(n); for (let i = 0; i < n; i++) a[i] = i + 0.5; return a; }
const out = [];
for (let r = 0; r < 200; r++) {
  const a = make(4);
  a[0] = 1; a[1] = -0; a[2] = r % 2 ? NaN : 1e21; a[3] = r % 3 ? -Infinity : 1.5e-7;
  out.push(a.join(), a.join("; "), a.join(""), String(a));
}
const holey = make(3); delete holey[1];
Array.prototype[1] = "p";
out.push(holey.join("|"));
delete Array.prototype[1];
globalThis.answer = out[0] + " / " + out[1] + " / " + out[2] + " / " + out[3] + " / " + out[797] + " / " + out[800];
"#;
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'1,0,1e+21,1.5e-7 / 1; 0; 1e+21; 1.5e-7 / 101e+211.5e-7 / 1,0,1e+21,1.5e-7 / 1; 0; NaN; -Infinity / 0.5|p|2.5'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_run_of_smis_takes_words_and_other_numbers_as_they_are() {
    // Words past an int32, `-0`, the infinities, NaN and fractions appended to smi runs, a word
    // widening the kind alone, every element read back as it went in.
    let source = r#"
function grow(seed, extra) { const a = [1, 2]; a.push(seed >>> 0); a[3] = extra; a.push(seed >>> 1); return a; }
const extras = [-0, Infinity, -Infinity, NaN, 0.5, 2 ** 53, -(2 ** 31) - 1, 7];
let out = "";
for (let r = 0; r < 400; r++) {
  const a = grow(-r - 1, extras[r % extras.length]);
  if (r >= 392) out += a.map(v => Object.is(v, -0) ? "-0" : String(v)).join(",") + ";";
}
globalThis.answer = out;
"#;
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            EXPECTED_WORDS,
            "compiled after {after}"
        );
    }
}

const EXPECTED_WORDS: &str = "'1,2,4294966903,-0,2147483451;1,2,4294966902,Infinity,2147483451;1,2,4294966901,-Infinity,2147483450;1,2,4294966900,NaN,2147483450;1,2,4294966899,0.5,2147483449;1,2,4294966898,9007199254740992,2147483449;1,2,4294966897,-2147483649,2147483448;1,2,4294966896,7,2147483448;'";

#[test]
fn a_push_of_objects_built_for_no_double_run_leaves_at_one_and_learns() {
    // `push` and `a[a.length] = …` of objects, compiled for runs of values, leave once on a double
    // run and then take such runs too.
    let source = r"
function add(a, o) { a.push(o); a[a.length] = o.k; return a.length; }
let t = 0;
for (let r = 0; r < 600; r++) t += add([{ k: 1 }], { k: r });
const doubles = [0.5, 1.5];
for (let r = 0; r < 600; r++) { const a = doubles.slice(); t += add(a, { k: 2 }) + a[0] + a[2].k + a[3]; }
globalThis.answer = t;
";
    let mut engine = Engine::with_config(Config {
        raw_doubles: true,
        compile_in_line: true,
        ..Config::default()
    });
    assert!(engine.eval(source).is_ok(), "the program runs");
    assert_eq!(engine.eval_to_string("answer").unwrap(), "6900");
    let deopts = engine.jit_counters().deopts;
    assert!(deopts <= 4, "the push left the code {deopts} times");
}

#[test]
fn a_push_of_a_value_read_as_an_object_is_built_for_no_double_run() {
    // The pushed value comes out of an array, but the read of its field checked it to be an
    // object, so the push is compiled for runs of values. On a double run it leaves and learns.
    let source = r"
const objs = [{ k: 1 }, { k: 2 }, { k: 3 }];
function add(a, o) { const k = o.k; a.push(o); return a.length + k; }
let t = 0;
for (let r = 0; r < 600; r++) t += add([objs[0]], objs[r % 3]);
const doubles = [0.5, 1.5];
for (let r = 0; r < 600; r++) { const a = doubles.slice(); t += add(a, objs[r % 3]) + a[0] + a[2].k; }
globalThis.answer = t;
";
    let mut engine = Engine::with_config(Config {
        raw_doubles: true,
        compile_in_line: true,
        ..Config::default()
    });
    assert!(engine.eval(source).is_ok(), "the program runs");
    assert_eq!(engine.eval_to_string("answer").unwrap(), "6900");
    // The push leaves on the double run besides the second loop's exit into code never run.
    let deopts = engine.jit_counters().deopts;
    assert!(
        (2..=5).contains(&deopts),
        "the code was left {deopts} times"
    );
}

#[test]
fn a_product_of_a_hole_stored_in_a_double_run_is_a_nan_and_no_hole() {
    // A read built where no hole came takes a hole for arithmetic as the hole's NaN, and so is a
    // product of it on Arm. Stored, it is made the canonical NaN, and the run holds the NaN the
    // program wrote, not a hole.
    let source = r"
function step(a, b) { for (let i = 0; i < a.length; i++) b[i] = a[i] * 2; }
function fresh() { const b = new Array(8); for (let i = 0; i < 8; i++) b[i] = 0.25; return b; }
const full = new Array(8);
for (let i = 0; i < 8; i++) full[i] = i + 0.5;
const holed = new Array(8);
for (let i = 0; i < 7; i++) holed[i] = i + 0.5;
for (let r = 0; r < 300; r++) step(full, fresh());
let seen = 0;
for (let r = 0; r < 300; r++) {
  const b = fresh();
  step(holed, b);
  if (7 in b && Number.isNaN(b[7]) && b[0] === 1 && b[6] === 13) seen++;
}
globalThis.answer = seen;
";
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "300",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_push_of_two_numbers_onto_a_double_run_writes_each_as_a_double() {
    // Each value of a compiled push asks the run's kind again, a double run taking the second's
    // double too.
    let source = r"
function two(a, x, y) { return a.push(x, y); }
let sum = 0, lengths = 0;
for (let r = 0; r < 300; r++) {
  const a = [0.5, 1.5];
  lengths += two(a, r, 7);
  sum += a[2] + a[3];
}
globalThis.answer = [sum, lengths].join();
";
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'46950,1200'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_push_of_a_constant_onto_a_double_run_keeps_the_run_whole() {
    // A constant pushed onto a double run is made in a register of its own, not in the one the
    // run's header is kept in until the length in it is raised.
    let source = r"
function add(a) { a.push(3); a.push(0.25); return a.length; }
let lengths = 0, sum = 0;
for (let r = 0; r < 300; r++) {
  const a = [0.5];
  lengths += add(a);
  a.push(r);
  sum += a[1] + a[2] + a[3] + a.length;
}
globalThis.answer = [sum, lengths].join();
";
    for after in [7, 1, 100] {
        let mut engine = engine(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'47025,900'",
            "compiled after {after}"
        );
    }
}
