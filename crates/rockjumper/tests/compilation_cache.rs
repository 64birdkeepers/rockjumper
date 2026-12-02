// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compilation cache (`Config::compilation_cache`, `--compilation-cache`).
//!
//! A function compiled at its first call in one realm is copied into the next realm loading the
//! same text, and answers there as compiled from the text.

use rockjumper::host::Config;
use rockjumper::{Api, Engine};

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

fn run_in(engine: &mut Engine, realm: usize, source: &str) -> String {
    engine.in_realm(realm, |engine| run(engine, source))
}

fn copied(engine: &Engine) -> u64 {
    engine.compilation_cache_counts().0
}

/// A text's first load in its own realm, `ask` run to compile its functions.
///
/// The cache keeps a text from its second load and copies from its third.
fn seen_once(engine: &mut Engine, source: &str, ask: &str) {
    let realm = engine.create_realm_handle();
    run_in(engine, realm.index(), source);
    run_in(engine, realm.index(), ask);
}

/// The script every test loads, its functions compiled at first call.
///
/// Each makes a function of its own, with strings, a regexp, a template and closure state.
const PROGRAM: &str = r#"
    function greet(name) {
        const shout = (text) => `${text.toUpperCase()}!`;
        return shout("hello, " + name);
    }
    function counter() {
        let n = 0;
        return function next() { n += 1; return n; };
    }
    function words(text) {
        return text.split(/\s+/).filter(function (word) { return /^[a-z]/.test(word); }).join("|");
    }
    function make() { return { kind: "made", list: [1, 2, 3], big: 12345678901234567890n }; }
"#;

/// What every realm asks of the script once it is loaded.
const ASK: &str = r#"
    var c = counter(); c(); c();
    [greet("realm"), c(), words("alpha Beta gamma delta"), make().kind, String(make().big), make().list.length, greet.toString().length].join(",")
"#;

#[test]
fn a_function_compiled_in_one_realm_is_copied_into_the_next_and_answers_alike() {
    let mut engine = Engine::new();
    seen_once(&mut engine, PROGRAM, ASK);
    let first = engine.create_realm_handle();
    run_in(&mut engine, first.index(), PROGRAM);
    let answer = run_in(&mut engine, first.index(), ASK);
    assert_eq!(
        answer,
        "HELLO, REALM!,3,alpha|gamma|delta,made,12345678901234567890,3,126"
    );
    assert_eq!(copied(&engine), 0, "nothing was compiled before");
    let second = engine.create_realm_handle();
    run_in(&mut engine, second.index(), PROGRAM);
    assert_eq!(run_in(&mut engine, second.index(), ASK), answer);
    // `greet`, `counter`, `words`, `make` and what they made as they ran, `shout`, `next` and the
    // filter's function.
    assert!(copied(&engine) >= 7, "copied {}", copied(&engine));
}

#[test]
fn a_closure_made_by_a_copy_is_its_own_realms() {
    let mut engine = Engine::new();
    let first = engine.create_realm_handle();
    run_in(&mut engine, first.index(), PROGRAM);
    run_in(
        &mut engine,
        first.index(),
        "var c = counter(); c(); c(); c(); ''",
    );
    let second = engine.create_realm_handle();
    run_in(&mut engine, second.index(), PROGRAM);
    assert_eq!(
        run_in(
            &mut engine,
            second.index(),
            "var c = counter(); c() + ',' + c()"
        ),
        "1,2"
    );
    assert_eq!(run_in(&mut engine, first.index(), "String(c())"), "4");
    // The functions a copy makes are another realm's than the ones the first one made.
    assert_eq!(
        run_in(
            &mut engine,
            second.index(),
            "String(Object.getPrototypeOf(counter()) === Function.prototype)"
        ),
        "true"
    );
}

#[test]
fn another_text_is_compiled_from_its_own() {
    let mut engine = Engine::new();
    let first = engine.create_realm_handle();
    run_in(&mut engine, first.index(), "function f() { return 1; } f()");
    let second = engine.create_realm_handle();
    assert_eq!(
        run_in(
            &mut engine,
            second.index(),
            "function f() { return 2; } String(f())"
        ),
        "2"
    );
    assert_eq!(copied(&engine), 0);
}

#[test]
fn the_cache_turned_off_copies_nothing() {
    let (config, unapplied) = Config::default().with_js_flags("--no-compilation-cache");
    assert_eq!(unapplied, Vec::<String>::new());
    assert!(!config.compilation_cache);
    let mut engine = Engine::embedded_with(config).expect("an engine");
    for _ in 0..2 {
        let realm = engine.create_realm_handle();
        run_in(&mut engine, realm.index(), PROGRAM);
        run_in(&mut engine, realm.index(), ASK);
    }
    assert_eq!(copied(&engine), 0);
}

#[test]
fn what_a_kept_body_names_outlives_the_realm_it_was_compiled_in() {
    let mut engine = Engine::new();
    seen_once(&mut engine, PROGRAM, ASK);
    let first = engine.create_realm_handle();
    run_in(&mut engine, first.index(), PROGRAM);
    let answer = run_in(&mut engine, first.index(), ASK);
    let index = first.index();
    drop(first);
    for _ in 0..3 {
        engine
            .eval("for (let i = 0; i < 64; i += 1) ({ filler: 'x' + i });")
            .expect("some churn");
        engine.run_microtasks();
        engine.collect_major();
    }
    assert!(!engine.realm_is_alive(index), "the first realm is gone");
    assert!(
        engine.code_memory().bytecode_storage.cache_only_records > 0,
        "cache-only donor allocations remain in the storage estimate"
    );
    let second = engine.create_realm_handle();
    run_in(&mut engine, second.index(), PROGRAM);
    assert_eq!(run_in(&mut engine, second.index(), ASK), answer);
    assert!(copied(&engine) >= 7);
    let storage = engine.code_memory().bytecode_storage;
    assert!(
        storage.logical_tables > storage.unique_tables,
        "copied bodies share allocations with their cached donors: {storage:?}"
    );
}

#[test]
fn shared_handlers_switches_arguments_and_flush_keep_each_realms_state() {
    let mut engine = Engine::embedded_with(Config {
        jit: false,
        ..Config::default()
    })
    .unwrap();
    let source = r"
        function f(a) {
            var before = arguments[0]; arguments[0] += 1;
            var result;
            try { switch (a) { case 2: result = before + 10; break; case 4: throw a; default: result = a; } }
            catch (e) { result = e + 20; } finally { globalThis.finished += 1; }
            return result;
        }
        globalThis.finished = 0;
    ";
    seen_once(&mut engine, source, "[f(1),f(3),f(8),finished].join('|')");
    let first = engine.create_realm_handle();
    let second = engine.create_realm_handle();
    for realm in [first.index(), second.index()] {
        run_in(&mut engine, realm, source);
        assert_eq!(
            run_in(&mut engine, realm, "[f(1),f(3),f(8),finished].join('|')"),
            "11|24|9|3"
        );
    }
    assert!(copied(&engine) > 0);
    let storage = engine.code_memory().bytecode_storage;
    assert!(storage.unique_tables < storage.logical_tables);
    engine.flush_bytecode();
    engine.collect_major();
    for realm in [first.index(), second.index()] {
        assert_eq!(
            run_in(
                &mut engine,
                realm,
                "[f(3),finished,f.toString().includes('finally')].join('|')"
            ),
            "24|4|true"
        );
    }
    assert!(engine.code_memory().bytecode_recompiled > 0);
}

/// A loader that answers from a table of texts, `./name` is the module `name`.
struct InMemory {
    files: std::collections::HashMap<String, String>,
}

impl rockjumper::host::ModuleLoader for InMemory {
    fn resolve(
        &self,
        _: &mut Engine,
        _: &str,
        specifier: &str,
    ) -> Result<String, rockjumper::host::LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(
        &self,
        _: &mut Engine,
        resolved: &str,
        _: &str,
    ) -> Result<rockjumper::host::Source, rockjumper::host::LoadError> {
        match self.files.get(resolved) {
            Some(source) => Ok(rockjumper::host::Source::Module(
                source.clone().into_bytes(),
            )),
            None => Err(format!("no module named `{resolved}`").into()),
        }
    }
}

#[test]
fn a_modules_functions_are_copied_and_read_their_own_realms_bindings() {
    let files = [
        (
            "counter",
            "export let count = 0; export function bump(by) { count += by; return count; }",
        ),
        (
            "page",
            "import { count, bump } from './counter';
                  function twice() { bump(1); return bump(1); }
                  function read() { return () => count; }
                  globalThis.answer = [twice(), twice(), read()()].join(',');",
        ),
    ];
    let mut engine = Engine::new();
    let files = files
        .iter()
        .map(|&(name, text)| (name.to_string(), text.to_string()))
        .collect();
    engine.set_module_loader(Box::new(InMemory { files }));
    let mut answers = Vec::new();
    // Held to the end, so that neither realm is collected while the other loads.
    let mut held = Vec::new();
    // The first realm's load of each text is its first sight, the second keeps, the third copies.
    for _ in 0..3 {
        let realm = engine.create_realm_handle();
        let index = realm.index();
        engine.in_realm(index, |engine| {
            if let Err(thrown) = engine.run_module_file("page") {
                let text = engine.to_rust_string(thrown).unwrap_or_default();
                panic!("the page threw {text}");
            }
            let _ = engine.run_microtasks();
        });
        answers.push(run_in(&mut engine, index, "String(globalThis.answer)"));
        held.push(realm);
    }
    assert_eq!(answers, ["2,4,4", "2,4,4", "2,4,4"]);
    assert_eq!(held.len(), 3);
    assert!(copied(&engine) >= 4, "copied {}", copied(&engine));
}

#[test]
fn a_cached_body_keeps_its_scope_names_through_majors_with_no_realm() {
    const SCOPED: &str = "function outer() { let zqxOnlyHereName = 41; return function () { return eval('zqxOnlyHereName + 1'); }; }";
    let mut engine = Engine::new();
    for _ in 0..2 {
        let realm = engine.create_realm_handle();
        run_in(&mut engine, realm.index(), SCOPED);
        assert_eq!(
            run_in(&mut engine, realm.index(), "String(outer()())"),
            "42"
        );
        let index = realm.index();
        drop(realm);
        engine.realm_disposed(index);
        engine.run_microtasks();
    }
    for _ in 0..3 {
        run(
            &mut engine,
            "for (let i = 0; i < 20000; i++) String(i) + 'x'; ''",
        );
        engine.collect_major();
    }
    let realm = engine.create_realm_handle();
    run_in(&mut engine, realm.index(), SCOPED);
    assert_eq!(
        run_in(&mut engine, realm.index(), "String(outer()())"),
        "42"
    );
    engine.collect_major();
    assert!(
        copied(&engine) >= 1,
        "the third load copied the body: {}",
        copied(&engine)
    );
}
