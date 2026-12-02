// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Ordinary objects in compact records, which `Config::compact_records` turns on per process.
//!
//! An object literal's and a constructor's instances are a word shorter than other records. Every
//! test runs interpreted and compiled, past a collection, each answer the expected one.

use rockjumper::Engine;
use rockjumper::host::Config;

fn engine(after: u32) -> Engine {
    let mut engine = Engine::with_config(Config {
        compact_records: true,
        ..Config::default()
    });
    engine.stress_jit(after);
    engine
        .eval("globalThis.gc = globalThis.gc || (() => {});")
        .expect("the prelude runs");
    engine
}

/// Runs `source` interpreted and compiled, saying what `answer` was each time.
///
/// The form is the process's, so other binaries run the full one.
fn answers(source: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for after in [1000, 7, 1] {
        let mut engine = engine(after);
        assert!(
            engine.eval(source).is_ok(),
            "the program runs (compiled after {after})"
        );
        seen.push(
            engine
                .eval_to_string("answer")
                .expect("the program sets an answer"),
        );
    }
    seen
}

fn same(source: &str, expected: &str) {
    for answer in answers(source) {
        assert_eq!(
            answer, expected,
            "every form of the record answers the same"
        );
    }
}

#[test]
fn a_literal_holds_what_is_written_into_it_and_past_its_record() {
    // Literals of two, four and no fields grown past their records, read, written, deleted,
    // defined, enumerated and kept across collections.
    same(
        r#"
function make(i) {
  const a = { x: i, y: i + 1 };
  const b = { p: 1, q: 2, r: 3, s: 4 };
  const c = {};
  for (let k = 0; k < 9; k++) { a["f" + k] = k * i; c["g" + k] = k; b.t = k; }
  delete a.y;
  Object.defineProperty(b, "u", { value: 5, enumerable: true });
  return [a, b, c];
}
let h = 1;
const kept = [];
for (let i = 0; i < 3000; i++) {
  const [a, b, c] = make(i);
  let s = 0;
  for (const k in a) s += a[k] | 0;
  for (const k in c) s += c[k];
  s += b.p + b.q + b.r + b.s + b.t + b.u + Object.keys(b).length;
  h = (h * 31 + s) | 0;
  if (i % 100 == 0) kept.push(a, b, c);
  if (i % 997 == 0) gc();
}
let k = 0;
for (const o of kept) k = (k * 7 + JSON.stringify(o).length) | 0;
globalThis.answer = [h, k, JSON.stringify(kept[3])].join(" ");
"#,
        r#"'-2133244595 653066800 {"x":100,"f0":0,"f1":100,"f2":200,"f3":300,"f4":400,"f5":500,"f6":600,"f7":700,"f8":800}'"#,
    );
}

#[test]
fn one_site_meets_records_of_both_forms() {
    // `o.x` over many kinds of object, compact and full records at one site, read and written in
    // place, through the shared table and by a getter.
    same(
        r"
function F(x) { this.x = x; this.y = 2; }
F.prototype = { get z() { return this.x * 3; }, w: 7 };
class C { constructor(x) { this.x = x; } }
function make(i) {
  switch (i % 8) {
    case 0: return { x: i };
    case 1: return new F(i);
    case 2: { const a = [1, 2]; a.x = i; return a; }
    case 3: { const f = function () {}; f.x = i; return f; }
    case 4: { const d = new Date(0); d.x = i; return d; }
    case 5: return new C(i);
    case 6: { const o = Object.create(null); o.x = i; return o; }
    default: return Object.assign({ a: 1, b: 2, c: 3, d: 4, e: 5 }, { x: i });
  }
}
function read(o) { return o.x + (o.z | 0) + (o.w | 0); }
function write(o, v) { o.x = v; }
let h = 0;
for (let i = 0; i < 20000; i++) {
  const o = make(i);
  h = (h + read(o)) | 0;
  write(o, i * 2);
  h = (h * 3 + o.x) | 0;
  if (i % 4096 == 0) gc();
}
globalThis.answer = h;
",
        "-1066231112",
    );
}

#[test]
fn a_compact_record_is_ordinary_for_good() {
    // What would give an object an internal slot gives a literal and an instance none, the
    // built-ins that need one refuse them, and nothing about the record changes.
    same(
        r#"
function F() { this.a = 1; }
const out = [];
for (let i = 0; i < 300; i++) {
  const lit = { a: 1 };
  Object.setPrototypeOf(lit, Date.prototype);
  try { Date.prototype.getTime.call(lit); out.push("no"); } catch (e) { out.push(e.constructor.name); }
  const made = Reflect.construct(Date, [0], F);
  out.push(made instanceof F, Date.prototype.getTime.call(made));
  const inst = new F();
  try { Map.prototype.get.call(inst, 1); } catch (e) { out.push(e.constructor.name); }
  Object.freeze(inst);
  inst.b = 2;
  out.push(Object.isFrozen(inst), inst.b, Object.isExtensible(lit));
  Object.preventExtensions(lit);
  lit.c = 3;
  out.push(Object.isExtensible(lit), lit.c, lit.a);
  if (i == 150) gc();
}
globalThis.answer = out.slice(0, 9).join() + " " + out.length;
"#,
        "'TypeError,true,0,TypeError,true,,true,false, 3000'",
    );
}

#[test]
fn a_literal_a_host_wraps_keeps_its_fields() {
    // A host wrapping a literal grown past its record, the side-table slot goes where its kind is
    // written, a word before the run of its fields past the record, which stays.
    let mut engine = engine(1000);
    let literal = engine
        .eval("var o = { a: 1 }; for (var k = 0; k < 12; k++) o['f' + k] = k * 10; o")
        .expect("a literal");
    let literal = literal.as_object().expect("an object");
    engine
        .wrap(literal, Box::new(41_u32))
        .expect("an ordinary object has a free slot");
    engine.collect_major();
    assert_eq!(
        engine
            .external(literal)
            .and_then(|held| held.downcast_ref::<u32>())
            .copied(),
        Some(41)
    );
    assert_eq!(
        engine
            .eval_to_string("o.a + o.f11 + Object.keys(o).length")
            .unwrap(),
        "124"
    );
}

#[test]
fn a_slot_past_records_of_one_size_and_two_forms_is_read_from_each_one_s_run() {
    // `o.g`, the seventh property past records of four, at run index 2 in both forms, a word apart,
    // so the site checks each layout.
    same(
        r"
function fill(o, i) { o.a = { i }; o.b = 2; o.c = 3; o.d = 4; o.e = 5; o.f = 6; o.g = i; o.h = 8; return o; }
function read(o) { return o.g; }
function write(o, v) { o.g = v; }
let s = 0;
for (let i = 0; i < 3000; i++) {
  const o = fill(i % 2 ? {} : Object.create(Object.prototype), i);
  write(o, i + 1);
  s = (s + read(o) + o.h + o.a.i - i) | 0;
}
globalThis.answer = s;
",
        "4525500",
    );
}
