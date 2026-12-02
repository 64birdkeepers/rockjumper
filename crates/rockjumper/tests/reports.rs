// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Errors, jobs, agents and code from text, as a browser hosts them.
//!
//! Uncaught exceptions reported with where they came from, the host's say over when cleanups run
//! and whether a thread may block, a waker for `Atomics.waitAsync`, a code generation policy per
//! realm, and event handler scopes.

use std::cell::RefCell;
use std::rc::Rc;

use rockjumper::host::{CodeKind, ErrorReport};
use rockjumper::{Api, Attributes, Engine, Origin, Property, Value};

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

/// The text of what `source` threw.
fn threw(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source) {
        Ok(_) => panic!("`{source}` did not throw"),
        Err(thrown) => {
            let key = engine.key("message");
            let message = engine.get_on_value(thrown, key).unwrap_or(Value::UNDEFINED);
            let key = engine.key("name");
            let name = engine.get_on_value(thrown, key).unwrap_or(Value::UNDEFINED);
            let name = engine.to_rust_string(name).unwrap_or_default();
            let message = engine.to_rust_string(message).unwrap_or_default();
            format!("{name}: {message}")
        }
    }
}

/// Every report the hook was handed.
type Reports = Rc<RefCell<Vec<ErrorReport>>>;

fn reporting() -> (Engine, Reports) {
    let mut engine = Engine::new();
    let reports: Reports = Rc::default();
    let log = Rc::clone(&reports);
    engine.set_on_uncaught(Box::new(move |_, report| {
        log.borrow_mut().push(report.clone());
    }));
    // `queueMicrotask`, as a browser defines it, reports a job's uncaught exception, while a
    // throwing promise reaction rejects its promise instead.
    engine.define_host_function("queueMicrotask", 1, |engine, _, args| {
        engine.enqueue_microtask(
            args.first().copied().unwrap_or(Value::UNDEFINED),
            Vec::new(),
        );
        Ok(Value::UNDEFINED)
    });
    (engine, reports)
}

#[test]
fn an_exception_in_a_job_is_reported_with_where_it_was_made() {
    let (mut engine, reports) = reporting();
    engine.set_source_name("https://example.com/app.js");
    engine.set_source_origin(Origin {
        host: 5,
        muted: false,
    });
    run(
        &mut engine,
        "queueMicrotask(() => {\n  undefinedFunction();\n}); 'queued'",
    );
    engine.run_microtasks();
    let reports = reports.borrow();
    assert_eq!(reports.len(), 1, "one report: {reports:?}");
    let report = &reports[0];
    assert!(
        report.message.starts_with("ReferenceError: "),
        "{}",
        report.message
    );
    assert_eq!(
        (report.file.as_str(), report.line),
        ("https://example.com/app.js", 2)
    );
    assert!(report.column > 0);
    assert_eq!(
        report.origin,
        Origin {
            host: 5,
            muted: false
        }
    );
}

#[test]
fn a_thrown_value_that_is_no_error_says_where_it_was_thrown() {
    let (mut engine, reports) = reporting();
    engine.set_source_name("page.js");
    // Thrown by the interpreter and, hot, by compiled code, both say where.
    run(
        &mut engine,
        "function raise(n) {\n  if (n > 900) throw 'stop at ' + n;\n  return n;\n}\nfor (let i = 0; i < 1000; i += 1) { try { raise(i); } catch {} }\nqueueMicrotask(() => raise(1000)); ''",
    );
    engine.run_microtasks();
    let reports = reports.borrow();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].message, "stop at 1000");
    assert_eq!((reports[0].file.as_str(), reports[0].line), ("page.js", 2));
}

#[test]
fn a_muted_script_says_so_and_runs_none_of_the_programs_code_to_report() {
    let (mut engine, reports) = reporting();
    engine.set_source_name("https://cdn.example.net/lib.js");
    engine.set_source_origin(Origin {
        host: 1,
        muted: true,
    });
    // A getter on `message` the reporter must not call.
    run(
        &mut engine,
        "globalThis.called = false; queueMicrotask(() => { const e = new TypeError('quiet'); Object.defineProperty(e, 'name', { get() { called = true; return 'X'; } }); throw e; }); ''",
    );
    engine.set_source_origin(Origin::default());
    engine.run_microtasks();
    assert_eq!(
        run(&mut engine, "String(called)"),
        "false",
        "the report ran no getter"
    );
    let reports = reports.borrow();
    assert!(
        reports[0].origin.muted,
        "the host is told to say `Script error.`"
    );
    assert_eq!(reports[0].message, "TypeError: quiet");
}

#[test]
fn a_host_reports_what_its_own_call_threw() {
    let (mut engine, reports) = reporting();
    let thrown = engine.eval("null.x").expect_err("a TypeError");
    engine.report_uncaught(thrown);
    assert_eq!(reports.borrow().len(), 1);
    assert!(reports.borrow()[0].message.starts_with("TypeError"));
    // Without a hook, nothing is reported and nothing breaks.
    engine.clear_on_uncaught();
    engine.report_uncaught(Value::int(1));
    assert_eq!(reports.borrow().len(), 1);
}

#[test]
fn the_incumbent_realm_is_the_topmost_scripts() {
    let mut engine = Engine::new();
    let frame = engine.create_realm_handle();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&seen);
    let probe = engine.make_host_function("probe", 0, move |engine, _, _| {
        log.borrow_mut().push(engine.incumbent_realm());
        Ok(Value::UNDEFINED)
    });
    let global = engine.global_object();
    let key = engine.key("probe");
    engine
        .define_own_property(
            global,
            key,
            Property::data(Value::from_object(probe), Attributes::DEFAULT),
        )
        .expect("a global");
    let remote = engine
        .in_realm(frame.index(), |engine| {
            engine.eval("(function (f) { f(); })")
        })
        .expect("a function");
    let key = engine.key("remote");
    engine
        .define_own_property(global, key, Property::data(remote, Attributes::DEFAULT))
        .expect("a global");
    run(&mut engine, "probe(); remote(probe); ''");
    assert_eq!(*seen.borrow(), vec![Some(0), Some(frame.index())]);
    assert_eq!(engine.incumbent_realm(), None, "nothing runs now");
    // A frame's host function calling the probe, as a `[PutForwards]` setter does, leaves the
    // script that called the first as the incumbent.
    seen.borrow_mut().clear();
    let forward = engine.in_realm(frame.index(), |engine| {
        engine.make_host_function("forward", 2, |engine, _, args| {
            let target = args.first().copied().unwrap_or(Value::UNDEFINED);
            engine.call(target, Value::UNDEFINED, args.get(1..).unwrap_or_default())
        })
    });
    let assign = engine.in_realm(frame.index(), |engine| {
        engine.make_host_function("assign", 1, |engine, _, args| {
            let holder = args
                .first()
                .and_then(|value| value.as_object())
                .expect("an object");
            let key = engine.key("value");
            engine.set(holder, key, Value::int(1))?;
            Ok(Value::UNDEFINED)
        })
    });
    for (name, function) in [("forward", forward), ("assign", assign)] {
        let key = engine.key(name);
        engine
            .define_own_property(
                global,
                key,
                Property::data(Value::from_object(function), Attributes::DEFAULT),
            )
            .expect("a global");
    }
    run(
        &mut engine,
        "forward(probe); remote(() => forward(probe));
         assign(Object.defineProperty({}, 'value', { set: probe }));
         forward(remote, probe); ''",
    );
    assert_eq!(
        *seen.borrow(),
        vec![Some(0), Some(0), Some(0), Some(frame.index())],
        "the natives pass the script that called them on; the frame's script is the incumbent of what it calls"
    );
}

#[test]
fn a_host_schedules_the_cleanup_callbacks_itself() {
    let mut engine = Engine::new();
    let told = Rc::new(RefCell::new(0));
    let count = Rc::clone(&told);
    engine.set_cleanup_scheduler(Box::new(move |_| *count.borrow_mut() += 1));
    run(
        &mut engine,
        "globalThis.cleaned = []; globalThis.registry = new FinalizationRegistry(held => cleaned.push(held)); (function () { for (let i = 0; i < 3; i += 1) registry.register({}, i); })(); ''",
    );
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("churn");
    engine.collect_major();
    engine.run_microtasks();
    engine.run_microtasks();
    assert_eq!(
        *told.borrow(),
        1,
        "told once, however many checkpoints pass"
    );
    assert_eq!(
        run(&mut engine, "String(cleaned.length)"),
        "0",
        "and nothing ran on the engine's own"
    );
    engine.run_finalization_cleanups();
    assert_eq!(run(&mut engine, "cleaned.sort().join()"), "0,1,2");
}

#[test]
fn a_cleanup_that_collects_keeps_its_registry_and_hands_no_other_registry_s_values() {
    // The registry is held by nothing but its owed cleanup when the first callback drops it and
    // collects. A registry made then could take its slot, and the second callback was handed that
    // registry's value while its own was lost.
    let mut engine = Engine::new();
    engine.set_cleanup_scheduler(Box::new(|_| {}));
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    run(
        &mut engine,
        "globalThis.cleaned = []; globalThis.keep = null;
         globalThis.registry = new FinalizationRegistry(held => {
           cleaned.push(held);
           if (keep) return;
           registry = null;
           gc();
           keep = new FinalizationRegistry(other => cleaned.push('other ' + other));
           (function () { keep.register({}, 'x'); })();
           gc();
         });
         (function () { registry.register({}, 'a'); registry.register({}, 'b'); })(); ''",
    );
    engine.collect_major();
    engine.run_finalization_cleanups();
    engine.run_finalization_cleanups();
    assert_eq!(run(&mut engine, "cleaned.join()"), "a,b,other x");
}

#[test]
fn unregister_finds_a_tokens_cells_dead_or_not_and_a_dead_token_names_nothing() {
    let mut engine = Engine::new();
    engine.set_cleanup_scheduler(Box::new(|_| {}));
    run(
        &mut engine,
        "globalThis.cleaned = []; globalThis.registry = new FinalizationRegistry(held => cleaned.push(held));
         globalThis.tokens = [];
         (function () {
           for (let i = 0; i < 6; i += 1) { const token = {}; tokens.push(token); registry.register({}, i, token); }
           registry.register({}, 6, tokens[0]);
           registry.register({}, 7, {});
         })(); ''",
    );
    engine.collect_major();
    // Every target is gone and owed, and unregistering still takes a token's cells, both of the
    // first.
    assert_eq!(
        run(&mut engine, "String(registry.unregister(tokens[0]))"),
        "true"
    );
    assert_eq!(
        run(&mut engine, "String(registry.unregister(tokens[0]))"),
        "false",
        "and only once"
    );
    assert_eq!(
        run(&mut engine, "String(registry.unregister(tokens[3]))"),
        "true"
    );
    engine.run_finalization_cleanups();
    assert_eq!(run(&mut engine, "cleaned.sort().join()"), "1,2,4,5,7");
    // Cell 7's token died with it, an object made since is no token of anything.
    assert_eq!(run(&mut engine, "String(registry.unregister({}))"), "false");
}

#[test]
fn a_thread_that_may_not_block_refuses_atomics_wait() {
    let mut engine = Engine::new();
    run(
        &mut engine,
        "globalThis.cells = new Int32Array(new SharedArrayBuffer(16)); ''",
    );
    assert_eq!(
        run(&mut engine, "Atomics.wait(cells, 0, 1, 0)"),
        "not-equal",
        "a worker's thread may"
    );
    engine.set_can_block(false);
    assert!(threw(&mut engine, "Atomics.wait(cells, 0, 0, 0)").starts_with("TypeError"));
    // `waitAsync` never blocks, so it is allowed either way.
    assert_eq!(
        run(
            &mut engine,
            "String(Atomics.waitAsync(cells, 0, 0, 10).async)"
        ),
        "true"
    );
}

#[test]
fn a_notified_wait_async_wakes_the_hosts_loop() {
    let mut engine = Engine::new();
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = std::sync::Arc::clone(&woken);
    engine.set_waiter_waker(std::sync::Arc::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    run(
        &mut engine,
        "globalThis.cells = new Int32Array(new SharedArrayBuffer(16));
         globalThis.result = 'waiting';
         Atomics.waitAsync(cells, 0, 0).value.then(v => { result = v; }); ''",
    );
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 0);
    run(&mut engine, "Atomics.notify(cells, 0, 1); ''");
    assert_eq!(
        woken.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the host was told to come back"
    );
    engine.run_microtasks();
    assert_eq!(run(&mut engine, "result"), "ok");
}

#[test]
fn a_host_decides_per_realm_and_per_text() {
    let mut engine = Engine::new();
    let strict = engine.create_realm_handle();
    let index = strict.index();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&asked);
    engine.set_code_generation_hook(Box::new(move |engine, kind, text, _| {
        log.borrow_mut().push((kind, text.to_string()));
        if engine.current_realm() == index && !text.contains("allowed") {
            return Err(format!("refused by the page's policy: {kind:?}"));
        }
        Ok(())
    }));
    assert_eq!(
        run(&mut engine, "eval('1 + 1') + new Function('return 2')()"),
        "4",
        "realm zero allows everything"
    );
    engine.in_realm(index, |engine| {
        assert_eq!(
            threw(engine, "eval('1 + 1')"),
            "EvalError: refused by the page's policy: Eval"
        );
        assert_eq!(
            threw(engine, "(0, eval)('1 + 1')"),
            "EvalError: refused by the page's policy: Eval"
        );
        assert_eq!(
            threw(engine, "new Function('return 2')"),
            "EvalError: refused by the page's policy: Function"
        );
        assert_eq!(
            run(engine, "String(eval('\"allowed\"'))"),
            "allowed",
            "the text is the host's to judge"
        );
        let refused = threw(
            engine,
            "new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))",
        );
        // Named after the entry point.
        assert_eq!(
            refused,
            "CompileError: WebAssembly.Module(): refused by the page's policy: WebAssembly"
        );
    });
    let asked = asked.borrow();
    assert!(
        asked
            .iter()
            .any(|(kind, text)| *kind == CodeKind::Function && text.contains("return 2")),
        "the whole assembled source"
    );
}

#[test]
fn eval_runs_what_a_trusted_script_stands_for() {
    let mut engine = Engine::new();
    engine.set_code_for_eval(Box::new(|engine, value| {
        let key = engine.key("trusted");
        let text = engine.get_on_value(value, key).ok()?;
        text.is_string().then_some(text)
    }));
    assert_eq!(run(&mut engine, "String(eval({ trusted: '6 * 7' }))"), "42");
    assert_eq!(
        run(&mut engine, "String((0, eval)({ trusted: '6 * 7' }))"),
        "42"
    );
    assert_eq!(
        run(
            &mut engine,
            "const plain = { other: 1 }; String(eval(plain) === plain)"
        ),
        "true",
        "anything else is itself"
    );
}

#[test]
fn a_host_is_told_which_code_it_vouched_for() {
    let mut engine = Engine::new();
    engine.set_code_for_eval(Box::new(|engine, value| {
        let key = engine.key("trusted");
        let text = engine.get_on_value(value, key).ok()?;
        text.is_string().then_some(text)
    }));
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&asked);
    engine.set_code_generation_hook(Box::new(move |_, kind, text, vouched| {
        log.borrow_mut().push((kind, text.to_string(), vouched));
        Ok(())
    }));
    let program = "
        let calls = 0;
        const code = (text) => ({ trusted: text, toString() { calls++; return 'return -1'; } });
        const all = new Function(code('a'), code('b'), code('return a * b'))(6, 7);
        const mixed = new Function('a', code('return a + 1'))(1);
        const none = new Function()();
        String([all, mixed, none, eval(code('6 * 7')), (0, eval)(code('6 * 7')), eval('1 + 1'), calls])
    ";
    assert_eq!(
        run(&mut engine, program),
        "42,2,,42,42,2,0",
        "the text is the host's, and no `toString` ran"
    );
    let asked = asked.borrow();
    let expected = [
        (
            CodeKind::Function,
            "function anonymous(a,b\n) {\nreturn a * b\n}",
            true,
        ),
        (
            CodeKind::Function,
            "function anonymous(a\n) {\nreturn a + 1\n}",
            false,
        ),
        (CodeKind::Function, "function anonymous(\n) {\n\n}", false),
        (CodeKind::Eval, "6 * 7", true),
        (CodeKind::Eval, "6 * 7", true),
        (CodeKind::Eval, "1 + 1", false),
    ];
    let asked: Vec<_> = asked
        .iter()
        .map(|(kind, text, vouched)| (*kind, text.as_str(), *vouched))
        .collect();
    assert_eq!(asked, expected);
}

#[test]
fn text_made_code_while_the_host_decides_is_refused() {
    let mut engine = Engine::new();
    let inner = Rc::new(RefCell::new(String::new()));
    let said = Rc::clone(&inner);
    engine.set_code_generation_hook(Box::new(move |engine, _, text, _| {
        if text == "outer" {
            let answer = engine
                .eval("try { eval('1'); 'ran' } catch (error) { error.name }")
                .expect("ran");
            *said.borrow_mut() = engine.to_rust_string(answer).unwrap_or_default();
        }
        Ok(())
    }));
    run(&mut engine, "try { eval('outer') } catch {}");
    assert_eq!(
        *inner.borrow(),
        "EvalError",
        "refused while the host decided"
    );
    assert_eq!(
        run(&mut engine, "String(eval('6 * 7'))"),
        "42",
        "and the hook is back"
    );
}

#[test]
fn an_event_handler_looks_names_up_through_its_element_form_and_document() {
    let mut engine = Engine::new();
    let objects = engine
        .eval("globalThis.title = 'global'; globalThis.who = 'global'; [{ title: 'document', who: 'document', page: 1 }, { who: 'form', action: '/send' }, { who: 'element', value: 7 }]")
        .expect("three objects");
    let key = |engine: &mut Engine, at: u32| {
        let key = engine.key(&at.to_string());
        let held = engine.get_on_value(objects, key).expect("an element");
        held.as_object().expect("an object")
    };
    let (document, form, element) = (
        key(&mut engine, 0),
        key(&mut engine, 1),
        key(&mut engine, 2),
    );
    let handler = engine
        .compile_function_in(
            "onclick",
            &["event"],
            "return [who, value, action, title, page, event, typeof this].join(' ');",
            &[document, form, element],
        )
        .expect("a handler");
    let answer = engine
        .call(
            Value::from_object(handler),
            Value::from_object(element),
            &[Value::int(9)],
        )
        .expect("it runs");
    assert_eq!(
        engine.to_rust_string(answer).expect("a string"),
        "element 7 /send document 1 9 object"
    );
    let name = engine.key("name");
    let named = engine
        .get_on_value(Value::from_object(handler), name)
        .expect("a name");
    assert_eq!(engine.to_rust_string(named).expect("a string"), "onclick");
    // A strict body stays strict inside its scopes.
    let strict = engine
        .compile_function_in("onload", &[], "'use strict'; return this;", &[document])
        .expect("a handler");
    assert!(
        engine
            .call(Value::from_object(strict), Value::UNDEFINED, &[])
            .expect("it runs")
            .is_undefined()
    );
}

/// A heap past a small budget, two million small objects kept, then measured.
///
/// The budget is a safety limit checked against the live heap after a major collection.
fn overfull(engine: &mut Engine) {
    engine.set_memory_budget(32 << 20);
    // A collection that comes during the growing may stop it already, the interpreter's safe
    // points, a stress run's collections, which is the same answer arriving sooner.
    #[expect(clippy::let_underscore_must_use, reason = "the test asks only that the engine survives the allocation")]
    let _ = engine.eval("globalThis.kept = []; for (let i = 0; i < 2000000; i += 1) kept.push({ a: i, b: i }); 'done'");
    engine.collect_major();
}

/// Whether collections are forced every few allocations.
///
/// The budget is then measured unpredictably, and the two tests below are about the hook.
fn stressed() -> bool {
    std::env::var_os("ROCKJUMPER_GC_STRESS").is_some()
}

/// What a program sees at its next safe point, a loop's back edge.
const LOOP: &str = "let n = 0; for (let i = 0; i < 100000; i += 1) n += i; 'finished'";

#[test]
fn the_host_may_raise_the_budget_rather_than_stop_the_program() {
    if stressed() {
        return;
    }
    let mut engine = Engine::new();
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&asked);
    engine.set_on_heap_limit(Box::new(move |_, live, budget| {
        log.borrow_mut().push((live, budget));
        live * 2
    }));
    overfull(&mut engine);
    assert_eq!(run(&mut engine, LOOP), "finished", "the host made room");
    let asked = asked.borrow();
    assert!(!asked.is_empty(), "asked");
    assert!(
        asked.iter().all(|&(live, budget)| live > budget),
        "each time with more live than the budget allowed: {asked:?}"
    );
    assert!(engine.memory_budget() > 32 << 20);
}

#[test]
fn a_host_that_declines_sees_the_program_stopped() {
    if stressed() {
        return;
    }
    let mut engine = Engine::new();
    engine.set_on_heap_limit(Box::new(|_, _, budget| budget));
    overfull(&mut engine);
    let message = threw(&mut engine, LOOP);
    assert!(
        message.starts_with("RangeError: out of memory"),
        "{message}"
    );
    // And a host that ends the page instead is obeyed, nothing catches a termination.
    let mut engine = Engine::new();
    engine.set_on_heap_limit(Box::new(|engine, live, _| {
        engine.terminate();
        live * 4
    }));
    overfull(&mut engine);
    assert!(
        engine
            .eval(&format!("try {{ {LOOP} }} catch (e) {{ 'caught' }}"))
            .is_err(),
        "not catchable"
    );
    assert!(engine.is_terminating());
}

#[test]
fn idle_time_takes_a_collection_that_was_coming() {
    let mut engine = Engine::new();
    run(&mut engine, "for (let i = 0; i < 200000; i += 1) ({ i });");
    // Idle time also gives free memory back, which is work of its own, done first, so that what
    // idle time answers is whether it collected.
    engine.release_free_pages();
    let before = engine.collections();
    let worked = engine.idle_notification(std::time::Duration::from_millis(8));
    assert_eq!(worked, engine.collections() > before);
}

#[test]
fn idle_time_gives_a_peak_back() {
    let mut engine = Engine::new();
    run(
        &mut engine,
        "(function () { const big = []; for (let i = 0; i < 200000; i += 1) big.push({ i }); return big.length; })()",
    );
    run(
        &mut engine,
        "for (let i = 0; i < 1000; i += 1) ({ filler: i });",
    );
    engine.collect_major();
    engine.collect_major();
    assert!(
        engine.release_free_pages() > 0,
        "the free floor a major collection keeps"
    );
    assert_eq!(engine.release_free_pages(), 0, "and nothing twice");
    // What was given back is the heap's again, a program fills it as before.
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 100000 }, (_, i) => ({ i })).reduce((sum, o) => sum + o.i, 0)"
        ),
        "4999950000"
    );
}

#[test]
fn critical_pressure_frees_what_is_garbage_now() {
    let mut engine = Engine::new();
    run(
        &mut engine,
        "globalThis.big = Array.from({ length: 100000 }, (_, i) => ({ i })); ''",
    );
    let weak = {
        let big = engine.eval("big").expect("the array");
        engine.persist_weak(big)
    };
    run(
        &mut engine,
        "delete globalThis.big; for (let i = 0; i < 64; i += 1) ({ filler: i }); ''",
    );
    engine.memory_pressure(rockjumper::host::MemoryPressure::Critical);
    assert!(weak.get().is_none(), "collected at once");
}

// Where a report is placed

/// What `source` throws, reported where its place is.
///
/// The line, the column, and the text of the line a caret would stand under.
fn reported(source: &str) -> ErrorReport {
    let mut engine = Engine::new();
    engine.set_source_name("t.js");
    let thrown = engine.eval(source).expect_err("it throws");
    engine.error_report(thrown)
}

#[test]
fn an_exception_is_reported_where_it_was_thrown_not_where_it_was_made() {
    let report = reported("function make() { return new Error('x'); }\n\nthrow make();");
    assert_eq!(
        (report.file.as_str(), report.line, report.column),
        ("t.js", 3, 1)
    );
    // A `finally` that rethrows leaves the place of the first throw alone.
    let report = reported("try {\n  throw 'first';\n} finally {\n  1 + 1;\n}");
    assert_eq!((report.line, report.column), (2, 3));
}

#[test]
fn a_report_says_where_its_source_starts_in_its_file() {
    // As V8's script origin says its offsets, which node takes away from a caret on the first
    // line, the report's column there counting from the file's start.
    let mut engine = Engine::new();
    engine.set_source_name("placed.js");
    engine.set_source_start(33, 124);
    let thrown = engine.eval(" throw new Error()").expect_err("it throws");
    let report = engine.error_report(thrown);
    assert_eq!(report.source_start, (33, 124));
    assert_eq!((report.line, report.column), (33, 125));
    assert_eq!(report.source_line, " throw new Error()");
    // A source placed nowhere starts at the file's start.
    assert_eq!(reported("1;\nthrow 0;").source_start, (1, 1));
}

#[test]
fn a_browsers_report_places_an_error_where_it_was_made() {
    let reported_as_a_browser = |source: &str| {
        let mut engine = Engine::new();
        engine.set_source_name("t.js");
        engine.set_report_where_made(true);
        let thrown = engine.eval(source).expect_err("it throws");
        let report = engine.error_report(thrown);
        (report.line, report.column)
    };
    // 27:15 for `<script>throw new Error('on the first line');</script>`, eight columns in.
    assert_eq!(
        reported_as_a_browser("throw new Error('on the first line');"),
        (1, 7)
    );
    // 35:9 for the module's ` throw new Error('in a module');`.
    assert_eq!(
        reported_as_a_browser("  throw new Error('in a module');"),
        (1, 9)
    );
    assert_eq!(
        reported_as_a_browser("function make() { return new Error('x'); }\n\nthrow make();"),
        (1, 26)
    );
    assert_eq!(
        reported_as_a_browser("const e = new Error('y');\ne.stack;\nthrow e;"),
        (1, 11)
    );
    assert_eq!(reported_as_a_browser("\n  throw 1;"), (2, 3));
    assert_eq!(reported_as_a_browser("var x;\n  x.name;"), (2, 5));
    // And the shell's place, as before, where the host has not asked.
    assert_eq!(
        (
            reported("throw new Error('x');").line,
            reported("throw new Error('x');").column
        ),
        (1, 1)
    );
}

#[test]
fn an_operation_is_placed_at_its_operator_its_name_or_its_bracket() {
    // The name after a dot, the bracket of a computed key, the operator of a binary operation, the
    // `=` of an assignment, each placed there and not where the expression begins.
    assert_eq!(reported("var x;\n  x.name;").column, 5);
    assert_eq!(reported("var x;\nx['k'];").column, 2);
    assert_eq!(reported("1 instanceof 2;").column, 3);
    assert_eq!(reported("var x;\nx.a = 1;").column, 5);
    assert_eq!(reported("const c = 1;\nc++;").column, 2);
    assert_eq!(reported("var s = Symbol();\nvoid (s | 0);").column, 9);
}

#[test]
fn a_spread_of_nothing_is_shown_at_its_argument_and_traced_at_its_call() {
    let mut engine = Engine::new();
    engine.set_source_name("t.js");
    let thrown = engine
        .eval("var x;\nfunction f() {}\nf(1, ...x);")
        .expect_err("it throws");
    let report = engine.error_report(thrown);
    assert_eq!((report.line, report.column), (3, 9), "at the argument");
    let key = engine.key("stack");
    let stack = engine.get_on_value(thrown, key).expect("a stack");
    let stack = engine.to_rust_string(stack).expect("text");
    assert!(stack.contains("t.js:3:1"), "traced at the call: {stack}");
}

#[test]
fn a_json_error_is_shown_in_the_text_that_did_not_parse() {
    let report = reported("JSON.parse('{\\n  \"a\": 1,\\n  bad\\n}');");
    assert_eq!((report.line, report.column), (3, 3));
    assert_eq!(report.source_line, "  bad");
    assert!(
        report
            .message
            .starts_with("SyntaxError: Expected double-quoted property name"),
        "{}",
        report.message
    );
}

#[test]
fn a_function_assigned_to_a_property_is_called_in_a_trace_as_v8_infers() {
    let mut engine = Engine::new();
    let stack = run(
        &mut engine,
        "var a = {c: {}}, k = 'q';\n\
         function A() {}\n\
         var C = A;\n\
         C.prototype.m = function () { return new Error('x').stack; };\n\
         a.c.d = () => new Error('x').stack;\n\
         a[k] = function () { return new Error('x').stack; };\n\
         [new A().m(), a.c.d(), a.q()].join('|')",
    );
    assert!(stack.contains("at C.m "), "{stack}");
    assert!(stack.contains("at a.c.d "), "{stack}");
    assert!(stack.contains("at a.<computed> [as q] "), "{stack}");
}

#[test]
fn a_module_that_asks_itself_for_a_name_is_a_cycle() {
    let dir = std::env::temp_dir().join(format!("rockjumper-cycle-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    std::fs::write(
        dir.join("loop.mjs"),
        "// a line first\nimport {a} from './loop.mjs';\nexport {a};\n",
    )
    .expect("written");
    let mut engine = Engine::new();
    let thrown = engine
        .run_module_file(&dir.join("loop.mjs").to_string_lossy())
        .expect_err("it does not link");
    let report = engine.error_report(thrown);
    assert_eq!(
        report.message,
        "SyntaxError: Detected cycle while resolving name 'a' in './loop.mjs'"
    );
    assert_eq!((report.line, report.column), (2, 9));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a directory left behind only takes space"
    )]
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_module_waiting_for_nothing_is_stalled_at_its_await() {
    let dir = std::env::temp_dir().join(format!("rockjumper-stalled-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    let path = dir.join("wait.mjs");
    std::fs::write(&path, "// a line first\nawait new Promise(() => {});\n").expect("written");
    let mut engine = Engine::new();
    let path = path.to_string_lossy().to_string();
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the module stalls on purpose, and the stall is read below"
    )]
    let _ = engine.run_module_file(&path);
    let stalled = engine.stalled_top_level_await(&path).expect("stalled");
    let report = engine.error_report(stalled);
    assert_eq!(
        report.message,
        "Error: Top-level await promise never resolved"
    );
    assert_eq!((report.line, report.column), (2, 1));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a directory left behind only takes space"
    )]
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_rejection_is_reported_where_it_happened_and_a_throw_into_a_generator_at_its_yield() {
    let mut engine = Engine::new();
    engine.set_source_name("t.js");
    let seen: Rc<RefCell<Vec<ErrorReport>>> = Rc::default();
    let log = Rc::clone(&seen);
    engine.set_on_rejection(Box::new(move |engine, _| {
        log.borrow_mut().extend(engine.take_rejection_report());
    }));
    run(
        &mut engine,
        "Promise.resolve();\n\nPromise.reject(new Error('later'));",
    );
    engine.run_microtasks();
    // Where the rejection was made, which is the error's own place, the line it was made on.
    assert_eq!(seen.borrow().len(), 1);
    assert_eq!(seen.borrow()[0].line, 3);
    let report = reported(
        "function* g() {\n  yield 1;\n}\nvar i = g();\ni.next();\ni.throw(new Error('in'));",
    );
    assert_eq!(report.line, 2, "at the yield it resumed at");
}
