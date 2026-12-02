// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! JavaScript Promise Integration (`src/wasm/jspi.rs`), suspending and resuming wasm.
//!
//! `WebAssembly.promising` runs wasm that a `WebAssembly.Suspending` import may stop, and the
//! import's promise resumes it.
//!
//! The module is assembled here, function by function, so that each test says what its wasm does.

use rockjumper::{Api, Engine, Value};

// A module assembler, as small as these tests need.

const I32: u8 = 0x7f;
const EXTERNREF: u8 = 0x6f;

fn leb(mut value: u32) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = leb(items.len() as u32);
    for item in items {
        out.extend_from_slice(item);
    }
    out
}

fn section(id: u8, payload: Vec<u8>) -> Vec<u8> {
    let mut out = vec![id];
    out.extend(leb(payload.len() as u32));
    out.extend(payload);
    out
}

fn name(text: &str) -> Vec<u8> {
    let mut out = leb(text.len() as u32);
    out.extend_from_slice(text.as_bytes());
    out
}

fn func_type(params: &[u8], results: &[u8]) -> Vec<u8> {
    let mut out = vec![0x60];
    out.extend(leb(params.len() as u32));
    out.extend_from_slice(params);
    out.extend(leb(results.len() as u32));
    out.extend_from_slice(results);
    out
}

fn body(code: &[u8]) -> Vec<u8> {
    let mut inner = vec![0];
    inner.extend_from_slice(code);
    inner.push(0x0b);
    let mut out = leb(inner.len() as u32);
    out.extend(inner);
    out
}

/// The module every test uses.
///
/// It imports `m.wait () -> i32` (function 0) and `m.pair () -> (i32, i32)` (function 1), with a
/// mutable global `g` and a memory holding 7 at address 0.
///
/// ```wat
/// (func $run (export "run") (result i32)         call $wait  global.set $g  global.get $g  i32.const 1  i32.add)
/// (func (export "caught") (result i32)           block  try_table (catch_all 0)  call $wait drop  i32.const 1 return  end  end  i32.const 2)
/// (func (export "tail") (result i32)             return_call $wait)
/// (func (export "trap") (result i32)             call $wait  drop  unreachable)
/// (func (export "direct") (result i32)           call $wait)
/// (func (export "mem") (result i32)              call $wait  drop  i32.const 0  i32.load8_u)
/// (func (export "ext") (param externref) (result externref)   call $wait  drop  local.get 0)
/// (func (export "pairs") (result i32 i32)        call $pair)
/// (func (export "twice") (result i32)            call $wait  call $wait  i32.add)
/// (export "w" (func $wait))
/// ```
fn module() -> Vec<u8> {
    let types = section(
        1,
        list(&[
            func_type(&[], &[I32]),
            func_type(&[EXTERNREF], &[EXTERNREF]),
            func_type(&[], &[I32, I32]),
        ]),
    );
    let imports = section(
        2,
        list(&[
            [name("m"), name("wait"), vec![0, 0]].concat(),
            [name("m"), name("pair"), vec![0, 2]].concat(),
        ]),
    );
    let functions = section(
        3,
        list(&[
            vec![0],
            vec![0],
            vec![0],
            vec![0],
            vec![0],
            vec![0],
            vec![1],
            vec![2],
            vec![0],
        ]),
    );
    let memory = section(5, vec![1, 0, 1]);
    let global = section(6, list(&[vec![I32, 1, 0x41, 7, 0x0b]]));
    let exports = section(
        7,
        list(&[
            [name("g"), vec![3, 0]].concat(),
            [name("memory"), vec![2, 0]].concat(),
            [name("w"), vec![0, 0]].concat(),
            [name("run"), vec![0, 2]].concat(),
            [name("caught"), vec![0, 3]].concat(),
            [name("tail"), vec![0, 4]].concat(),
            [name("trap"), vec![0, 5]].concat(),
            [name("direct"), vec![0, 6]].concat(),
            [name("mem"), vec![0, 7]].concat(),
            [name("ext"), vec![0, 8]].concat(),
            [name("pairs"), vec![0, 9]].concat(),
            [name("twice"), vec![0, 10]].concat(),
        ]),
    );
    let code = section(
        10,
        list(&[
            body(&[0x10, 0, 0x24, 0, 0x23, 0, 0x41, 1, 0x6a]),
            body(&[
                0x02, 0x40, 0x1f, 0x40, 1, 0x02, 0, 0x10, 0, 0x1a, 0x41, 1, 0x0f, 0x0b, 0x0b, 0x41,
                2,
            ]),
            body(&[0x12, 0]),
            body(&[0x10, 0, 0x1a, 0x00]),
            body(&[0x10, 0]),
            body(&[0x10, 0, 0x1a, 0x41, 0, 0x2d, 0, 0]),
            body(&[0x10, 0, 0x1a, 0x20, 0]),
            body(&[0x10, 1]),
            body(&[0x10, 0, 0x10, 0, 0x6a]),
        ]),
    );
    let data = section(11, list(&[vec![0, 0x41, 0, 0x0b, 1, 7]]));
    let mut out = vec![0, 0x61, 0x73, 0x6d, 1, 0, 0, 0];
    for part in [
        types, imports, functions, memory, global, exports, code, data,
    ] {
        out.extend(part);
    }
    out
}

// The harness.

/// An engine with the module's bytes as `BYTES` and `gc()` a full collection.
///
/// And `out`, a list the tests note what they saw in.
fn engine() -> Engine {
    let mut engine = Engine::new();
    let bytes = engine.new_array_buffer(module());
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
    run(
        &mut engine,
        "globalThis.out = []; globalThis.make = (imports) => new WebAssembly.Instance(new WebAssembly.Module(BYTES), { m: imports }); 0",
    );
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

/// Runs `source`, lets every promise it started settle, and answers what it wrote to `out`.
fn written(source: &str) -> String {
    let mut engine = engine();
    run(&mut engine, source);
    engine.run_microtasks();
    run(&mut engine, "out.join('|')")
}

// The tests.

#[test]
fn a_run_stops_at_the_import_and_goes_on_with_the_value_of_its_promise() {
    // The run has not gone on when the call answers, and the global it writes after the import is
    // still what it was (7). A turn later it has the value the promise was fulfilled with.
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(41)), pair: () => 0 });
         const p = WebAssembly.promising(i.exports.run)();
         out.push(p instanceof Promise, i.exports.g.value);
         p.then(v => out.push('resolved', v, i.exports.g.value));",
    );
    assert_eq!(seen, "true|7|resolved|42|41");
}

#[test]
fn an_answer_that_is_no_promise_suspends_the_run_all_the_same() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => 5), pair: () => 0 });
         const p = WebAssembly.promising(i.exports.run)();
         out.push(i.exports.g.value);
         p.then(v => out.push(v, i.exports.g.value));",
    );
    assert_eq!(seen, "7|6|5");
}

#[test]
fn a_rejection_is_thrown_at_the_call_where_the_wasm_may_catch_it() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.reject(new Error('no'))), pair: () => 0 });
         WebAssembly.promising(i.exports.caught)().then(v => out.push('caught', v));
         WebAssembly.promising(i.exports.run)().then(v => out.push('fulfilled', v), e => out.push('rejected', e.message));",
    );
    assert_eq!(seen, "caught|2|rejected|no");
}

#[test]
fn a_trap_after_the_resumption_rejects_the_promise_with_a_runtime_error() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(1)), pair: () => 0 });
         WebAssembly.promising(i.exports.trap)().then(null, e => out.push(e instanceof WebAssembly.RuntimeError, e.message));",
    );
    assert_eq!(seen, "true|unreachable");
}

#[test]
fn a_tail_call_of_the_import_is_a_return_when_it_is_answered() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(9)), pair: () => 0 });
         WebAssembly.promising(i.exports.tail)().then(v => out.push(v));
         const j = make({ wait: new WebAssembly.Suspending(() => Promise.reject('late')), pair: () => 0 });
         WebAssembly.promising(j.exports.tail)().then(null, e => out.push('rejected', e));",
    );
    assert_eq!(seen, "9|rejected|late");
}

#[test]
fn an_imported_function_that_was_exported_can_be_promised() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(3)), pair: () => 0 });
         WebAssembly.promising(i.exports.w)().then(v => out.push('suspending', v));
         const j = make({ wait: () => 4, pair: () => 0 });
         WebAssembly.promising(j.exports.w)().then(v => out.push('plain', v));",
    );
    assert_eq!(seen, "plain|4|suspending|3");
}

#[test]
fn results_and_references_survive_the_wait() {
    let seen = written(
        "const i = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(0)),
                         pair: new WebAssembly.Suspending(() => Promise.resolve([10, 20])) });
         const marker = { marker: 1 };
         WebAssembly.promising(i.exports.ext)(marker).then(v => out.push(v === marker));
         WebAssembly.promising(i.exports.pairs)().then(v => out.push(v.join(',')));
         WebAssembly.promising(i.exports.mem)().then(v => out.push(v));",
    );
    assert_eq!(seen, "true|10,20|7");
}

#[test]
fn a_run_that_waits_keeps_its_instance_alive_through_a_collection() {
    // Nothing but the runs holds the instance, its memory and the object a frame refers to.
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.resolvers = [];
         (() => {
           const i = make({ wait: new WebAssembly.Suspending(() => new Promise(r => resolvers.push(r))), pair: () => 0 });
           WebAssembly.promising(i.exports.mem)().then(v => out.push('mem', v));
           WebAssembly.promising(i.exports.ext)({ marker: 2 }).then(v => out.push('ext', v.marker));
         })(); 0",
    );
    engine.run_microtasks();
    engine.collect_major();
    engine.collect_major();
    run(&mut engine, "resolvers.forEach(resolve => resolve(0)); 0");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "out.join('|')"), "mem|7|ext|2");
}

#[test]
fn a_run_that_began_above_other_references_resumes_where_the_stack_has_none() {
    // An outer plain run holds a reference while a promising run starts above it, resuming after
    // the outer is gone and finding its locals where they now are.
    let seen = written(
        "let inner;
         const j = make({ wait: new WebAssembly.Suspending(() => Promise.resolve(0)), pair: () => 0 });
         const i = make({ wait: () => { inner = WebAssembly.promising(j.exports.ext)({ marker: 'inner' }); return 1; }, pair: () => 0 });
         out.push(i.exports.ext({ marker: 'outer' }).marker);
         inner.then(v => out.push(v.marker));",
    );
    assert_eq!(seen, "outer|inner");
}

#[test]
fn nothing_suspends_where_javascript_is_in_the_way() {
    // An import that is no `Suspending` and calls an export of its own, the import it reaches may
    // not suspend, and says so before its JavaScript runs.
    let seen = written(
        "let ran = 0;
         const i = make({ wait: new WebAssembly.Suspending(() => { ran++; return Promise.resolve(1); }), pair: () => 0 });
         try { i.exports.direct(); } catch (e) { out.push(e instanceof WebAssembly.SuspendError, e.message); }
         const j = make({ wait: new WebAssembly.Suspending(() => { ran++; return Promise.resolve(1); }), pair: () => 0 });
         const k = make({ wait: () => { try { j.exports.direct(); } catch (e) { out.push(e.message); throw e; } }, pair: () => 0 });
         WebAssembly.promising(k.exports.direct)().then(null, e => out.push('rejected', e instanceof WebAssembly.SuspendError));
         out.push(ran);",
    );
    assert_eq!(
        seen,
        "true|trying to suspend without WebAssembly.promising|trying to suspend JS frames|0|rejected|true"
    );
}

#[test]
fn the_wrappers_say_what_they_are_given() {
    let seen = written(
        "const i = make({ wait: () => 0, pair: () => 0 });
         const say = (f) => { try { f(); } catch (e) { out.push(e.constructor.name + ': ' + e.message); } };
         say(() => WebAssembly.promising({}));
         say(() => WebAssembly.promising(() => {}));
         say(() => WebAssembly.Suspending(() => {}));
         say(() => new WebAssembly.Suspending({}));
         say(() => new WebAssembly.Suspending(i.exports.run));
         out.push(Object.prototype.toString.call(new WebAssembly.Suspending(() => {})), WebAssembly.promising(i.exports.run).length);",
    );
    assert_eq!(
        seen,
        "TypeError: WebAssembly.promising(): Argument 0 must be a function|\
         TypeError: WebAssembly.promising(): Argument 0 must be a WebAssembly exported function|\
         TypeError: WebAssembly.Suspending(): WebAssembly.Suspending must be invoked with 'new'|\
         TypeError: WebAssembly.Suspending(): Argument 0 must be a function|\
         TypeError: WebAssembly.Suspending(): Argument 0 must not be a WebAssembly function|\
         [object WebAssembly.Suspending]|0"
    );
}

#[test]
fn two_runs_that_wait_resume_in_the_order_their_promises_settle() {
    let seen = written(
        "const waiting = [];
         const i = make({ wait: new WebAssembly.Suspending(() => new Promise(r => waiting.push(r))), pair: () => 0 });
         const run = WebAssembly.promising(i.exports.run);
         run().then(v => out.push('first', v));
         run().then(v => out.push('second', v));
         waiting[1](20);
         waiting[0](10);",
    );
    assert_eq!(seen, "second|21|first|11");
}

#[test]
fn a_run_started_while_another_resumes_waits_in_a_slot_of_its_own() {
    // The first wait's answer converts by `valueOf`, which starts a second run while the first is
    // being resumed. That run waited in the first one's slot, which the first took back when it
    // waited again. The second never ended, and the first went on with the second's answer.
    let mut engine = engine();
    run(
        &mut engine,
        "globalThis.answers = [];
         const i = make({ wait: new WebAssembly.Suspending(() => new Promise(r => answers.push(r))), pair: () => 0 });
         WebAssembly.promising(i.exports.twice)().then(v => out.push('twice', v));
         answers[0]({ valueOf() { WebAssembly.promising(i.exports.run)().then(v => out.push('run', v)); return 10; } });
         0",
    );
    engine.run_microtasks();
    run(&mut engine, "answers[1](100); 0");
    engine.run_microtasks();
    run(&mut engine, "answers[2](1000); 0");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "out.join('|')"), "run|101|twice|1010");
}

#[test]
fn a_host_told_of_a_late_handler_may_collect_while_a_run_parks() {
    // A run waiting on a promise that was rejected and reported hands the promise its reactions,
    // and the host hears that it is handled now, and collects. The reaction for the rejection was
    // held by nothing but a local then, and the run resumed through a dead function.
    let mut engine = engine();
    engine.set_on_rejection(Box::new(|engine, rejection| {
        if let rockjumper::host::Rejection::HandlerAdded { .. } = rejection {
            engine.collect_major();
        }
    }));
    run(
        &mut engine,
        "globalThis.late = Promise.reject(new Error('late')); 0",
    );
    engine.run_microtasks();
    run(
        &mut engine,
        "const i = make({ wait: new WebAssembly.Suspending(() => late), pair: () => 0 });
         WebAssembly.promising(i.exports.caught)().then(v => out.push('caught', v), e => out.push('rejected', e));
         // What the collection freed is made again.
         for (let n = 0; n < 1000; n++) out.push({});
         out.length = 0;
         0",
    );
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "out.join('|')"), "caught|2");
}

#[test]
fn a_promising_function_keeps_the_export_it_calls_alive() {
    // It held the export's index in the store and nothing else, so a collection freed the export
    // and its instance, and it called whatever function another instance put in that slot next.
    let seen = written(
        "const run = WebAssembly.promising(make({ wait: new WebAssembly.Suspending(() => 7), pair: () => 0 }).exports.direct);
         gc(); gc();
         const others = [];
         for (let n = 0; n < 4; n++) others.push(make({ wait: () => 0, pair: () => 0 }));
         run().then(v => out.push('direct', v), e => out.push('threw', e));",
    );
    assert_eq!(seen, "direct|7");
}

#[test]
fn a_run_that_waits_is_held_while_the_store_is_a_collection_s_root() {
    // A minor collection, and a major one while other wasm runs, take the store whole as a root,
    // the waiting runs with it, a young object only a run's local holds among what they keep.
    let mut engine = engine();
    engine.host_function("minor", 0, |engine, _, _| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
    run(
        &mut engine,
        "globalThis.resolvers = [];
         (() => {
           const i = make({ wait: new WebAssembly.Suspending(() => new Promise(r => resolvers.push(r))), pair: () => { gc(); return [0, 0]; } });
           WebAssembly.promising(i.exports.ext)({ marker: 'young' }).then(v => out.push(v.marker));
           minor();
           WebAssembly.promising(i.exports.ext)({ marker: 'inside' }).then(v => out.push(v.marker));
           i.exports.pairs();
         })();
         for (let n = 0; n < 10000; n++) out.push({});
         out.length = 0;
         0",
    );
    run(&mut engine, "resolvers.forEach(resolve => resolve(0)); 0");
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "out.join('|')"), "young|inside");
}
