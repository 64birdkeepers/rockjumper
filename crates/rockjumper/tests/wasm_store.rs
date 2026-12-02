// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The WebAssembly store is collected (`crates/rockjumper/src/wasm/collect.rs`).
//!
//! Every module, instance, memory, table, global, tag and exception is let go once nothing can
//! reach it. These tests hold the engine to that, and to keeping everything a program can still
//! reach, by any of the ways it can.

use rockjumper::host::StoreCounts;
use rockjumper::{Api, Engine, Value};

/// The module every test uses.
///
/// ```wat
/// (module
///   (import "env" "f" (func $f (param i32) (result i32)))
///   (memory (export "mem") 4)
///   (table (export "tab") 2 funcref)
///   (global (export "g") (mut i32) (i32.const 7))
///   (tag $e (export "e") (param i32))
///   (func $add (export "add") (param i32 i32) (result i32)
///     local.get 0 local.get 1 i32.add call $f)
///   (func (export "boom") (param i32) local.get 0 throw $e)
///   (func (export "catches") (param i32) (result i32)
///     (block $h (result i32)
///       (try_table (catch $e $h) (local.get 0) (throw $e))
///       (i32.const -1)))
///   (elem (i32.const 0) func $add))
/// ```
const MODULE: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 16, 3, 96, 1, 127, 1, 127, 96, 1, 127, 0, 96, 2, 127, 127, 1,
    127, 2, 9, 1, 3, 101, 110, 118, 1, 102, 0, 0, 3, 4, 3, 2, 1, 0, 4, 4, 1, 112, 0, 2, 5, 3, 1, 0,
    4, 13, 3, 1, 0, 1, 6, 6, 1, 127, 1, 65, 7, 11, 7, 44, 7, 3, 109, 101, 109, 2, 0, 3, 116, 97,
    98, 1, 0, 1, 103, 3, 0, 1, 101, 4, 0, 3, 97, 100, 100, 0, 1, 4, 98, 111, 111, 109, 0, 2, 7, 99,
    97, 116, 99, 104, 101, 115, 0, 3, 9, 7, 1, 0, 65, 0, 11, 1, 1, 10, 37, 3, 9, 0, 32, 0, 32, 1,
    106, 16, 0, 11, 6, 0, 32, 0, 8, 0, 11, 18, 0, 2, 127, 31, 64, 1, 0, 0, 0, 32, 0, 8, 0, 11, 65,
    127, 11, 11, 0, 30, 4, 110, 97, 109, 101, 1, 9, 2, 0, 1, 102, 1, 3, 97, 100, 100, 3, 6, 1, 3,
    1, 0, 1, 104, 11, 4, 1, 0, 1, 101,
];

/// An engine with the module's bytes as `BYTES` and `gc()` a full collection.
fn engine() -> Engine {
    let mut engine = Engine::new();
    install(&mut engine);
    engine
}

/// `BYTES` and `gc()` on the running realm's global.
fn install(engine: &mut Engine) {
    let bytes = engine.new_array_buffer(MODULE.to_vec());
    let global = engine.global_object();
    let key = engine.key("BYTES");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(bytes, rockjumper::Attributes::DEFAULT),
        )
        .expect("the bytes");
    engine.host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
}

/// Runs `source` and answers its value as text, or fails with what it threw.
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

/// The end of a task, and two major collections.
fn settle(engine: &mut Engine) -> StoreCounts {
    engine.run_microtasks();
    engine.collect_major();
    engine.collect_major();
    engine.wasm_store_counts()
}

#[test]
fn instances_nothing_reaches_are_collected() {
    let mut engine = engine();
    run(
        &mut engine,
        "const module = new WebAssembly.Module(BYTES);
         for (let i = 0; i < 400; i += 1) {
           const { exports } = new WebAssembly.Instance(module, { env: { f: (x) => x + i } });
           if (exports.add(1, 2) !== 3 + i) throw new Error('wrong answer');
           new Uint8Array(exports.mem.buffer)[i] = 1;
         } ''",
    );
    let counts = settle(&mut engine);
    assert_eq!(counts.instances, 0, "{counts:?}");
    assert_eq!(counts.memories, 0, "{counts:?}");
    assert_eq!(counts.functions, 0, "{counts:?}");
    assert!(counts.collected_instances >= 400, "{counts:?}");
    assert_eq!(counts.modules, 1, "the module is still named by `module`");
    // And the slots are made again, another round does not grow the store.
    run(
        &mut engine,
        "for (let i = 0; i < 400; i += 1) new WebAssembly.Instance(module, { env: { f: (x) => x } }); ''",
    );
    let again = settle(&mut engine);
    assert_eq!(again.instances, 0, "{again:?}");
    assert!(again.collected_instances >= 800, "{again:?}");
}

#[test]
fn what_a_program_holds_keeps_what_it_needs() {
    let mut engine = engine();
    run(
        &mut engine,
        "(function () {
           const module = new WebAssembly.Module(BYTES);
           const make = (f) => new WebAssembly.Instance(module, { env: { f } }).exports;
           globalThis.kept = make((x) => x * 10).add;
           globalThis.table = new WebAssembly.Table({ element: 'anyfunc', initial: 1 });
           table.set(0, make((x) => x + 100).add);
           globalThis.mem = make((x) => x).mem;
           new Uint8Array(mem.buffer)[10] = 42;
           globalThis.global = make((x) => x).g;
           global.value = 99;
           const thrower = make((x) => x);
           globalThis.tag = thrower.e;
           try { thrower.boom(9); } catch (e) { globalThis.caught = e; }
         })(); ''",
    );
    let counts = settle(&mut engine);
    assert_eq!(
        counts.instances, 2,
        "the kept function's and the table's: {counts:?}"
    );
    assert_eq!(
        run(&mut engine, "String(kept(1, 2))"),
        "30",
        "an export keeps its instance and its import"
    );
    assert_eq!(
        run(&mut engine, "String(table.get(0)(1, 1))"),
        "102",
        "a table slot keeps its function"
    );
    assert_eq!(
        run(&mut engine, "String(new Uint8Array(mem.buffer)[10])"),
        "42",
        "a memory outlives its instance"
    );
    assert_eq!(
        run(&mut engine, "String(global.value)"),
        "99",
        "so does a global"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(caught.is(tag) && caught.getArg(tag, 0))"
        ),
        "9",
        "an exception keeps its tag"
    );
    // The same function object every time it is asked for, identity is kept with the entry.
    assert_eq!(
        run(&mut engine, "String(table.get(0) === table.get(0))"),
        "true"
    );
    run(
        &mut engine,
        "kept = table = mem = global = tag = caught = null; ''",
    );
    let counts = settle(&mut engine);
    assert_eq!(
        (
            counts.instances,
            counts.memories,
            counts.tables,
            counts.globals
        ),
        (0, 0, 0, 0),
        "{counts:?}"
    );
    assert_eq!(
        (counts.tags, counts.exceptions, counts.functions),
        (0, 0, 0),
        "{counts:?}"
    );
}

#[test]
fn a_realm_that_used_webassembly_dies_with_its_instances() {
    let mut engine = engine();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    engine.in_realm(index, |engine| {
        install(engine);
        run(
            engine,
            "globalThis.exports = new WebAssembly.Instance(new WebAssembly.Module(BYTES), {
               env: { f: (x) => [x].map((y) => y * 2)[0] },
             }).exports;
             String(exports.add(2, 3))",
        )
    });
    assert_eq!(settle(&mut engine).instances, 1, "the realm holds it");
    drop(handle);
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("churn");
    let counts = settle(&mut engine);
    assert!(
        !engine.realm_is_alive(index),
        "the import and the exports no longer keep the realm"
    );
    assert_eq!(counts.instances, 0, "{counts:?}");
}

#[test]
fn each_realm_has_its_own_js_tag_and_lets_it_go() {
    let mut engine = engine();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    // The first realm to ask made the one object every realm was given, of its own `Tag`, and was
    // kept by it for the life of the engine.
    let theirs = engine.in_realm(index, |engine| {
        run(
            engine,
            "globalThis.tag = WebAssembly.JSTag; String(tag instanceof WebAssembly.Tag)",
        )
    });
    assert_eq!(theirs, "true");
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.JSTag instanceof WebAssembly.Tag && WebAssembly.JSTag === WebAssembly.JSTag)"
        ),
        "true"
    );
    drop(handle);
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("churn");
    settle(&mut engine);
    assert!(
        !engine.realm_is_alive(index),
        "its JSTag no longer keeps the realm"
    );
    assert_eq!(
        run(
            &mut engine,
            "String(WebAssembly.JSTag instanceof WebAssembly.Tag)"
        ),
        "true"
    );
}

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

/// `data/wasm-young.wat`, a global of an object, one of an aggregate, a table of objects.
const YOUNG: &[u8] = include_bytes!("data/wasm-young.wasm");

#[test]
fn a_minor_collection_keeps_what_only_a_global_or_a_table_written_since_holds() {
    if !in_verified_child(
        "a_minor_collection_keeps_what_only_a_global_or_a_table_written_since_holds",
    ) {
        return;
    }
    let mut engine = engine();
    let bytes = engine.new_array_buffer(YOUNG.to_vec());
    let global = engine.global_object();
    let key = engine.key("YOUNG");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(bytes, rockjumper::Attributes::DEFAULT),
        )
        .expect("the bytes");
    engine.host_function("minor", 0, |engine, _, _| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
    assert_eq!(run(&mut engine, include_str!("data/wasm-young.js")), "40");
}

#[test]
fn a_minor_collection_keeps_what_a_function_made_since_holds() {
    let mut engine = engine();
    run(
        &mut engine,
        "const module = new WebAssembly.Module(BYTES); globalThis.made = []; ''",
    );
    // Each import is a young closure that nothing but its function's entry holds, a minor
    // collection walks the functions made since the last one, and no other.
    for round in 0..8 {
        run(
            &mut engine,
            &format!(
                "made.push(new WebAssembly.Instance(module, {{ env: {{ f: (x) => [x + {round}][0] }} }}).exports); ''"
            ),
        );
        engine.collect();
        engine
            .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
            .expect("churn");
        engine.collect();
    }
    assert_eq!(
        run(
            &mut engine,
            "made.map((exports, i) => exports.add(1, 2) - i).join()"
        ),
        "3,3,3,3,3,3,3,3"
    );
}

#[test]
fn a_collection_while_wasm_runs_frees_nothing_it_uses() {
    let mut engine = engine();
    // The import drops every reference a program has to the instance and collects, in the middle of
    // a call into it. The call then goes on to use its memory and its global.
    let answer = run(
        &mut engine,
        "const module = new WebAssembly.Module(BYTES);
         let instance = null;
         instance = new WebAssembly.Instance(module, { env: { f: (x) => { instance = null; gc(); gc(); return x + 1; } } });
         const add = instance.exports.add;
         String(add(20, 21))",
    );
    assert_eq!(answer, "42");
    assert_eq!(
        run(&mut engine, "String(add(1, 1))"),
        "3",
        "and it still runs afterwards"
    );
    run(&mut engine, "globalThis.add = undefined; ''");
}

#[test]
fn a_function_in_a_reused_slot_is_never_crossed_into_from_its_own_instance() {
    // A function's importers and the crossing into it go with it, so a later function in its slot
    // never takes them over, and no importer leaves a record behind.
    let mut engine = engine();
    let sum = run(
        &mut engine,
        "const callee = new WebAssembly.Module(new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, 6, 1, 0x60, 1, 0x7f, 1, 0x7f, 3, 2, 1, 0, 7, 5, 1, 1, 0x66, 0, 0, 10, 6, 1, 4, 0, 0x20, 0, 0x0b]));
         const importer = new WebAssembly.Module(new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0, 1, 6, 1, 0x60, 1, 0x7f, 1, 0x7f, 2, 7, 1, 1, 0x6d, 1, 0x66, 0, 0, 3, 2, 1, 0, 7, 5, 1, 1, 0x67, 0, 1, 10, 8, 1, 6, 0, 0x20, 0, 0x10, 0, 0x0b]));
         const empty = new WebAssembly.Module(new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]));
         let sum = 0;
         for (let i = 0; i < 300; i++) {
           new WebAssembly.Instance(empty);
           const f = new WebAssembly.Instance(callee).exports.f;
           for (let j = 0; j < 4; j++) sum += f(j);
           const g = new WebAssembly.Instance(importer, { m: { f } }).exports.g;
           for (let j = 0; j < 4; j++) sum += g(j);
           if (i % 2 === 0) gc();
         }
         globalThis.kept = new WebAssembly.Instance(callee).exports.f;
         for (let j = 0; j < 8; j++) sum += kept(j);
         for (let i = 0; i < 100; i++) sum += new WebAssembly.Instance(importer, { m: { f: kept } }).exports.g(i);
         String(sum)",
    );
    assert_eq!(sum, "8578");
    let counts = settle(&mut engine);
    // No importer is left, and at most the kept function's own crossing.
    assert_eq!(counts.importers, 0, "{counts:?}");
    assert!(counts.crossings <= 1, "{counts:?}");
}

#[test]
fn a_dead_memory_gives_its_address_space_back() {
    // A dead memory's slot kept its reservation until the slot was reused, and reusing it makes the
    // next memory first, so a program that had once filled the address space made no memory again.
    let mut engine = engine();
    run(
        &mut engine,
        "for (let i = 0; i < 8; i++) {
           new WebAssembly.Memory({ initial: 1, maximum: 2 });
           new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
         }
         globalThis.kept = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
         ''",
    );
    let counts = settle(&mut engine);
    assert_eq!(counts.memories, 1, "{counts:?}");
    assert_eq!(counts.reservations, 1, "{counts:?}");
}

#[test]
fn exceptions_and_modules_do_not_accumulate() {
    let mut engine = engine();
    run(
        &mut engine,
        "const { exports } = new WebAssembly.Instance(new WebAssembly.Module(BYTES), { env: { f: (x) => x } });
         globalThis.exports = exports;
         let caught = 0;
         for (let i = 0; i < 2000; i += 1) {
           try { exports.boom(i); } catch (e) { caught += e.getArg(exports.e, 0) === i ? 1 : 0; }
           if (exports.catches(i) !== i) throw new Error('caught in wasm');
         }
         for (let i = 0; i < 50; i += 1) new WebAssembly.Module(BYTES);
         String(caught)",
    );
    let counts = settle(&mut engine);
    assert_eq!(counts.exceptions, 0, "{counts:?}");
    // The instance holds its compiled code itself, a module's entry is only for the objects that
    // stand for it, and none is left.
    assert_eq!((counts.modules, counts.instances), (0, 1), "{counts:?}");
    assert!(counts.collected_modules >= 51, "{counts:?}");
}

#[test]
fn a_buffer_keeps_the_memory_it_grows() {
    // `toResizableBuffer`'s buffer grows the memory, so a program keeping only the buffer keeps the
    // memory alive for `resize`.
    let mut engine = engine();
    run(
        &mut engine,
        "var plain = (() => new WebAssembly.Memory({ initial: 1, maximum: 3 }).toResizableBuffer())();
         var shared = (() => new WebAssembly.Memory({ initial: 1, maximum: 3, shared: true }).toResizableBuffer())();
         ''",
    );
    let counts = settle(&mut engine);
    assert_eq!(counts.memories, 2, "{counts:?}");
    assert_eq!(
        run(
            &mut engine,
            "plain.resize(2 * 65536); shared.grow(3 * 65536); `${plain.byteLength} ${shared.byteLength}`"
        ),
        "131072 196608"
    );
    // Gone with the buffer, as before.
    run(&mut engine, "plain = shared = undefined; ''");
    let counts = settle(&mut engine);
    assert_eq!(counts.memories, 0, "{counts:?}");
}

#[test]
fn modules_of_many_functions_bring_a_major_and_one_alone_does_not() {
    // A module holds hundreds of bytes for each function outside the heap, and was counted at most
    // a few hundred KB, and modules of 60 000 small functions made in a loop under a 64 MB budget held
    // 1.3 GB before a major freed them. One large module that lives brings no major of its own.
    let mut engine = engine();
    engine.set_memory_budget(64 << 20);
    run(
        &mut engine,
        "var made = (count) => {
           const leb = (v) => { const o = []; do { let b = v & 127; v >>>= 7; if (v) b |= 128; o.push(b); } while (v); return o; };
           const body = [0, 65, 1, 26, 11], code = [], funcs = leb(count);
           for (let i = 0; i < count; i++) { code.push(body.length, ...body); funcs.push(0); }
           const section = (id, content) => [id, ...leb(content.length), ...content];
           return new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, ...section(1, [1, 96, 0, 0]),
             ...section(3, funcs), ...section(10, [...leb(count), ...code])]);
         };
         var large = made(30000), small = made(8000);
         ''",
    );
    engine.collect_major();
    let majors = |engine: &Engine| engine.gc_stats().majors;
    let before = majors(&engine);
    run(
        &mut engine,
        "var kept = new WebAssembly.Module(large); for (let i = 0; i < 1000; i++) {} ''",
    );
    assert_eq!(majors(&engine), before, "one large module alone");
    run(
        &mut engine,
        "for (let i = 0; i < 6; i++) new WebAssembly.Module(small); for (let i = 0; i < 1000; i++) {} ''",
    );
    assert!(majors(&engine) > before, "six smaller modules");
}
