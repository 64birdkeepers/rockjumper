// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Realms that die, and the module map each one owns.
//!
//! A browser makes a realm for every document and every frame, and a long-lived page makes and
//! drops them by the thousand. These tests hold the engine to letting each one go once nothing can
//! run in it any more, and to keeping it while anything still can.

use std::collections::HashMap;

use rockjumper::host::{LoadError, ModuleLoader, Source};
use rockjumper::{Api, Attributes, Engine, Property, Value};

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

/// Runs `source` in realm `realm`.
fn run_in(engine: &mut Engine, realm: usize, source: &str) -> String {
    engine.in_realm(realm, |engine| run(engine, source))
}

/// Puts a value on the running realm's global object under a name.
fn global(engine: &mut Engine, name: &str, value: Value) {
    let global = engine.global_object();
    let key = engine.key(name);
    engine
        .define_own_property(global, key, Property::data(value, Attributes::DEFAULT))
        .expect("a global");
}

/// A host's end of task, a checkpoint while idle, then a major collection.
fn settle(engine: &mut Engine) {
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
    engine.run_microtasks();
    engine.collect_major();
    engine.collect_major();
}

#[test]
fn a_shadow_realms_source_keeps_a_lone_surrogate_of_its_string_literals() {
    // A lone surrogate written as the unit itself in a string literal of the source is kept.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "const s = new ShadowRealm();
             [s.evaluate(\"'\\uD800'.charCodeAt(0)\"), s.evaluate(\"'a\\uDC00b'.charCodeAt(1)\")].join()",
        )
        .expect("evaluated");
    assert_eq!(out, "'55296,56320'");
}

#[test]
fn a_realm_nothing_holds_is_collected() {
    let mut engine = Engine::new();
    let before = engine.live_realm_count();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    run_in(
        &mut engine,
        index,
        "globalThis.data = Array.from({ length: 1000 }, (_, i) => ({ i })); ''",
    );
    settle(&mut engine);
    assert!(engine.realm_is_alive(index), "the handle holds it");
    drop(handle);
    settle(&mut engine);
    assert!(!engine.realm_is_alive(index), "nothing holds it");
    assert_eq!(engine.live_realm_count(), before);
    // And the index is never handed out again.
    let next = engine.create_realm_handle();
    assert_ne!(next.index(), index);
}

#[test]
fn a_dying_sandbox_realm_lives_as_long_as_a_weak_map_links_its_sandbox() {
    // The host keeps each realm as long as its sandbox, a `WeakMap` from the sandbox to the
    // realm's global, and the global's own way to its sandbox keeps neither alive.
    let mut engine = Engine::new();
    run(&mut engine, "globalThis.links = new WeakMap(); ''");
    let make = |engine: &mut Engine, name: &str| {
        let sandbox = engine
            .eval(&format!(
                "globalThis.{name} = {{ big: Array.from({{ length: 1000 }}, (_, i) => i) }}"
            ))
            .expect("a sandbox");
        let handle = engine.create_dying_sandbox_realm(sandbox.as_object().expect("an object"));
        let index = handle.index();
        let realm_global = engine.in_realm(index, |engine| engine.global_object());
        global(engine, "made", Value::from_object(realm_global));
        run(
            engine,
            &format!("links.set({name}, made); delete globalThis.made; ''"),
        );
        index
    };
    let kept = make(&mut engine, "kept");
    let dropped = make(&mut engine, "dropped");
    assert_eq!(run_in(&mut engine, kept, "typeof big"), "object");
    // Having run code keeps neither, inside a program that has not ended, which a context made,
    // used and let go in a loop is.
    engine.define_host_function("enter", 0, move |engine, _, _| {
        engine.in_realm(dropped, |engine| engine.eval("typeof big"))
    });
    engine.define_host_function("collect", 0, |engine, _, _| {
        engine.collect_major();
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("alive", 0, move |engine, _, _| {
        Ok(Value::from(engine.realm_is_alive(dropped)))
    });
    assert_eq!(
        run(
            &mut engine,
            "const ran = enter(); delete globalThis.dropped; collect(); [ran, alive()].join()"
        ),
        "object,false",
        "nothing reaches its sandbox"
    );
    settle(&mut engine);
    assert!(engine.realm_is_alive(kept), "its sandbox lives");
    run(&mut engine, "delete globalThis.kept; ''");
    settle(&mut engine);
    assert!(!engine.realm_is_alive(kept), "its sandbox went too");
}

#[test]
fn a_dying_realm_of_its_own_lives_as_long_as_its_global_is_reached() {
    // A context whose global is its own, made, entered and let go inside a program that has not
    // ended, as a loop making such contexts does, and one whose global is still held.
    let mut engine = Engine::new();
    let make = |engine: &mut Engine, name: &str| {
        let handle = engine.create_dying_realm();
        let index = handle.index();
        run_in(
            engine,
            index,
            "globalThis.big = Array.from({ length: 1000 }, (_, i) => i); ''",
        );
        let realm_global = engine.in_realm(index, |engine| engine.global_object());
        global(engine, name, Value::from_object(realm_global));
        index
    };
    let kept = make(&mut engine, "kept");
    let dropped = make(&mut engine, "dropped");
    engine.define_host_function("enter", 0, move |engine, _, _| {
        engine.in_realm(dropped, |engine| engine.eval("typeof big"))
    });
    engine.define_host_function("collect", 0, |engine, _, _| {
        engine.collect_major();
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("alive", 0, move |engine, _, _| {
        Ok(Value::from(engine.realm_is_alive(dropped)))
    });
    assert_eq!(
        run(
            &mut engine,
            "const ran = enter(); delete globalThis.dropped; collect(); [ran, alive()].join()"
        ),
        "object,false",
        "nothing reaches its global"
    );
    settle(&mut engine);
    assert_eq!(run_in(&mut engine, kept, "typeof big"), "object");
    assert_eq!(run(&mut engine, "kept.big.length"), "1000");
    run(&mut engine, "delete globalThis.kept; ''");
    settle(&mut engine);
    assert!(!engine.realm_is_alive(kept), "its global went too");
}

#[test]
fn a_function_of_a_realm_keeps_the_realm() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    let function = engine
        .in_realm(index, |engine| engine.eval("(function () { return [1, 2, 3].map(x => x * 2).join() + ' ' + [].constructor.name; })"))
        .expect("a function");
    global(&mut engine, "remote", function);
    drop(handle);
    settle(&mut engine);
    assert!(
        engine.realm_is_alive(index),
        "a function of it can still be called"
    );
    assert_eq!(run(&mut engine, "remote()"), "2,4,6 Array");
    run(&mut engine, "delete globalThis.remote; ''");
    settle(&mut engine);
    assert!(
        !engine.realm_is_alive(index),
        "and once nothing can, it goes"
    );
}

#[test]
fn a_module_that_waits_runs_in_its_own_realm() {
    // A module is made in a realm and evaluated from another, its top level running with its
    // realm's globals before and after its `await`, as one that does not wait does.
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    engine
        .in_realm(index, |engine| engine.eval("globalThis.where = 'inner'"))
        .expect("it runs");
    run(&mut engine, "globalThis.where = 'outer'");
    let source = "globalThis.seen = [where]; await 0; seen.push(where);";
    let waits = engine
        .in_realm(index, |engine| engine.compile_module("waits", source))
        .expect("it compiles");
    engine.link_module(waits).expect("it links");
    engine.evaluate_module(waits).expect("it starts");
    engine.run_microtasks();
    assert_eq!(run_in(&mut engine, index, "seen.join()"), "inner,inner");
    assert_eq!(run(&mut engine, "typeof seen"), "undefined");
}

#[test]
fn an_object_of_a_realm_keeps_it_through_its_prototype() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    let array = engine
        .in_realm(index, |engine| engine.eval("[3, 1, 2]"))
        .expect("an array");
    global(&mut engine, "foreign", array);
    drop(handle);
    settle(&mut engine);
    assert!(engine.realm_is_alive(index));
    assert_eq!(
        run(&mut engine, "foreign.sort().join()"),
        "1,2,3",
        "its methods are the other realm's, and they run"
    );
    run(&mut engine, "delete globalThis.foreign; ''");
    settle(&mut engine);
    assert!(!engine.realm_is_alive(index));
}

#[test]
fn shadow_realms_do_not_accumulate() {
    let mut engine = Engine::new();
    let before = engine.live_realm_count();
    assert_eq!(
        run(
            &mut engine,
            "let sum = 0; for (let i = 0; i < 300; i += 1) sum += new ShadowRealm().evaluate('20 + 22'); String(sum)"
        ),
        "12600"
    );
    settle(&mut engine);
    assert_eq!(engine.live_realm_count(), before, "every one was dropped");
    // One that is held stays, and works.
    run(
        &mut engine,
        "globalThis.kept = new ShadowRealm(); kept.evaluate('globalThis.x = 5'); ''",
    );
    settle(&mut engine);
    assert_eq!(engine.live_realm_count(), before + 1);
    assert_eq!(run(&mut engine, "String(kept.evaluate('x'))"), "5");
}

#[test]
fn a_collection_inside_an_excursion_keeps_the_realm_left_behind() {
    let mut engine = Engine::new();
    let first = engine.create_realm_handle();
    let index = first.index();
    let second = engine.create_realm_handle();
    let other = second.index();
    // The host lets go of the first realm while it is inside it, and collects from a second one,
    // the first is only a Rust local of `in_realm`'s now, and must still be there to come back to.
    engine.in_realm(index, |engine| {
        drop(first);
        engine.in_realm(other, |engine| {
            engine
                .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
                .expect("churn");
            engine.collect_major();
            engine.collect_major();
        });
        assert_eq!(run(engine, "[1, 2].concat([3]).length.toString()"), "3");
    });
    assert!(
        engine.realm_is_alive(index),
        "entered since the engine was last idle"
    );
    settle(&mut engine);
    assert!(
        !engine.realm_is_alive(index),
        "and gone once it was idle and nothing held it"
    );
    drop(second);
}

#[test]
fn a_realm_held_by_a_job_survives_until_the_job_has_run() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    run_in(
        &mut engine,
        index,
        "Promise.resolve().then(() => { globalThis.ran = [1, 2, 3].reduce((a, b) => a + b); }); ''",
    );
    let global = engine.global_object_of(index);
    let weak = engine.persist_weak(Value::from_object(global));
    drop(handle);
    engine.collect_major();
    assert!(engine.realm_is_alive(index), "its job is still queued");
    engine.run_microtasks();
    let kept = weak.get().expect("the global is still there");
    let key = engine.key("ran");
    assert_eq!(
        engine.get_on_value(kept, key).expect("a property"),
        Value::int(6)
    );
    settle(&mut engine);
    assert!(!engine.realm_is_alive(index));
}

#[test]
fn what_the_host_keeps_in_a_realm_lives_as_long_as_the_realm() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    // An interface prototype, as a browser keeps one per document, the realm's methods are on its
    // chain, so it reaches the realm as surely as the realm reaches it.
    let weak = engine.in_realm(index, |engine| {
        let prototype = engine
            .eval("({ method() { return [1, 2].map(x => x + 1).join(); } })")
            .expect("an object");
        engine.set_realm_data(3, prototype);
        engine.persist_weak(prototype)
    });
    settle(&mut engine);
    let kept = weak.get().expect("the realm keeps it");
    assert_eq!(engine.in_realm(index, |engine| engine.realm_data(3)), kept);
    assert_eq!(
        engine.in_realm(index, |engine| engine.realm_data(0)),
        Value::UNDEFINED,
        "a slot never written"
    );
    assert_eq!(
        engine.realm_data(3),
        Value::UNDEFINED,
        "each realm has its own"
    );
    drop(handle);
    settle(&mut engine);
    assert!(
        !engine.realm_is_alive(index),
        "the slot does not keep the realm"
    );
    assert!(weak.get().is_none(), "and what it kept went with it");
}

// The module map, per realm

/// A loader with modules in memory.
struct InMemory {
    files: HashMap<String, String>,
}

impl ModuleLoader for InMemory {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        match self.files.get(resolved) {
            Some(source) => Ok(Source::Module(source.clone().into_bytes())),
            None => Err(format!("no module named `{resolved}`").into()),
        }
    }
}

fn counter_loader() -> Box<dyn ModuleLoader> {
    let files = [
        (
            "counter",
            "export let count = 0; export function bump() { count += 1; return count; }",
        ),
        (
            "main",
            "import { bump } from './counter'; globalThis.bumped = bump();",
        ),
    ];
    Box::new(InMemory {
        files: files
            .iter()
            .map(|&(name, text)| (name.to_string(), text.to_string()))
            .collect(),
    })
}

#[test]
fn every_realm_has_a_module_map_of_its_own() {
    let mut engine = Engine::new();
    engine.set_module_loader(counter_loader());
    let a = engine.create_realm_handle();
    let b = engine.create_realm_handle();
    for _ in 0..2 {
        engine.in_realm(a.index(), |engine| {
            engine.run_module_file("main").expect("main in a")
        });
    }
    engine.in_realm(b.index(), |engine| {
        engine.run_module_file("main").expect("main in b")
    });
    // One instance of `counter` per realm, `main` ran once in each realm's map, whatever was asked
    // twice.
    assert_eq!(
        run_in(&mut engine, a.index(), "String(globalThis.bumped)"),
        "1"
    );
    assert_eq!(
        run_in(&mut engine, b.index(), "String(globalThis.bumped)"),
        "1"
    );
    let (from_a, from_b) = (
        engine.in_realm(a.index(), |engine| engine.module_by_specifier("counter")),
        engine.in_realm(b.index(), |engine| engine.module_by_specifier("counter")),
    );
    assert!(from_a.is_some() && from_b.is_some());
    assert_ne!(from_a, from_b, "two realms, two module records");
    // A dynamic import in a realm finds that realm's module.
    run_in(
        &mut engine,
        a.index(),
        "import('./counter').then(m => { globalThis.after = m.bump(); }); ''",
    );
    engine.run_microtasks();
    assert_eq!(
        run_in(&mut engine, a.index(), "String(globalThis.after)"),
        "2"
    );
    assert_eq!(
        run_in(&mut engine, b.index(), "typeof globalThis.after"),
        "undefined"
    );
}

#[test]
fn a_dead_realm_takes_its_modules_with_it() {
    let mut engine = Engine::new();
    engine.set_module_loader(counter_loader());
    let before = engine.module_count();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    engine.in_realm(index, |engine| {
        engine.run_module_file("main").expect("main")
    });
    assert_eq!(engine.module_count(), before + 2);
    drop(handle);
    settle(&mut engine);
    assert!(!engine.realm_is_alive(index));
    assert_eq!(
        engine.module_count(),
        before,
        "both modules went with their realm"
    );
    // And their slots are taken again by the next realm's modules, which work.
    let next = engine.create_realm_handle();
    engine.in_realm(next.index(), |engine| {
        engine.run_module_file("main").expect("main again")
    });
    assert_eq!(
        run_in(&mut engine, next.index(), "String(globalThis.bumped)"),
        "1"
    );
    assert_eq!(engine.module_count(), before + 2);
}

#[test]
fn a_namespace_keeps_its_realm_and_module() {
    let mut engine = Engine::new();
    engine.set_module_loader(counter_loader());
    let handle = engine.create_realm_handle();
    let index = handle.index();
    let namespace = engine.in_realm(index, |engine| {
        let id = engine
            .load_module("entry", "export * from './counter';")
            .expect("a module");
        engine.link_module(id).expect("linked");
        engine.evaluate_module(id).expect("evaluated");
        engine.module_namespace(id)
    });
    global(&mut engine, "ns", namespace);
    drop(handle);
    settle(&mut engine);
    assert!(engine.realm_is_alive(index));
    assert_eq!(
        run(
            &mut engine,
            "String(ns.bump() + ns.bump()) + ' ' + ns.count"
        ),
        "3 2"
    );
    run(&mut engine, "delete globalThis.ns; ''");
    settle(&mut engine);
    assert!(!engine.realm_is_alive(index));
}

#[test]
fn realms_made_for_good_stay() {
    let mut engine = Engine::new();
    let index = engine.create_realm();
    settle(&mut engine);
    assert!(
        engine.realm_is_alive(index),
        "a bare index is a promise to keep it"
    );
    assert_eq!(run_in(&mut engine, index, "typeof Array"), "function");
}

/// The call sites of an error made in realm `other`, as realm zero reads them.
///
/// Each one's function name, `getThis() === undefined` and `toString()`, one line a site.
fn sites_seen_from_zero(engine: &mut Engine, other: usize) -> String {
    // The hook is the `Error`'s of the realm that made the error. The sites it is handed are the
    // reader's to see.
    let make = engine
        .in_realm(other, |engine| engine.eval("Error.prepareStackTrace = (e, sites) => sites; (function made() { return new Error('x'); })"))
        .expect("a function");
    global(engine, "made", make);
    let seen = run(
        engine,
        "(() => { const sites = made().stack; \
         return sites.map(s => [s.getFunctionName(), s.getThis() === undefined, s.toString() === ''].join()).join('\\n'); })()",
    );
    run_in(engine, other, "Error.prepareStackTrace = undefined; ''");
    seen
}

#[test]
fn a_sloppy_frame_called_with_nothing_names_its_own_realms_global() {
    // Realm zero's frames under an error made in a realm of the same origin, a sloppy function
    // and a sloppy arrow called with nothing, interpreted and compiled.
    for compiled in [false, true] {
        let mut engine = Engine::new();
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        let other = engine.create_realm();
        engine.set_security_token(0, 7);
        engine.set_security_token(other, 7);
        let made = engine
            .in_realm(other, |engine| {
                engine.eval(
                    "Error.prepareStackTrace = (e, sites) => sites;
                     (function made() { return new Error('x').stack.slice(1, 3).map(s => [s.getFunctionName(), s.getThis()]); })",
                )
            })
            .expect("a function");
        global(&mut engine, "made", made);
        let seen = run(
            &mut engine,
            "function plain() { return made(); } const arrow = () => plain();
             var last; for (var i = 0; i < 3000; i++) last = arrow();
             last.map(([name, that]) => name + ':' + (that === globalThis ? 'zero' : that === undefined ? 'undefined' : 'other')).join()",
        );
        assert_eq!(seen, "plain:zero,arrow:zero", "compiled {compiled}");
    }
}

#[test]
fn a_caller_across_a_shadow_realms_boundary_is_not_handed_out() {
    // Of one origin, but a function the shadow realm's code would reach the outer realm's global
    // through. Within the shadow realm its own callers are still handed out.
    for compiled in [false, true] {
        let mut engine = Engine::new();
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        let seen = run(
            &mut engine,
            "var sr = new ShadowRealm();
             var peek = sr.evaluate(\"(function peek() { return peek.caller === null ? 'null' : typeof peek.caller; })\");
             var inside = sr.evaluate(\"(function inside() { function own() { return own.caller === inside ? 'own' : 'lost'; } return own(); })\");
             function zero() { return peek(); }
             var refused = {}, own = {};
             for (var i = 0; i < 3000; i++) { refused[zero()] = 1; own[inside()] = 1; }
             Object.keys(refused).join() + '|' + Object.keys(own).join()",
        );
        // A caller a compiled frame wrote out by its body alone it does not know, `null` too.
        let expected = if compiled { "null|" } else { "null|own" };
        assert!(seen.starts_with(expected), "compiled {compiled}: {seen}");
    }
}

#[test]
fn a_caller_of_another_origin_is_not_handed_out() {
    // Realm zero's sloppy function calls one of another origin, which asks for its caller,
    // interpreted and compiled, and is told only once the host makes the two one origin.
    for compiled in [false, true] {
        let mut engine = Engine::new();
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        let other = engine.create_realm();
        let peek = engine
            .in_realm(other, |engine| {
                engine.eval("(function peek() { return peek.caller === null ? 'null' : typeof peek.caller; })")
            })
            .expect("a function");
        global(&mut engine, "peek", peek);
        let ask = "function zero() { return peek(); } var seen = {}; for (var i = 0; i < 3000; i++) seen[zero()] = 1; Object.keys(seen).join()";
        assert_eq!(run(&mut engine, ask), "null", "compiled {compiled}");
        // Of one origin it is handed out, where the frame says who it is.
        if !compiled {
            engine.set_security_token(0, 7);
            engine.set_security_token(other, 7);
            assert_eq!(run(&mut engine, ask), "function");
        }
    }
}

#[test]
fn an_error_of_another_origin_sees_no_compiled_frame_of_this_one() {
    // Realm zero's hot loop calls into a realm of another origin, whose error is told nothing of
    // the frames below it, their names nor their receivers, however they were run.
    for compiled in [false, true] {
        let mut engine = Engine::new();
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        let other = engine.create_realm();
        assert!(!engine.same_origin(0, other));
        let made = engine
            .in_realm(other, |engine| {
                engine.eval(
                    "var kept = ''; Error.prepareStackTrace = (e, sites) => { kept = sites.map(s => s.getFunctionName() + ':' + typeof s.getThis()).join(' '); return ''; };
                     (function made() { new Error('x').stack; return kept; })",
                )
            })
            .expect("a function");
        global(&mut engine, "made", made);
        // And a host's function of realm zero between them, shown as API frames are.
        engine.set_api_frames(true);
        engine.define_host_function("relay", 1, |engine, _, args| {
            engine.call(
                args.first().copied().unwrap_or(Value::UNDEFINED),
                Value::UNDEFINED,
                &[],
            )
        });
        let seen = run(
            &mut engine,
            "var holder = { secret: 'zero', hot(f) { return relay(f); } }; var last; for (var i = 0; i < 3000; i++) last = holder.hot(made); last",
        );
        assert_eq!(seen, "made:object", "compiled {compiled}");
    }
}

#[test]
fn a_realm_trusts_only_itself_until_the_host_says_otherwise() {
    let mut engine = Engine::new();
    let other = engine.create_realm();
    assert!(engine.same_origin(other, other));
    assert!(
        !engine.same_origin(0, other),
        "the default token is a realm's own"
    );
    // The error is made in the other realm, which captures its own frame and not realm zero's below
    // it. Realm zero, reading it, is told nothing of that frame.
    assert_eq!(sites_seen_from_zero(&mut engine, other), ",true,true");
    engine.set_security_token(0, 7);
    engine.set_security_token(other, 7);
    assert!(engine.same_origin(0, other));
    assert_eq!(engine.security_token(other), Some(7));
    assert_eq!(
        sites_seen_from_zero(&mut engine, other),
        "made,false,false\n,false,false\n,false,false",
        "and realm zero's frames below"
    );
}

#[test]
fn a_frame_of_another_origin_tells_its_reader_nothing() {
    let mut engine = Engine::new();
    let other = engine.create_realm();
    let capture = engine
        .in_realm(other, |engine| engine.eval("globalThis.receiver = {}; (function (target) { (function inner(t) { Error.captureStackTrace(t); }).call(receiver, target); })"))
        .expect("a function");
    global(&mut engine, "capture", capture);
    assert_eq!(
        run(
            &mut engine,
            "(() => { Error.prepareStackTrace = (e, sites) => sites; const target = {}; capture(target); const sites = target.stack; \
             Error.prepareStackTrace = undefined; \
             return String(sites.length > 0 && sites.every(s => s.getFunction() === undefined && s.getThis() === undefined \
               && s.getFunctionName() === null && s.getLineNumber() === null && s.toString() === '')); })()"
        ),
        "true",
        "the trace is formatted in the reader's realm, and none of its frames are the reader's to see"
    );
}

#[test]
fn a_promise_of_a_realm_of_another_origin_cannot_be_chained_from_here() {
    // A derived promise of an untrusted context's constructor is refused with `no access`, while
    // realms sharing a token are one origin.
    let mut engine = Engine::new();
    let strange = engine.create_realm_handle();
    let kin = engine.create_realm_handle();
    let (main, kin_index) = (engine.current_realm(), kin.index());
    engine.set_security_token(main, 1);
    engine.set_security_token(kin_index, 1);
    engine.set_security_token(strange.index(), 2);
    for (name, handle) in [("strange", &strange), ("kin", &kin)] {
        let made = engine
            .in_realm(handle.index(), |engine| engine.eval("Promise.resolve()"))
            .expect("a promise");
        global(&mut engine, name, made);
    }
    let program = |name: &str| {
        format!(
            "try {{ const next = Promise.prototype.then.call({name}, () => {{}}); \
             'chained ' + (Object.getPrototypeOf(next) === Object.getPrototypeOf({name})) }} catch (e) {{ e.constructor.name + ': ' + e.message }}"
        )
    };
    assert_eq!(
        run(&mut engine, &program("strange")),
        "TypeError: no access"
    );
    assert_eq!(run(&mut engine, &program("kin")), "chained true");
}

#[test]
fn an_errors_stack_is_prepared_by_the_error_of_the_realm_that_made_it() {
    // `Error.prepareStackTrace` is read off the `Error` of the realm the error was made in,
    // whichever realm reads `stack`.
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    run(&mut engine, "Error.prepareStackTrace = () => 'main'; ''");
    run_in(
        &mut engine,
        index,
        "Error.prepareStackTrace = () => 'other'; ''",
    );
    let made = engine
        .in_realm(index, |engine| engine.eval("new Error('x')"))
        .expect("an error");
    global(&mut engine, "made", made);
    assert_eq!(run(&mut engine, "made.stack"), "other");
    assert_eq!(run(&mut engine, "new Error('y').stack"), "main");
}

/// What one realm was credited with by a measurement.
fn credited(measured: &rockjumper::host::MemoryMeasurement, realm: usize) -> usize {
    measured
        .realms
        .iter()
        .find(|&&(at, _)| at == realm)
        .map_or_else(
            || panic!("realm {realm} not measured: {measured:?}"),
            |&(_, bytes)| bytes,
        )
}

#[test]
fn each_realm_is_credited_with_what_it_holds() {
    let mut engine = Engine::new();
    let (numbers, text, empty, dead) = (
        engine.create_realm_handle(),
        engine.create_realm_handle(),
        engine.create_realm_handle(),
        engine.create_realm_handle(),
    );
    run_in(
        &mut engine,
        numbers.index(),
        "globalThis.kept = new Array(1 << 20).fill(1.5); 0",
    );
    run_in(
        &mut engine,
        text.index(),
        "globalThis.kept = []; for (let i = 0; i < 64; i++) kept.push('x'.repeat(1 << 16) + i); globalThis.typed = new Float64Array(1 << 18); 0",
    );
    run_in(
        &mut engine,
        dead.index(),
        "globalThis.kept = new Array(1 << 18).fill(2.5); 0",
    );
    let gone = dead.index();
    drop(dead);
    // The end of a task, where the engine is idle, and no collection yet, the measurement's is the
    // first to find the realm dead.
    engine
        .eval("for (let i = 0; i < 64; i += 1) ({ filler: i });")
        .expect("some churn");
    let _ = engine.run_microtasks();
    let measured = engine.measure_memory();
    assert!(
        !engine.realm_is_alive(gone),
        "a realm nothing held lived through a measurement"
    );
    assert!(
        measured.realms.iter().all(|&(at, _)| at != gone),
        "a dead realm was measured: {measured:?}"
    );
    let base = credited(&measured, empty.index());
    let (in_numbers, in_text) = (
        credited(&measured, numbers.index()) - base,
        credited(&measured, text.index()) - base,
    );
    let mb = |bytes: usize| bytes as f64 / f64::from(1 << 20);
    assert!(
        (7.9..8.5).contains(&mb(in_numbers)),
        "a million numbers: {:.2} MB beside an empty realm",
        mb(in_numbers)
    );
    assert!(
        (5.9..6.5).contains(&mb(in_text)),
        "four megabytes of text and two of a typed array: {:.2} MB",
        mb(in_text)
    );
    let total: usize = measured
        .realms
        .iter()
        .map(|&(_, bytes)| bytes)
        .sum::<usize>()
        + measured.unattributed;
    assert_eq!(
        total,
        engine.memory(),
        "the realms and the rest are the engine's memory"
    );
}

#[test]
fn a_function_tells_the_realm_it_belongs_to() {
    let mut engine = Engine::new();
    let main = engine.current_realm();
    let handle = engine.create_realm_handle();
    let other = handle.index();
    let remote = engine
        .in_realm(other, |engine| engine.eval("(function listener() {})"))
        .expect("a function");
    global(&mut engine, "remote", remote);
    let object_of = |engine: &mut Engine, source: &str| {
        engine
            .eval(source)
            .expect(source)
            .as_object()
            .expect("an object")
    };
    let local = object_of(&mut engine, "(function () {})");
    assert_eq!(engine.realm_of_function(local), Ok(main));
    let function = object_of(&mut engine, "remote");
    assert_eq!(engine.realm_of_function(function), Ok(other));
    assert_eq!(
        engine.in_realm(other, |engine| engine.realm_of_function(local)),
        Ok(main),
        "whichever realm asks"
    );
    let bound = object_of(&mut engine, "remote.bind(null)");
    assert_eq!(engine.realm_of_function(bound), Ok(other));
    let proxy = object_of(&mut engine, "new Proxy(remote, {})");
    assert_eq!(engine.realm_of_function(proxy), Ok(other));
    let plain = object_of(&mut engine, "({})");
    assert_eq!(engine.realm_of_function(plain), Ok(main));
    let revoked = object_of(
        &mut engine,
        "(() => { const { proxy, revoke } = Proxy.revocable(remote, {}); revoke(); return proxy })()",
    );
    let thrown = engine
        .realm_of_function(revoked)
        .expect_err("a revoked proxy");
    assert_eq!(
        engine
            .to_rust_string(thrown)
            .expect("a message")
            .split(':')
            .next(),
        Some("TypeError")
    );
    drop(handle);
}

#[test]
fn a_long_chain_of_proxies_tells_the_realm_at_its_end() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let other = handle.index();
    for name in ["Array", "Object"] {
        let prototype = engine
            .in_realm(other, |engine| engine.eval(&format!("{name}.prototype")))
            .expect("a prototype");
        global(&mut engine, &format!("other{name}"), prototype);
    }
    let remote = engine
        .in_realm(other, |engine| engine.eval("(function remote() {})"))
        .expect("a function");
    global(&mut engine, "remote", remote);
    // A bound function has no `prototype`, so its realm's intrinsic is the instance's prototype.
    run(
        &mut engine,
        "function wrapped(inner) { let p = inner; for (let i = 0; i < 1500; i++) p = new Proxy(p, {}); return p }
         var deep = wrapped(remote.bind(null));",
    );
    let deep = engine
        .eval("deep")
        .expect("deep")
        .as_object()
        .expect("an object");
    assert_eq!(engine.realm_of_function(deep), Ok(other));
    assert_eq!(
        run(
            &mut engine,
            "[Object.getPrototypeOf(Reflect.construct(Array, [], deep)) === otherArray,
              Object.getPrototypeOf(Reflect.construct(function () {}, [], deep)) === otherObject].join()",
        ),
        "true,true"
    );
    // A revoked proxy at the far end is a `TypeError` however long the way. Bound before the
    // revocation, it is behind a function whose `prototype` is read without reaching it.
    let thrown = run(
        &mut engine,
        "const { proxy, revoke } = Proxy.revocable(remote, {});
         var cut = wrapped(proxy.bind(null)); revoke();
         [Array, function () {}].map(f => { try { Reflect.construct(f, [], cut); return 'made' } catch (e) { return e.name } }).join()",
    );
    assert_eq!(thrown, "TypeError,TypeError");
    let cut = engine
        .eval("cut")
        .expect("cut")
        .as_object()
        .expect("an object");
    assert!(engine.realm_of_function(cut).is_err(), "a revoked proxy");
    drop(handle);
}

#[test]
fn html_dda_does_not_keep_its_object_or_realm_alive() {
    let mut engine = Engine::new();
    let before = engine.live_realm_count();
    let handle = engine.create_realm_handle();
    let index = handle.index();
    let weak = engine.in_realm(index, |engine| {
        let object = engine.new_ordinary_object();
        engine.mark_html_dda(object);
        let value = Value::from_object(object);
        global(engine, "dda", value);
        assert!(engine.is_html_dda(value));
        engine.persist_weak(value)
    });
    settle(&mut engine);
    assert!(
        weak.get().is_some(),
        "the live realm owns its undetectable object"
    );
    drop(handle);
    settle(&mut engine);
    assert!(
        weak.get().is_none(),
        "the HTMLDDA protector must not root an object"
    );
    assert!(
        !engine.realm_is_alive(index),
        "an undetectable object must not keep a dead realm"
    );
    assert_eq!(engine.live_realm_count(), before);

    let object = engine.new_ordinary_object();
    let value = Value::from_object(object);
    assert!(
        !engine.is_html_dda(value),
        "a reused cell starts detectable"
    );
    engine.mark_html_dda(object);
    let held = engine.persist(value);
    engine.collect_major();
    assert!(
        engine.is_html_dda(held.get()),
        "later objects retain HTMLDDA semantics"
    );
    let weak = engine.persist_weak(held.get());
    drop(held);
    settle(&mut engine);
    assert!(
        weak.get().is_none(),
        "later HTMLDDA objects are collectable too"
    );
}

#[test]
fn tagged_template_cache_lives_with_its_code_and_realm() {
    let mut engine = Engine::new();
    let before = engine.live_realm_count();
    for _ in 0..3 {
        let handle = engine.create_realm_handle();
        let index = handle.index();
        let weak = engine.in_realm(index, |engine| {
            let value = engine.eval("function tag(strings) { return strings; } function site() { return tag`a${1}b`; } site();").expect("a template object");
            engine.persist_weak(value)
        });
        settle(&mut engine);
        let first = weak
            .get()
            .expect("a live site's cache keeps its object without a script reference");
        let again = engine
            .in_realm(index, |engine| engine.eval("site()"))
            .expect("the site again");
        assert_eq!(
            first, again,
            "collection preserves a live template site's identity"
        );
        engine.flush_bytecode();
        settle(&mut engine);
        let again = engine
            .in_realm(index, |engine| engine.eval("site()"))
            .expect("the flushed site again");
        assert_eq!(
            first, again,
            "flushing preserves a live template site's identity"
        );
        drop(handle);
        settle(&mut engine);
        assert!(
            weak.get().is_none(),
            "a template cache must not keep dead code and its realm alive"
        );
        assert!(!engine.realm_is_alive(index));
        assert_eq!(engine.live_realm_count(), before);
    }
}

#[test]
fn a_text_parsed_in_another_realm_is_made_with_this_realms_prototypes() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let text = engine
        .eval(
            "var t = JSON.stringify({a: {b: [1]}}); JSON.parse(t); JSON.parse(t); JSON.parse(t); t",
        )
        .expect("a text");
    let answer = engine.in_realm(handle.index(), |engine| {
        global(engine, "text", text);
        run(engine, "var r = JSON.parse(text); [Object.getPrototypeOf(r) === Object.prototype, \
            Object.getPrototypeOf(r.a) === Object.prototype, Array.isArray(r.a.b), r.a.b instanceof Array].join()")
    });
    assert_eq!(answer, "true,true,true,true");
}

#[test]
fn a_typed_arrays_buffer_made_later_is_of_the_realm_that_made_the_array() {
    let mut engine = Engine::new();
    let handle = engine.create_realm_handle();
    let (array, prototype, getter) = engine.in_realm(handle.index(), |engine| {
        let array = engine.eval("new Uint8Array(4)").expect("an array");
        let prototype = engine.eval("ArrayBuffer.prototype").expect("its prototype");
        let getter = engine
            .eval(
                "Object.getOwnPropertyDescriptor(\
                 Object.getPrototypeOf(Int8Array.prototype), 'buffer').get",
            )
            .expect("its getter");
        (array, prototype, getter)
    });
    global(&mut engine, "remote", array);
    global(&mut engine, "remoteBuffers", prototype);
    let other = engine
        .eval("new Uint8Array(4)")
        .expect("an array of this realm");
    global(&mut engine, "local", other);
    drop(handle);
    settle(&mut engine);
    // Asked through this realm's getter, the buffer is still the other realm's.
    let ours = run(
        &mut engine,
        "const typed = Object.getPrototypeOf(Int8Array.prototype); \
         const get = Object.getOwnPropertyDescriptor(typed, 'buffer').get; \
         String(Object.getPrototypeOf(get.call(remote)) === remoteBuffers && \
         remote.buffer === get.call(remote))",
    );
    assert_eq!(
        ours, "true",
        "made in the array's realm, asked from another"
    );
    global(&mut engine, "remoteGetter", getter);
    let theirs = run(
        &mut engine,
        "String(Object.getPrototypeOf(remoteGetter.call(local)) === ArrayBuffer.prototype)",
    );
    assert_eq!(
        theirs, "true",
        "made in the array's realm by another realm's getter"
    );
}

#[test]
fn shadow_realms_let_go_of_are_freed_before_the_turn_ends() {
    // A program that never goes idle and makes a realm at every turn of its loop, each entered by
    // its constructor, its `evaluate` and a wrapped function's call, and then dropped.
    let mut engine = Engine::new();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("realms", 0, |engine, _, _| {
        Ok(Value::from(engine.live_realm_count() as u32))
    });
    let left = run(
        &mut engine,
        "const before = realms();
         for (let i = 0; i < 200; i += 1) { const r = new ShadowRealm(); r.evaluate('1'); r.evaluate('() => 2')(); }
         gc(); gc();
         String(realms() - before)",
    );
    let left: u32 = left.parse().expect("a count");
    assert!(
        left <= 2,
        "{left} of the realms dropped in the loop were still alive"
    );
    // One still held is not freed for having been left, and goes on working in the same turn.
    assert_eq!(
        run(
            &mut engine,
            "const kept = new ShadowRealm(); const read = kept.evaluate('globalThis.y = 3; () => y');
             gc(); gc();
             String(read() + kept.evaluate('y'))"
        ),
        "6"
    );
}

#[test]
fn temporal_is_made_in_its_own_realm_when_first_asked_for() {
    let mut engine = Engine::new();
    // Before anything names it, the global says what it always said.
    assert_eq!(
        run(
            &mut engine,
            "const d = Object.getOwnPropertyDescriptor(globalThis, 'Temporal');
             [typeof d.value, d.writable, d.enumerable, d.configurable,
              Object.getOwnPropertyNames(globalThis).includes('Temporal')].join()"
        ),
        "object,true,false,true,true"
    );
    // Another realm's, read from this one, is made of that realm's intrinsics.
    let other = engine.create_realm();
    let theirs = Value::from_object(engine.global_object_of(other));
    global(&mut engine, "theirs", theirs);
    assert_eq!(
        run(
            &mut engine,
            "const T = theirs.Temporal;
             [T !== Temporal, Object.getPrototypeOf(T.Instant.prototype) === theirs.Object.prototype,
              T.Now.instant() instanceof T.Instant].join()"
        ),
        "true,true,true"
    );
}

#[test]
fn a_dates_instant_is_temporals_whether_or_not_it_was_named_first() {
    let mut engine = Engine::new();
    // First made by `Date`, the namespace read afterwards is the one its instant belongs to.
    assert_eq!(
        run(
            &mut engine,
            "const instant = new Date(5).toTemporalInstant();
             [instant instanceof Temporal.Instant, instant.epochMilliseconds].join()"
        ),
        "true,5"
    );
    // A program that dropped the global before ever reading it still gets an instant.
    let index = engine.create_realm();
    assert_eq!(
        run_in(
            &mut engine,
            index,
            "delete globalThis.Temporal;
             const instant = new Date(7).toTemporalInstant();
             [typeof globalThis.Temporal, instant.epochMilliseconds, String(instant)].join()"
        ),
        "undefined,7,1970-01-01T00:00:00.007Z"
    );
    // And inside a `ShadowRealm`, its own.
    assert_eq!(
        run(
            &mut engine,
            "new ShadowRealm().evaluate('String(Temporal.Now.instant() instanceof Temporal.Instant && Temporal !== undefined)')"
        ),
        "true"
    );
}

#[test]
fn intl_is_made_when_first_asked_for_and_formatting_needs_none_of_it() {
    let mut engine = Engine::new();
    // A realm that drops `Intl` before reading it still formats and compares by locale.
    let index = engine.create_realm();
    assert_eq!(
        run_in(
            &mut engine,
            index,
            "delete globalThis.Intl;
             [typeof globalThis.Intl, (1234.5).toLocaleString('en-US'), 12n.toLocaleString('de-DE'),
              'a'.localeCompare('b', 'en'), new Date(0).toLocaleDateString('en-US', { timeZone: 'UTC' }),
              Temporal.Duration.from({ hours: 1 }).toLocaleString('en')].join('|')"
        ),
        "undefined|1,234.5|12|-1|1/1/1970|1 hr"
    );
    // Another realm's, read from this one, is that realm's own.
    let other = engine.create_realm();
    let theirs = Value::from_object(engine.global_object_of(other));
    global(&mut engine, "theirs", theirs);
    assert_eq!(
        run(
            &mut engine,
            "const I = theirs.Intl;
             [I !== Intl, Object.getPrototypeOf(I.NumberFormat.prototype) === theirs.Object.prototype,
              new I.NumberFormat('en').format(2) === '2'].join()"
        ),
        "true,true,true"
    );
}

#[test]
fn a_constructor_falls_back_on_the_prototypes_of_a_realm_that_never_named_its_namespaces() {
    // `GetPrototypeFromConstructor` with a `new.target` of another realm whose `prototype` is no
    // object, its realm's intrinsic, which that realm makes only when its namespace is made.
    let mut engine = Engine::new();
    let other = engine.create_realm();
    let theirs = Value::from_object(engine.global_object_of(other));
    global(&mut engine, "theirs", theirs);
    assert_eq!(
        run(
            &mut engine,
            "const target = new theirs.Function();
             target.prototype = undefined;
             const duration = Reflect.construct(Temporal.Duration, [], target);
             const collator = Reflect.construct(Intl.Collator, [], target);
             [Object.getPrototypeOf(duration) === theirs.Temporal.Duration.prototype,
              Object.getPrototypeOf(collator) === theirs.Intl.Collator.prototype].join()"
        ),
        "true,true"
    );
}

#[test]
fn every_realms_object_prototype_keeps_its_immutable_prototype() {
    // The check for `%Object.prototype%` is made only for an object that inherits from nothing,
    // which every realm's is, and so it still refuses, from any realm.
    let mut engine = Engine::new();
    let other = engine.create_realm();
    let theirs = Value::from_object(engine.global_object_of(other));
    global(&mut engine, "theirs", theirs);
    assert_eq!(
        run(
            &mut engine,
            "const P = theirs.Object.prototype;
             const plain = Object.create(null);
             [Reflect.setPrototypeOf(P, {}), Reflect.setPrototypeOf(Object.prototype, {}),
              Reflect.setPrototypeOf(P, null), Reflect.setPrototypeOf(plain, {}),
              Object.getPrototypeOf(P) === null, /a/.test('a'), theirs.eval('/a/.test(\"a\")')].join()"
        ),
        "false,false,true,true,true,true,true"
    );
}

#[test]
fn a_function_constructor_text_made_again_is_a_new_function_of_its_realm_and_script() {
    // The program a text compiled to is run again for the same text, so each function is still its
    // own, a text that fails throws each time, and a body freed and reused by the collector, a
    // realm's own globals or another script's origin never leak into another's.
    let mut engine = Engine::new();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(Value::UNDEFINED)
    });
    engine.define_host_function("origin", 0, |engine, _, _| {
        let host = engine
            .active_script()
            .map_or(0, |script| script.origin.host);
        Ok(Value::from(host as f64))
    });
    let program = r#"
        globalThis.marker = 1;
        const made = [];
        for (let i = 0; i < 4; i++) made.push(new Function("a", "b", "return a * 10 + b + marker;"));
        const same = made.every(f => f(4, 1) === 42 && f.toString() === made[0].toString());
        made[0].prototype.marked = 1;
        const own = made[0] !== made[1] && made[1].prototype.marked === undefined;
        const listed = new Function("a, b", "return a * 10 + b + marker;")(4, 1) === 42
            && new Function("b", "a", "return a * 10 + b + marker;")(4, 1) === 15;
        let thrown = 0;
        for (let i = 0; i < 3; i++) {
            try { new Function("return ("); } catch (e) { if (e instanceof SyntaxError) thrown++; }
        }
        for (let round = 0; round < 3; round++) {
            for (let i = 0; i < 200; i++) eval("(function () { return " + i + " + " + round + "; })")();
            gc();
        }
        const after = new Function("a", "b", "return a * 10 + b + marker;")(4, 1) === 42;
        class Sub extends Function {}
        const subs = Reflect.construct(Function, ["return 7"], Sub)() === 7
            && Object.getPrototypeOf(new Sub("return 7")) === Sub.prototype;
        const tagged = () => new Function("return (s => s)`x`;")();
        const nested = () => new Function("return () => (s => s)`y`;")()();
        const templates = tagged() !== tagged() && nested() !== nested();
        let sum = 0;
        for (let i = 0; i < 20000; i++) sum += made[i % 4](4, 1);
        [same, own, listed, thrown, after, subs, templates, sum].join()
    "#;
    assert_eq!(
        run(&mut engine, program),
        "true,true,true,3,true,true,true,840000"
    );
    let handle = engine.create_realm_handle();
    let other = run_in(
        &mut engine,
        handle.index(),
        "globalThis.marker = 2;
        const f = new Function('a', 'b', 'return a * 10 + b + marker;');
        let sum = 0;
        for (let i = 0; i < 20000; i++) sum += f(4, 0);
        [sum, Object.getPrototypeOf(f) === Function.prototype].join()",
    );
    assert_eq!(other, "840000,true");
    assert_eq!(
        run(
            &mut engine,
            "new Function('a', 'b', 'return a * 10 + b + marker;')(4, 1)"
        ),
        "42"
    );
    // Two scripts of their own origins making the same text.
    for host in [21, 22] {
        engine.set_source_origin(rockjumper::Origin { host, muted: false });
        run(
            &mut engine,
            &format!("globalThis.make{host} = () => new Function('return origin()'); ''"),
        );
    }
    engine.set_source_origin(rockjumper::Origin::default());
    assert_eq!(
        run(&mut engine, "[make21()(), make22()(), make21()()].join()"),
        "21,22,21"
    );
}
