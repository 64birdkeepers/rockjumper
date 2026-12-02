// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly threads, a shared memory and a module sent to an agent on another thread.
//!
//! Real atomics on both sides, waits one side wakes on the other, and growth the other side sees.

use std::sync::mpsc;

use rockjumper::{Api, Engine, Value};

/// A section, its id, then its contents with their length in front.
fn section(id: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![id];
    leb(&mut out, contents.len() as u32);
    out.extend_from_slice(contents);
    out
}

/// An unsigned LEB128.
fn leb(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// A body, its locals and code, with their length in front.
fn body(locals: &[u8], code: &[u8]) -> Vec<u8> {
    let mut inner = locals.to_vec();
    inner.extend_from_slice(code);
    let mut out = Vec::new();
    leb(&mut out, inner.len() as u32);
    out.extend(inner);
    out
}

/// ```wat
/// (module
///   (import "env" "memory" (memory 1 4 shared))
///   (func (export "add") (param $at i32) (param $n i32) (result i32) (local $i i32)
///     (loop $again
///       (drop (i32.atomic.rmw.add (local.get $at) (i32.const 1)))
///       (br_if $again (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (local.get $n))))
///     (memory.atomic.notify (local.get $at) (i32.const 1)))
///   (func (export "wait") (param $at i32) (param $expected i32) (result i32)
///     (memory.atomic.wait32 (local.get $at) (local.get $expected) (i64.const -1)))
///   (func (export "grow") (param i32) (result i32) (memory.grow (local.get 0)))
///   (func (export "size") (result i32) (memory.size)))
/// ```
fn module() -> Vec<u8> {
    let mut bytes = vec![0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    bytes.extend(section(
        1,
        &[
            3, 0x60, 2, 0x7f, 0x7f, 1, 0x7f, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7f,
        ],
    ));
    bytes.extend(section(
        2,
        &[
            1, 3, b'e', b'n', b'v', 6, b'm', b'e', b'm', b'o', b'r', b'y', 2, 3, 1, 4,
        ],
    ));
    bytes.extend(section(3, &[4, 0, 0, 1, 2]));
    let mut exports = vec![4];
    for (name, index) in [("add", 0u8), ("wait", 1), ("grow", 2), ("size", 3)] {
        exports.push(name.len() as u8);
        exports.extend_from_slice(name.as_bytes());
        exports.extend([0, index]);
    }
    bytes.extend(section(7, &exports));
    let mut code = vec![4];
    code.extend(body(
        &[1, 1, 0x7f],
        &[
            0x03, 0x40, // loop
            0x20, 0x00, 0x41, 0x01, 0xfe, 0x1e, 0x02, 0x00,
            0x1a, // drop (i32.atomic.rmw.add at 1)
            0x20, 0x02, 0x41, 0x01, 0x6a, 0x22, 0x02, // local.tee $i (i + 1)
            0x20, 0x01, 0x49, 0x0d, 0x00, // br_if (i < n)
            0x0b, // end
            0x20, 0x00, 0x41, 0x01, 0xfe, 0x00, 0x02, 0x00, // memory.atomic.notify at 1
            0x0b,
        ],
    ));
    code.extend(body(
        &[0],
        &[
            0x20, 0x00, 0x20, 0x01, 0x42, 0x7f, 0xfe, 0x01, 0x02, 0x00, 0x0b,
        ],
    ));
    code.extend(body(&[0], &[0x20, 0x00, 0x40, 0x00, 0x0b]));
    code.extend(body(&[0], &[0x3f, 0x00, 0x0b]));
    bytes.extend(section(10, &code));
    bytes
}

/// An engine in `cluster` that may block, with the module's bytes as `BYTES`.
fn agent(cluster: &std::sync::Arc<std::sync::atomic::AtomicU64>) -> Engine {
    let mut engine = Engine::new();
    engine.join_cluster(cluster);
    engine.set_can_block(true);
    engine.set_waits_for_others(true);
    let bytes = engine.new_array_buffer(module());
    let global = engine.global_object();
    let key = engine.key("BYTES");
    engine.define_builtin(global, key, bytes);
    engine
}

/// Runs `source`, failing the test with what it threw.
fn run(engine: &mut Engine, source: &str) -> Value {
    match engine.eval(source) {
        Ok(value) => value,
        Err(thrown) => {
            let text = engine
                .to_rust_string(thrown)
                .unwrap_or_else(|_| "something unprintable".into());
            panic!("`{source}` threw {text}");
        }
    }
}

fn text(engine: &mut Engine, source: &str) -> String {
    let value = run(engine, source);
    engine.to_rust_string(value).expect("a printable result")
}

#[test]
fn a_shared_memory_and_its_module_work_across_threads() {
    const ROUNDS: u32 = 20_000;
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut main = agent(&cluster);
    run(
        &mut main,
        "var memory = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
         var module = new WebAssembly.Module(BYTES);
         var exports = new WebAssembly.Instance(module, { env: { memory } }).exports;
         var before = memory.buffer;
         if (!(before instanceof SharedArrayBuffer) || !Object.isFrozen(before)) throw new Error('not a frozen SAB');",
    );
    let message = run(&mut main, "({ module, memory, buffer: memory.buffer })");
    let graph = main
        .serialize(message, &[])
        .expect("a module and a shared memory can be sent");

    let (done_tx, done_rx) = mpsc::channel::<String>();
    let theirs = std::sync::Arc::clone(&cluster);
    let worker = std::thread::spawn(move || {
        let mut engine = agent(&theirs);
        let message = engine.deserialize(graph).expect("it arrives");
        let global = engine.global_object();
        let key = engine.key("message");
        engine.define_builtin(global, key, message);
        let answer = text(
            &mut engine,
            &format!(
                "var {{ module, memory, buffer }} = message;
                 if (memory.buffer !== buffer) throw new Error('the memory and its buffer were parted');
                 var exports = new WebAssembly.Instance(module, {{ env: {{ memory }} }}).exports;
                 exports.add(0, {ROUNDS});
                 // Waits until the main agent says go, through the same list JavaScript's
                 // Atomics.wait would be on.
                 var waited = exports.wait(16, 0);
                 exports.grow(1);
                 `${{waited}} ${{exports.size()}}`"
            ),
        );
        done_tx.send(answer).expect("the test waits for the answer");
    });

    // Both agents add to one word at once. No addition may be lost.
    run(&mut main, &format!("exports.add(0, {ROUNDS})"));
    // Then wake the worker, a store and a notify on a view of the shared buffer, from JavaScript.
    std::thread::sleep(std::time::Duration::from_millis(50));
    run(
        &mut main,
        "var view = new Int32Array(memory.buffer); Atomics.store(view, 4, 1); Atomics.notify(view, 4)",
    );
    let answer = done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the worker finished");
    worker.join().expect("the worker ended cleanly");

    // Woken ("0"), or the store came first ("1"). The memory grew by a page either way.
    assert!(answer == "0 2" || answer == "1 2", "{answer}");
    assert_eq!(
        text(
            &mut main,
            "String(Atomics.load(new Int32Array(memory.buffer), 0))"
        ),
        (2 * ROUNDS).to_string()
    );
    // The worker's growth, wasm sees two pages, the buffer handed out before keeps its length, and
    // the next one has the new length.
    assert_eq!(
        text(
            &mut main,
            "`${exports.size()} ${before.byteLength} ${memory.buffer.byteLength} ${memory.buffer === before}`"
        ),
        "2 65536 131072 false"
    );
}

#[test]
fn a_wait_on_unshared_memory_or_a_blocked_agent_traps() {
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut engine = agent(&cluster);
    run(
        &mut engine,
        "var memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
         var exports = new WebAssembly.Instance(new WebAssembly.Module(BYTES), { env: { memory } }).exports;",
    );
    // A value that already differs answers at once, without blocking.
    assert_eq!(text(&mut engine, "String(exports.wait(0, 7))"), "1");
    // An agent that may not block, a browser's window, traps rather than stopping its thread.
    engine.set_can_block(false);
    assert_eq!(
        text(
            &mut engine,
            "try { exports.wait(0, 0); 'no trap' } catch (e) { `${e.constructor.name}: ${e.message}` }"
        ),
        "RuntimeError: Atomics.wait cannot be called in this context"
    );
    // A misaligned atomic access traps.
    assert_eq!(
        text(
            &mut engine,
            "try { exports.add(2, 1); 'no trap' } catch (e) { e.message }"
        ),
        "operation does not support unaligned accesses"
    );
}

#[test]
fn an_entry_keeps_its_object_through_a_minor_collection() {
    // A minor collection must trace a memory's object, not only its buffer, or a later major one
    // reaching it through `toResizableBuffer` traces a freed cell.
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut engine = agent(&cluster);
    let answer = text(
        &mut engine,
        "var kept = [];
         for (let i = 0; i < 2000; i += 1) {
           const buffer = (() => new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true }).toResizableBuffer())();
           new Uint8Array(buffer)[0] = i & 255;
           const garbage = [];
           for (let j = 0; j < 2000; j += 1) garbage.push(j);
           if (i % 50 === 0) kept.push(buffer);
         }
         kept.map((buffer) => new Uint8Array(buffer)[0]).join()",
    );
    let expected: Vec<String> = (0..2000)
        .step_by(50)
        .map(|i: u32| (i & 255).to_string())
        .collect();
    assert_eq!(answer, expected.join(","));
}

/// ```wat
/// (module
///   (import "env" "memory" (memory 1 1 shared))
///   (func (export "wait_now") (param $at i32) (param $expected i32) (result i32)
///     (memory.atomic.wait32 (local.get $at) (local.get $expected) (i64.const 0))))
/// ```
fn waiting_now() -> Vec<u8> {
    let mut bytes = vec![0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    bytes.extend(section(1, &[1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]));
    bytes.extend(section(
        2,
        &[
            1, 3, b'e', b'n', b'v', 6, b'm', b'e', b'm', b'o', b'r', b'y', 2, 3, 1, 1,
        ],
    ));
    bytes.extend(section(3, &[1, 0]));
    let mut exports = vec![1, 8];
    exports.extend_from_slice(b"wait_now");
    exports.extend([0, 0]);
    bytes.extend(section(7, &exports));
    let mut code = vec![1];
    code.extend(body(
        &[0],
        &[
            0x20, 0x00, 0x20, 0x01, 0x42, 0x00, 0xfe, 0x01, 0x02, 0x00, 0x0b,
        ],
    ));
    bytes.extend(section(10, &code));
    bytes
}

#[test]
fn as_many_waits_answer_woken_as_the_notifies_counted() {
    // A wait whose time ran out while a `notify` on another thread took it off the list was woken,
    // since that `notify` counted it. Waits that time out at once, or nearly, against a thread that
    // notifies without pause. Every one a notify counted must answer woken, from JavaScript's
    // `wait` and `waitAsync` and from wasm's `memory.atomic.wait32`.
    let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut main = agent(&cluster);
    let bytes = main.new_array_buffer(waiting_now());
    let global = main.global_object();
    let key = main.key("NOW");
    main.define_builtin(global, key, bytes);
    run(
        &mut main,
        "var memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
         var cells = new Int32Array(memory.buffer);
         var exports = new WebAssembly.Instance(new WebAssembly.Module(NOW), { env: { memory } }).exports;
         var woken = 0;",
    );
    let buffer = run(&mut main, "memory.buffer");
    let graph = main
        .serialize(buffer, &[])
        .expect("a shared buffer can be sent");
    let theirs = std::sync::Arc::clone(&cluster);
    let notifier = std::thread::spawn(move || {
        let mut engine = agent(&theirs);
        let buffer = engine.deserialize(graph).expect("it arrives");
        let global = engine.global_object();
        let key = engine.key("buffer");
        engine.define_builtin(global, key, buffer);
        text(
            &mut engine,
            "var cells = new Int32Array(buffer);
             var counted = 0;
             Atomics.store(cells, 2, 1);
             while (Atomics.load(cells, 1) === 0) counted += Atomics.notify(cells, 0);
             String(counted)",
        )
    });
    run(&mut main, "while (Atomics.load(cells, 2) === 0) {}");
    run(
        &mut main,
        "for (let i = 0; i < 300000; i++) if (Atomics.wait(cells, 0, 0, 0) === 'ok') woken++;
         for (let i = 0; i < 300000; i++) if (exports.wait_now(0, 0) === 0) woken++;",
    );
    for _ in 0..1000 {
        run(
            &mut main,
            "for (let i = 0; i < 200; i++) {
               const wait = Atomics.waitAsync(cells, 0, 0, 0.001 * (i % 5));
               if (wait.async) wait.value.then((answer) => { if (answer === 'ok') woken++; });
             }",
        );
        main.run_jobs();
    }
    run(&mut main, "Atomics.store(cells, 1, 1)");
    let counted = notifier.join().expect("the notifier ended cleanly");
    assert_eq!(text(&mut main, "String(woken)"), counted);
}

#[test]
fn a_host_stops_an_agent_blocked_in_a_wait_with_no_end() {
    // A blocked wait reaches no safepoint, so it looks at the interrupt itself, JavaScript's and
    // wasm's alike.
    // JavaScript's wait ends the program where it stopped, wasm's answers and the body's next check
    // of the stop word does.
    for (source, stopped_there) in [
        ("Atomics.wait(new Int32Array(memory.buffer), 0, 0)", true),
        ("exports.wait(0, 0)", false),
    ] {
        let cluster = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let theirs = std::sync::Arc::clone(&cluster);
        let (handle_tx, handle_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut engine = agent(&theirs);
            handle_tx
                .send(engine.interrupt())
                .expect("the test waits for the handle");
            run(
                &mut engine,
                "var memory = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
                 var exports = new WebAssembly.Instance(new WebAssembly.Module(BYTES), { env: { memory } }).exports;",
            );
            let ended = engine.eval(source).is_err();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a test that gave up waiting has no receiver left"
            )]
            let _ = done_tx.send(ended);
        });
        let interrupt = handle_rx.recv().expect("the agent started");
        // Long enough for the agent to be parked in its wait.
        std::thread::sleep(std::time::Duration::from_millis(300));
        interrupt.terminate();
        let ended = done_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("`{source}` did not hear the host stop it"));
        if stopped_there {
            assert!(ended, "`{source}` was stopped where it waited");
        }
    }
}
