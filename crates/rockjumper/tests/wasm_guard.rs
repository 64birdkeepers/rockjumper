// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Guarded memories (`crates/rockjumper/src/wasm/guard.rs`), with the trap handler installed.
//!
//! A 32-bit memory's accesses are compiled unchecked, and one past the length faults into the
//! access's trap. A binary of its own, since the handler is the process's and refuses to start once
//! an unguarded memory was made.

use rockjumper::{Api, Attributes, Engine, Property};

/// A one-page memory that may grow to four, with loads and stores through it.
///
/// The text is `data/wasm-guard.wat`.
const GUARD: &[u8] = include_bytes!("data/wasm-guard.wasm");

/// Accesses whose static offset no load or store immediate holds, in and out of bounds.
///
/// ```wat
/// (module
///   (memory 2)
///   (func (export "far") (param $at i32) (param $v i64) (result i64)
///     (i64.store offset=65535 (local.get $at) (local.get $v))
///     (i64.load offset=65535 (local.get $at)))
///   (func (export "lane") (param $at i32)
///     (v128.store64_lane offset=65535 1 (local.get $at) (v128.const i64x2 1 2))))
/// ```
const FAR_OFFSETS: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 11, 2, 96, 2, 127, 126, 1, 126, 96, 1, 127, 0, 3, 3, 2, 0, 1,
    5, 3, 1, 0, 2, 7, 14, 2, 3, 102, 97, 114, 0, 0, 4, 108, 97, 110, 101, 0, 1, 10, 50, 2, 18, 0,
    32, 0, 32, 1, 55, 3, 255, 255, 3, 32, 0, 41, 3, 255, 255, 3, 11, 29, 0, 32, 0, 253, 12, 1, 0,
    0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 253, 91, 3, 255, 255, 3, 1, 11,
];

fn engine() -> Engine {
    assert!(
        rockjumper::enable_wasm_trap_handler(),
        "the trap handler is in"
    );
    let mut engine = Engine::new();
    for (name, bytes) in [("GUARD", GUARD), ("FAR_OFFSETS", FAR_OFFSETS)] {
        let buffer = engine.new_array_buffer(bytes.to_vec());
        let global = engine.global_object();
        let key = engine.key(name);
        engine
            .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
            .expect("the bytes");
    }
    engine
}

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
fn an_access_past_the_length_traps_and_one_inside_does_not() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(GUARD), {});
        const out = [];
        const t = (f) => { try { out.push(String(f())); } catch (x) { out.push(x.constructor.name); } };
        for (let k = 0; k < 3; k++) {
            t(() => e.load(65532)); t(() => e.load(65533)); t(() => e.load(-1));
            t(() => e.load_far(0)); t(() => e.store(70000, 5)); t(() => e.sum(65536)); t(() => e.sum(65537));
        }
        t(() => e.grow(1)); t(() => e.store(70000, 5)); t(() => e.load(70000));
        t(() => new Uint32Array(e.mem.buffer)[70000 / 4]); t(() => e.load(131069)); t(() => e.grow(10));
        out.join()";
    let once = "0,RuntimeError,RuntimeError,RuntimeError,RuntimeError,0,RuntimeError";
    let want = format!("{once},{once},{once},1,undefined,5,5,RuntimeError,-1");
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn a_view_of_a_guarded_memory_sees_its_bytes_across_growth() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(GUARD), {});
        let sum = 0;
        for (let round = 0; round < 3; round++) {
            const bytes = new Uint8Array(e.mem.buffer);
            for (let i = 0; i < bytes.length; i += 4096) bytes[i] = 1;
            for (let i = 0; i < bytes.length; i += 1) sum += bytes[i];
            e.grow(1);
        }
        String(sum) + ',' + String(e.sum(4 * 65536)) + ',' + String(new Uint8Array(e.mem.buffer).length)";
    // 16, 32 and 48 ones seen by the views. The memory's own sum over its four pages sees the 48
    // written, the fourth page grown after the last round.
    assert_eq!(run(&mut engine, source), "96,48,262144");
}

#[test]
fn a_shared_memory_is_guarded_too() {
    let mut engine = engine();
    // The same functions over an imported shared memory, (import "env" "mem" (memory 1 4 shared)).
    let source = "
        const m = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
        new Uint32Array(m.buffer)[10] = 42;
        String(m.buffer.byteLength) + ',' + String(new Uint32Array(m.buffer)[10]) + ',' + String(m.grow(1)) + ',' + String(m.buffer.byteLength)";
    assert_eq!(run(&mut engine, source), "65536,42,1,131072");
}

#[test]
fn a_dead_guarded_memory_gives_its_reservation_back() {
    let mut engine = engine();
    run(
        &mut engine,
        "for (let i = 0; i < 8; i++) new WebAssembly.Memory({ initial: 1, maximum: 2 });
         globalThis.kept = new WebAssembly.Memory({ initial: 1 });
         ''",
    );
    engine.collect_major();
    engine.collect_major();
    let counts = engine.wasm_store_counts();
    assert_eq!((counts.memories, counts.reservations), (1, 1), "{counts:?}");
}

#[test]
fn a_guarded_memory_counts_toward_a_major_by_what_it_grew_and_no_more() {
    // Each growth, and each change of the buffer's kind, wraps the same reservation in a new
    // buffer, which counts only by what it grew.
    // Not where the stress switches add the majors it counts.
    if [
        "ROCKJUMPER_GC_STRESS",
        "ROCKJUMPER_GC_STRESS_INCREMENTAL",
        "ROCKJUMPER_GC_STRESS_CONCURRENT",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some())
    {
        return;
    }
    let mut engine = engine();
    let before = engine.gc_stats().majors;
    run(
        &mut engine,
        "var memory = new WebAssembly.Memory({ initial: 1, maximum: 2000 });
         for (var i = 0; i < 1500; i++) memory.grow(1);
         String(memory.buffer.byteLength)",
    );
    let grown = engine.gc_stats().majors - before;
    assert!(grown <= 2, "{grown} majors for 1500 growths");
    let before = engine.gc_stats().majors;
    let answer = run(
        &mut engine,
        "var big = new WebAssembly.Memory({ initial: 1000, maximum: 2000 });
         for (var i = 0; i < 20; i++) { big.toResizableBuffer(); big.toFixedLengthBuffer(); }
         String(big.buffer.byteLength)",
    );
    assert_eq!(answer, String::from("65536000"));
    let changed = engine.gc_stats().majors - before;
    assert!(changed <= 1, "{changed} majors for 40 changes of kind");
}

#[test]
fn an_access_past_the_immediates_stores_and_traps_where_it_should() {
    let mut engine = engine();
    // Compiled at the first call, the accesses out of bounds fault in compiled code into its trap.
    assert_eq!(
        run(
            &mut engine,
            "var far = new WebAssembly.Instance(new WebAssembly.Module(FAR_OFFSETS)).exports;
             var trapped = function (f) {
                 try { f(); return false; } catch (e) { return e instanceof WebAssembly.RuntimeError; }
             };
             var ok = true;
             for (var i = 0; i < 20; i++) {
                 ok = ok && far.far(8, BigInt(i)) === BigInt(i)
                     && trapped(function () { far.far(70000, 1n); })
                     && trapped(function () { far.lane(-1); });
             }
             String(ok)",
        ),
        "true"
    );
}

#[test]
fn a_message_naming_unguarded_bytes_as_a_32_bit_memory_is_refused() {
    use rockjumper::host::{Graph, Node};
    let mut engine = engine();
    let memory = engine
        .eval("new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true })")
        .expect("a shared memory");
    let graph = engine.serialize(memory, &[]).expect("it serializes");
    // The same message with bytes a host made itself, no reservation the handler covers.
    let mut nodes = graph.nodes().to_vec();
    let mut swapped = false;
    for node in &mut nodes {
        if let Node::WasmMemory { memory, .. } = node {
            memory.bytes = std::sync::Arc::new(
                rockjumper::SharedCells::new(65536, 4 * 65536).expect("bytes of its own"),
            );
            swapped = true;
        }
    }
    assert!(swapped, "the message holds the memory");
    let forged = Graph::from_parts(nodes, graph.root(), graph.transfers().to_vec());
    let refused = engine.deserialize(forged).expect_err("refused");
    let name = engine.eval("(e) => e.name").expect("a reader");
    let name = engine
        .call(name, rockjumper::Value::UNDEFINED, &[refused])
        .expect("its name");
    assert_eq!(engine.to_rust_string(name).expect("text"), "TypeError");
    // The memory's own message still makes a memory over the same bytes.
    let made = engine.deserialize(graph).expect("the memory itself");
    let grow = engine.eval("(m) => m.grow(1)").expect("a grower");
    let grown = engine
        .call(grow, rockjumper::Value::UNDEFINED, &[made])
        .expect("it grows");
    assert_eq!(engine.to_rust_string(grown).expect("text"), "1");
}
