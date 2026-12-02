// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Evaluations that may change nothing existing before them.
//!
//! Each case as a side-effect-free evaluation answers it.

use std::cell::Cell;
use std::rc::Rc;

use rockjumper::{Api, Engine, Value};

/// What a stopped evaluation throws, as `String(error)` reads it.
const REFUSED: &str = "EvalError: Possible side-effect in debug-evaluate";

/// What a preview of `source` comes to, `String` of its value or its throw.
fn preview(engine: &mut Engine, source: &str) -> Result<String, String> {
    match engine.eval_without_side_effects(source) {
        Ok(value) => Ok(engine
            .to_rust_string(value)
            .unwrap_or_else(|_| "something unprintable".into())),
        Err(thrown) => Err(engine
            .to_rust_string(thrown)
            .unwrap_or_else(|_| "something unprintable".into())),
    }
}

/// What the page reads `source` as, outside any watch.
fn page(engine: &mut Engine, source: &str) -> String {
    let value = engine.eval(source).expect("the page's script");
    engine.to_rust_string(value).expect("a printable answer")
}

fn refused(engine: &mut Engine, source: &str) {
    assert_eq!(preview(engine, source), Err(REFUSED.into()), "{source}");
}

#[test]
fn a_preview_maps_an_array_and_writes_no_global() {
    let mut engine = Engine::new();
    let alerts = Rc::new(Cell::new(0));
    let seen = Rc::clone(&alerts);
    engine.define_host_function("alert", 1, move |_, _, _| {
        seen.set(seen.get() + 1);
        Ok(Value::UNDEFINED)
    });
    engine.eval("var window = globalThis").expect("a window");
    assert_eq!(
        preview(&mut engine, "[1,2].map(x => x * 2)"),
        Ok("2,4".into())
    );
    assert_eq!(
        preview(&mut engine, "JSON.stringify([1,2].map(x => x * 2))"),
        Ok("[2,4]".into())
    );
    refused(&mut engine, "window.y = 1");
    refused(&mut engine, "alert(1)");
    assert_eq!(page(&mut engine, "typeof y"), "undefined");
    assert_eq!(alerts.get(), 0, "alert was refused before it ran");
    // The engine runs on afterwards as before.
    assert_eq!(page(&mut engine, "window.y = 1; y"), "1");
    assert_eq!(preview(&mut engine, "y + 1"), Ok("2".into()));
}

#[test]
fn a_preview_writes_only_what_it_made() {
    let mut engine = Engine::new();
    engine
        .eval("var held = { a: 1 }; var list = [1, 2, 3]; let counter = 0; function inc() { return ++counter }")
        .expect("the page");
    assert_eq!(preview(&mut engine, "({}).a = 1"), Ok("1".into()));
    assert_eq!(
        preview(
            &mut engine,
            "(() => { const o = {}; o.x = 1; return o.x })()"
        ),
        Ok("1".into())
    );
    assert_eq!(preview(&mut engine, "[].push(1)"), Ok("1".into()));
    assert_eq!(
        preview(
            &mut engine,
            "(() => { let i = 0; const f = () => ++i; f(); return f() })()"
        ),
        Ok("2".into())
    );
    assert_eq!(
        preview(&mut engine, "(class { static x = 1 }).x"),
        Ok("1".into())
    );
    assert_eq!(
        preview(&mut engine, "{ let inner = 1; inner + 1 }"),
        Ok("2".into())
    );
    assert_eq!(
        preview(&mut engine, "held.a + list.length + counter"),
        Ok("4".into())
    );
    for source in [
        "held.a = 2",
        "held['a'] = 2",
        "held.a += 1",
        "delete held.a",
        "Object.setPrototypeOf(held, null)",
        "list.push(4)",
        "list[0] = 9",
        "inc()",
        "counter = 5",
        "let q = 1",
        "var q2 = 1",
        "q3 = 1",
        "class Q {}; 1",
        "function g() {}",
        "new Proxy(held, {}).a = 5",
    ] {
        refused(&mut engine, source);
    }
    assert_eq!(
        page(&mut engine, "JSON.stringify(held) + list + counter"),
        "{\"a\":1}1,2,30"
    );
    assert_eq!(
        page(
            &mut engine,
            "typeof q + typeof q2 + typeof q3 + typeof Q + typeof g"
        ),
        "undefinedundefinedundefinedundefinedundefined"
    );
}

#[test]
fn a_catch_does_not_swallow_a_refusal() {
    let mut engine = Engine::new();
    refused(
        &mut engine,
        "try { globalThis.y = 1 } catch (e) { 'caught' }",
    );
    refused(
        &mut engine,
        "(() => { try { globalThis.y = 1 } finally { return 'finally' } })()",
    );
    refused(
        &mut engine,
        "[1].map(() => { try { globalThis.y = 1 } catch { return 2 } })",
    );
    // An exception the expression throws is its own.
    assert_eq!(
        preview(&mut engine, "(() => { throw 1 })()"),
        Err("1".into())
    );
    assert_eq!(
        preview(&mut engine, "try { null.x } catch (e) { e.name }"),
        Ok("TypeError".into())
    );
}

#[test]
fn natives_say_what_they_change() {
    let mut engine = Engine::new();
    engine
        .eval("var held = { a: 1 }; var map = new Map([[1, 2]]); var re = /a/g; re.lastIndex = 1; var date = new Date(0)")
        .expect("the page");
    for (source, answer) in [
        ("Date.now() > 0", "true"),
        ("new Map().set(1, 2).size", "1"),
        ("map.get(1) + map.size", "3"),
        ("/a/g.test('a')", "true"),
        ("'abc'.replace(/b/, 'x')", "axc"),
        ("JSON.stringify(held)", "{\"a\":1}"),
        ("JSON.parse('[1]').length", "1"),
        ("Object.keys(held).join()", "a"),
        ("[3, 1, 2].sort().join()", "1,2,3"),
        ("[...[3, 1, 2]].toSorted().join()", "1,2,3"),
        ("Math.max(1, 2) + Math.floor(2.5)", "4"),
        ("String(Symbol('x').description)", "x"),
        ("(5n ** 2n).toString()", "25"),
        ("Array.from({ length: 3 }, (_, i) => i).join()", "0,1,2"),
        ("[1, 2, 3].values().next().value", "1"),
        ("new Date(0).setTime(5)", "5"),
        ("date.getTime()", "0"),
        ("new Error('e').message", "e"),
        ("(async () => 1)() instanceof Promise", "true"),
    ] {
        assert_eq!(preview(&mut engine, source), Ok(answer.into()), "{source}");
    }
    for source in [
        "Math.random()",
        "Symbol.for('k')",
        "Object.freeze({})",
        "Object.assign({}, held)",
        "Reflect.set({}, 'a', 1)",
        "map.set(3, 4)",
        "re.test('a')",
        "'aa'.replace(re, 'b')",
        "'aa'.split(re)",
        "date.setTime(5)",
        "Promise.resolve(1)",
        "new Promise(resolve => resolve(1))",
        "eval('1 + 1')",
        "new Function('return 1')",
        "(function* () { yield 1 })().next()",
        "new Uint8Array([1, 2]).fill(3)",
    ] {
        refused(&mut engine, source);
    }
    assert_eq!(
        page(
            &mut engine,
            "map.size + ',' + re.lastIndex + ',' + date.getTime()"
        ),
        "1,1,0"
    );
}

#[test]
fn a_preview_writes_through_no_view_and_no_proxy() {
    let mut engine = Engine::new();
    engine
        .eval("var buffer = new ArrayBuffer(4); var held = { a: 1 }")
        .expect("the page");
    refused(&mut engine, "new Uint8Array(buffer)[0] = 7");
    refused(&mut engine, "new DataView(buffer).setUint8(0, 7)");
    refused(&mut engine, "new Proxy(held, {}).a = 2");
    refused(
        &mut engine,
        "Reflect.defineProperty(new Proxy(held, {}), 'b', { value: 1 })",
    );
    assert_eq!(
        page(
            &mut engine,
            "new Uint8Array(buffer)[0] + ',' + held.a + ',' + ('b' in held)"
        ),
        "0,1,false"
    );
    // A view over a buffer it made is read, and made with its values, all the same.
    assert_eq!(
        preview(&mut engine, "new Uint8Array([1, 2]).map(x => x * 3).join()"),
        Ok("3,6".into())
    );
}

#[test]
fn a_preview_runs_no_job_and_queues_none() {
    let mut engine = Engine::new();
    engine.set_host_checkpoint(true);
    engine
        .eval("var ran = 0; Promise.resolve().then(() => { ran++ })")
        .expect("the page queues a job");
    assert_eq!(preview(&mut engine, "ran + 1"), Ok("1".into()));
    refused(
        &mut engine,
        "(async () => ({ then(resolve) { resolve(1) } }))()",
    );
    assert_eq!(page(&mut engine, "ran"), "0", "nothing ran it yet");
    engine.run_microtasks();
    assert_eq!(
        page(&mut engine, "ran"),
        "1",
        "the page's own job, and only that one"
    );
}

#[test]
fn a_host_function_runs_once_marked_free_of_side_effects() {
    let mut engine = Engine::new();
    let calls = Rc::new(Cell::new(0));
    let seen = Rc::clone(&calls);
    let title = engine.make_host_function("title", 0, move |engine, _, _| {
        seen.set(seen.get() + 1);
        Ok(engine.string_value("Page"))
    });
    let global = engine.global_object();
    let key = engine.key("title");
    engine.define_builtin(global, key, Value::from_object(title));
    refused(&mut engine, "title()");
    assert_eq!(calls.get(), 0);
    engine.mark_free_of_side_effects(title);
    assert_eq!(preview(&mut engine, "title() + '!'"), Ok("Page!".into()));
    assert_eq!(calls.get(), 1);
}

#[test]
fn a_compiled_function_of_the_page_is_watched_too() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine
        .eval("let counter = 0; function inc() { return ++counter } function square(x) { return x * x } for (let i = 0; i < 100; i++) { inc(); square(i) } counter = 0")
        .expect("the page, compiled");
    assert!(engine.jit_counters().entered > 0, "the page ran compiled");
    refused(&mut engine, "inc()");
    assert_eq!(preview(&mut engine, "square(12)"), Ok("144".into()));
    assert_eq!(page(&mut engine, "counter"), "0");
    assert_eq!(
        page(&mut engine, "inc()"),
        "1",
        "and compiled as before afterwards"
    );
}

#[test]
fn a_function_is_called_without_side_effects() {
    let mut engine = Engine::new();
    let object = engine
        .eval("var hits = 0; ({ get reads() { return 5 }, get writes() { return ++hits } })")
        .expect("an object");
    let getter_of = engine
        .eval("(o, name) => Object.getOwnPropertyDescriptor(o, name).get")
        .expect("a function");
    let name = engine.string_value("reads");
    let reads = engine
        .call(getter_of, Value::UNDEFINED, &[object, name])
        .expect("the getter");
    assert_eq!(
        engine.call_without_side_effects(reads, object, &[]),
        Ok(Value::int(5))
    );
    let name = engine.string_value("writes");
    let writes = engine
        .call(getter_of, Value::UNDEFINED, &[object, name])
        .expect("the getter");
    let thrown = engine
        .call_without_side_effects(writes, object, &[])
        .expect_err("it writes");
    assert_eq!(engine.to_rust_string(thrown).expect("a message"), REFUSED);
    assert_eq!(page(&mut engine, "hits"), "0");
}

#[test]
fn a_consoles_preview_in_repl_mode() {
    let mut engine = Engine::new();
    assert_eq!(
        engine
            .eval_repl_without_side_effects("1 + 1")
            .map(|value| value == Value::int(2)),
        Ok(true)
    );
    for source in ["let r = 1", "await 1", "1; await 0; 2"] {
        let thrown = engine
            .eval_repl_without_side_effects(source)
            .expect_err(source);
        assert_eq!(
            engine.to_rust_string(thrown).expect("a message"),
            REFUSED,
            "{source}"
        );
    }
    assert_eq!(page(&mut engine, "typeof r"), "undefined");
}

#[test]
fn a_preview_steps_only_the_iterators_it_opened() {
    let mut engine = Engine::new();
    engine
        .eval("var list = [1, 2, 3]; var map = new Map([[1, 'a'], [2, 'b']]); var it = list[Symbol.iterator](); it.next(); var entries = map.entries(); var letters = 'xyz'[Symbol.iterator](); function* count() { yield 1; yield 2 } var counting = count()")
        .expect("the page");
    for (source, answer) in [
        (
            "(() => { let s = 0; for (const x of list) s += x; return s })()",
            "6",
        ),
        ("[...list, ...map.keys(), ...'ab'].join()", "1,2,3,1,2,a,b"),
        (
            "(() => { const [a, ...rest] = list; return a + rest.length })()",
            "3",
        ),
        (
            "(() => { let s = ''; for (const [k, v] of map) s += k + v; return s })()",
            "1a2b",
        ),
        ("Array.from(map.values()).join()", "a,b"),
    ] {
        assert_eq!(preview(&mut engine, source), Ok(answer.into()), "{source}");
    }
    for source in [
        "[...it]",
        "(() => { for (const x of it) return x })()",
        "(() => { const [a] = it; return a })()",
        "it.next()",
        "[...entries]",
        "(() => { for (const e of entries) return e })()",
        "[...letters]",
        "[...counting]",
        "Array.from(it)",
    ] {
        refused(&mut engine, source);
    }
    assert_eq!(
        page(
            &mut engine,
            "[it.next().value, entries.next().value[0], letters.next().value, counting.next().value].join()"
        ),
        "2,1,x,1"
    );
}

#[test]
fn what_a_preview_makes_for_the_page_is_the_pages() {
    let mut engine = Engine::new();
    engine.eval("function f() {} var nf = new Intl.NumberFormat('en'); var collator = new Intl.Collator('en')").expect("the page");
    for source in [
        "f.prototype.x = 1",
        "(() => { const p = f.prototype; p.y = 1 })()",
        "nf.format.x = 1",
        "collator.compare.x = 1",
        "WebAssembly.JSTag.x = 1",
    ] {
        refused(&mut engine, source);
    }
    assert_eq!(
        preview(&mut engine, "typeof f.prototype + nf.format(1234.5)"),
        Ok("object1,234.5".into())
    );
    assert_eq!(
        page(
            &mut engine,
            "['x' in f.prototype, 'y' in f.prototype, 'x' in nf.format, 'x' in collator.compare, 'x' in WebAssembly.JSTag].join()"
        ),
        "false,false,false,false,false"
    );
}

#[test]
fn a_preview_leaves_the_legacy_regexp_statics_alone() {
    let mut engine = Engine::new();
    engine.eval("/(x)/.exec('x')").expect("the page's match");
    assert_eq!(
        preview(
            &mut engine,
            "/(a)/.test('a') + 'bab'.replace(/(a)/, '$1$1') + RegExp.$1"
        ),
        Ok("truebaaba".into())
    );
    assert_eq!(
        page(&mut engine, "RegExp.$1 + RegExp.lastMatch + RegExp.input"),
        "xxx"
    );
}

#[test]
fn a_refusal_inside_a_native_that_catches_is_still_a_refusal() {
    let mut engine = Engine::new();
    refused(&mut engine, "new Promise(() => { globalThis.y = 1 })");
    refused(
        &mut engine,
        "[1, 2].sort(() => { globalThis.y = 1; return 0 })",
    );
    assert_eq!(page(&mut engine, "typeof y"), "undefined");
}

#[test]
fn a_preview_terminated_by_the_host_leaves_the_pages_jobs() {
    let mut engine = Engine::new();
    engine.set_host_checkpoint(true);
    engine
        .eval("var ran = 0; Promise.resolve().then(() => { ran++ })")
        .expect("the page queues a job");
    let interrupt = engine.interrupt();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        interrupt.terminate();
    });
    let thrown = engine
        .eval_without_side_effects("while (true) {}")
        .expect_err("stopped");
    stopper.join().expect("the stopper");
    assert!(
        thrown.is_undefined() && engine.is_terminating(),
        "a termination, not a refusal"
    );
    engine.cancel_termination();
    assert_eq!(page(&mut engine, "ran"), "0");
    engine.run_microtasks();
    assert_eq!(
        page(&mut engine, "ran"),
        "1",
        "the page's job, kept through the preview's termination"
    );
}

#[test]
fn a_preview_runs_under_a_debugger_without_stopping() {
    let mut engine = Engine::new();
    let pauses = Rc::new(Cell::new(0));
    let seen = Rc::clone(&pauses);
    engine.attach_debugger(Box::new(move |_, _| {
        seen.set(seen.get() + 1);
        rockjumper::host::Resume::Continue
    }));
    engine.set_source_name("page.js");
    engine
        .eval("function twice(x) {\n  return x * 2;\n}")
        .expect("the page's script");
    engine.add_breakpoint("page.js", 2);
    engine.pause_on_exceptions(rockjumper::host::Exceptions::All);
    // Every statement carries a debugger's marker now, which a preview passes as it passes a no-op.
    assert_eq!(preview(&mut engine, "twice(21)"), Ok("42".into()));
    assert_eq!(preview(&mut engine, "debugger; 1 + 2"), Ok("3".into()));
    assert_eq!(
        preview(&mut engine, "try { null.x } catch { 'caught' }"),
        Ok("caught".into())
    );
    refused(&mut engine, "globalThis.y = 1");
    assert_eq!(pauses.get(), 0, "no preview stopped");
    // The page's own run stops where it was asked to.
    assert_eq!(page(&mut engine, "twice(2)"), "4");
    assert_eq!(pauses.get(), 1, "the breakpoint stopped the page's call");
}
