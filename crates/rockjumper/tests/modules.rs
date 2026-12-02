// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Modules as compiled code meets them, and the bindings they import.
//!
//! An imported binding belongs to the module that exports it.

use std::collections::HashMap;

use rockjumper::host::{LoadError, ModuleLoader, Source};
use rockjumper::{Api, Engine, Value};

/// A loader that answers from a table of texts, `./name` is the module `name`.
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

/// Runs module `entry` of `files`, answering `globalThis.answer` and compiled entries.
///
/// Once with the compiler off and once compiling every function by its seventh call.
fn both_ways(files: &[(&str, &str)], entry: &str) -> (String, String, u64) {
    let run = |compiling: bool| {
        let mut engine = Engine::new();
        if compiling {
            engine.stress_jit(7);
        } else {
            engine.set_compiling(false);
        }
        let files = files
            .iter()
            .map(|&(name, text)| (name.to_string(), text.to_string()))
            .collect();
        engine.set_module_loader(Box::new(InMemory { files }));
        if let Err(thrown) = engine.run_module_file(entry) {
            let text = engine
                .to_rust_string(thrown)
                .unwrap_or_else(|_| "something unprintable".into());
            return (format!("!! {text}"), engine.jit_counters().entered);
        }
        let _ = engine.run_microtasks();
        let answer = engine.eval("String(globalThis.answer)").expect("an answer");
        (
            engine.to_rust_string(answer).expect("a printable answer"),
            engine.jit_counters().entered,
        )
    };
    let (interpreted, _) = run(false);
    let (compiled, entered) = run(true);
    (interpreted, compiled, entered)
}

#[test]
fn a_loop_at_a_modules_top_level_runs_in_compiled_code() {
    // A module's own code runs once, entered in compiled code at its loop's header, an import read
    // live and a top-level binding in its dead zone until declared. One that awaits at its top level
    // stays in the interpreter.
    let files = [
        (
            "counter",
            "export let count = 0; export function bump() { count += 1; }",
        ),
        (
            "main",
            "import { count, bump } from 'counter';\n\
             let total = 0, dead = 'none';\n\
             for (let i = 0; i < 50000; i++) {\n\
               bump(); total += count % 7;\n\
               if (i === 49999) { try { later; } catch (e) { dead = e.name; } }\n\
             }\n\
             let later = 1;\n\
             globalThis.answer = [total, count, dead, typeof this].join();",
        ),
        (
            "awaiting",
            "let sum = 0; for (let i = 0; i < 50000; i++) { sum += i % 5; if (i === 100) await null; }\n\
             globalThis.answer += ',' + sum;",
        ),
    ];
    let run = |compiling: bool| {
        let mut engine = Engine::new();
        if compiling {
            engine.stress_jit(7);
        } else {
            engine.set_compiling(false);
        }
        let files = files
            .iter()
            .map(|&(name, text)| (name.to_string(), text.to_string()))
            .collect();
        engine.set_module_loader(Box::new(InMemory { files }));
        engine.run_module_file("main").expect("the module runs");
        let _ = engine.run_microtasks();
        let entries = engine.jit_counters().loop_entries;
        engine.run_module_file("awaiting").expect("the module runs");
        let _ = engine.run_microtasks();
        let answer = engine.eval("String(globalThis.answer)").expect("an answer");
        (
            engine.to_rust_string(answer).expect("a printable answer"),
            entries,
        )
    };
    let (interpreted, _) = run(false);
    let (compiled, entries) = run(true);
    assert_eq!(interpreted, "150003,50000,ReferenceError,undefined,100000");
    assert_eq!(compiled, interpreted);
    assert!(entries > 0, "the module's loop was entered compiled");
}

#[test]
fn compiled_code_reads_an_import_as_the_binding_it_names() {
    let files = [
        ("todos", "export const todos = { en: ['a', 'b'] };"),
        (
            "counter",
            "export let count = 0; export function bump() { count += 1; }",
        ),
        ("deep", "export const deep = 7;"),
        ("middle", "export { deep } from './deep';"),
        (
            "named",
            "export default function twice(x) { return 2 * x; }",
        ),
        ("value", "export default 40 + 2;"),
        (
            "page",
            "
import { todos } from './todos';
import { count, bump } from './counter';
import { deep } from './middle';
import twice from './named';
import answer from './value';
function get(lang, i) { const list = todos[lang] ?? todos.en; return list[i % list.length]; }
function read() { return count; }
function nested() { return () => deep + answer; }
function call(i) { return twice(i); }
let last;
let sum = 0;
let inner = 0;
for (let turn = 0; turn < 2000; turn++) {
  last = get('ja', turn);
  sum += read() + count + call(turn) - 2 * turn;
  inner += nested()();
}
bump();
let after = 0;
for (let turn = 0; turn < 2000; turn++) after += read() + count;
globalThis.answer = [last, sum, inner, after].join(' ');
",
        ),
    ];
    let (interpreted, compiled, entered) = both_ways(&files, "page");
    let expected = "b 0 98000 4000";
    assert_eq!(interpreted, expected, "interpreted");
    assert_eq!(compiled, expected, "compiled");
    assert!(entered > 0, "nothing was compiled");
}

#[test]
fn an_import_read_before_its_module_ran_throws_in_compiled_code_too() {
    let files = [
        (
            "early",
            "
import { late } from './late';
export function peek() { try { return late; } catch (error) { return error.constructor.name; } }
let seen = '';
for (let turn = 0; turn < 2000; turn++) seen = peek();
globalThis.before = seen;
",
        ),
        (
            "late",
            "import { peek } from './early'; export const late = 'late'; globalThis.answer = before + ' ' + peek();",
        ),
    ];
    let (interpreted, compiled, entered) = both_ways(&files, "late");
    let expected = "ReferenceError late";
    assert_eq!(interpreted, expected, "interpreted");
    assert_eq!(compiled, expected, "compiled");
    assert!(entered > 0, "nothing was compiled");
}

#[test]
fn a_waiting_modules_last_expression_is_no_value_it_settles_with() {
    // The last statement's value is a thenable and a promise that never settles. A module's body
    // has no completion value, so neither is waited for and the importer runs.
    let files = [
        (
            "thenable",
            "await 1; globalThis.log = []; ({ then(resolve) { log.push('then'); resolve(); } });",
        ),
        ("pending", "await 1; new Promise(() => {});"),
        (
            "main",
            "import './thenable'; import './pending'; globalThis.answer = 'ran ' + log.length;",
        ),
    ];
    let (interpreted, compiled, _) = both_ways(&files, "main");
    assert_eq!(interpreted, "ran 0", "interpreted");
    assert_eq!(compiled, "ran 0", "compiled");
}

#[test]
fn a_modules_for_await_waits_for_each_step_and_its_close() {
    let files = [
        (
            "counted",
            "
export let total = 0;
export const log = [];
const steps = {
    [Symbol.asyncIterator]() {
        let i = 0;
        return {
            next() { i++; return Promise.resolve({ value: i, done: i > 5 }); },
            return() { return Promise.resolve().then(() => { log.push('closed'); return { done: true }; }); },
        };
    },
};
for await (const v of steps) { total += v; if (v === 4) break; }
log.push('after');
for await (const v of [Promise.resolve(1), 2]) total += v * 100;
",
        ),
        ("main", "import { total, log } from './counted'; globalThis.answer = total + ' ' + log.join(',');"),
    ];
    let (interpreted, compiled, _) = both_ways(&files, "main");
    let expected = "310 closed,after";
    assert_eq!(interpreted, expected, "interpreted");
    assert_eq!(compiled, expected, "compiled");
}

/// Runs module `m0` of a chain of `count` modules made by `link`, on a thread of `stack` bytes,
/// answering `globalThis.answer` or the name of what it threw.
fn chained(count: usize, stack: usize, link: fn(usize, usize) -> String) -> String {
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let files = (0..count)
                .map(|at| (format!("m{at}"), link(at, count)))
                .collect();
            let mut engine = Engine::new();
            // A recursion ends where the thread's machine stack does, not at a count of calls or
            // at the engine's own budget below where it began.
            engine.set_max_call_depth(usize::MAX);
            engine.set_stack_budget(usize::MAX);
            // In the interpreter, which asks the namespace at the read, not when it compiles it.
            engine.set_compiling(false);
            engine.set_module_loader(Box::new(InMemory { files }));
            match engine.run_module_file("m0") {
                Ok(_) => {
                    let _ = engine.run_microtasks();
                    let answer = engine.eval("String(globalThis.answer)").expect("an answer");
                    engine.to_rust_string(answer).expect("a printable answer")
                }
                Err(thrown) => {
                    let shown = engine
                        .to_rust_string(thrown)
                        .unwrap_or_else(|_| "something unprintable".into());
                    format!("!! {shown}")
                }
            }
        })
        .expect("a thread")
        .join()
        .expect("the thread ends rather than overflowing its stack")
}

#[test]
fn an_import_chain_deeper_than_the_stack_ends_in_a_range_error() {
    // Each module imports the next, and the walk that loads them compiles one a level, linking and
    // evaluating going as deep. A quarter megabyte holds a few thousand levels at most.
    let answer = chained(20_000, 256 << 10, |at, count| {
        if at + 1 < count {
            format!(
                "import {{ v as w }} from './m{}'; export const v = w + 1; globalThis.answer = v;",
                at + 1
            )
        } else {
            "export const v = 0;".to_string()
        }
    });
    assert!(
        answer == "19999" || answer.contains("Maximum call stack size exceeded"),
        "{answer}"
    );
}

/// Recurses on the machine stack until less than `left` of the `size` bytes below `top` remain,
/// then runs `then` there.
fn near_the_stack_end(top: usize, size: usize, left: usize, then: &mut dyn FnMut()) {
    let pad = std::hint::black_box([0u8; 4096]);
    let here = std::hint::black_box(&pad).as_ptr() as usize;
    if top - here < size - left {
        near_the_stack_end(top, size, left, then);
        // Held past the call, so that no tail call takes this frame for the next.
        std::hint::black_box(&pad);
        return;
    }
    then();
}

/// Runs `body` on a thread of `size` bytes, handed an engine that may use all of it and where the
/// thread's stack begins.
fn on_a_thread<T: Send + 'static>(
    size: usize,
    body: impl FnOnce(&mut Engine, usize) -> T + Send + 'static,
) -> T {
    std::thread::Builder::new()
        .stack_size(size)
        .spawn(move || {
            let marker = std::hint::black_box(0u8);
            let top = std::ptr::from_ref(std::hint::black_box(&marker)).addr();
            let mut engine = Engine::new();
            engine.set_stack_budget(usize::MAX);
            body(&mut engine, top)
        })
        .expect("a thread")
        .join()
        .expect("the thread ends rather than overflowing its stack")
}

/// Modules `m0` up to `m{count - 1}` that the host links itself, each importing at most the next.
fn host_linked_chain(
    engine: &mut Engine,
    count: usize,
    text: impl Fn(usize) -> String,
) -> Vec<u32> {
    let ids = host_chain(engine, count, text);
    engine.link_module(ids[0]).expect("the chain links");
    ids
}

/// The same, compiled and supplied but not linked.
fn host_chain(engine: &mut Engine, count: usize, text: impl Fn(usize) -> String) -> Vec<u32> {
    let ids: Vec<u32> = (0..count)
        .map(|at| {
            engine
                .compile_module(&format!("m{at}"), &text(at))
                .expect("the module compiles")
        })
        .collect();
    for at in 0..count - 1 {
        if !engine.module_requests(ids[at]).is_empty() {
            assert!(
                engine.supply_module(ids[at], 0, ids[at + 1]),
                "m{at}'s import"
            );
        }
    }
    ids
}

/// The machine stack the chain tests run on, and how many modules they chain.
const CHAIN_STACK: usize = 64 << 20;
const CHAIN: usize = 20_000;

/// What linking or evaluating the chain `text` makes answered, run where the machine stack is all
/// but spent, `link` first where `linked` is false.
fn chain_near_the_stack_end(linked: bool, text: fn(usize) -> String) -> String {
    on_a_thread(CHAIN_STACK, move |engine, top| {
        let ids = if linked {
            host_linked_chain(engine, CHAIN, text)
        } else {
            host_chain(engine, CHAIN, text)
        };
        let mut answer = Ok(Value::UNDEFINED);
        near_the_stack_end(top, CHAIN_STACK, 640 << 10, &mut || {
            answer = if linked {
                engine.evaluate_module(ids[0])
            } else {
                engine.link_module(ids[0]).map(|()| Value::UNDEFINED)
            };
        });
        // A module that throws in its evaluation keeps the error and rejects its promise.
        let thrown = match answer {
            Ok(_) if engine.module_status(ids[0]) == "errored" => engine.module_error(ids[0]),
            Ok(_) => return engine.module_status(ids[0]).to_string(),
            Err(thrown) => thrown,
        };
        engine
            .to_rust_string(thrown)
            .unwrap_or_else(|_| "something unprintable".into())
    })
}

#[test]
fn an_import_chain_linked_where_the_stack_is_nearly_spent_ends_in_a_range_error() {
    let answer = chain_near_the_stack_end(false, |at| {
        if at + 1 < CHAIN {
            format!("import 'm{}';", at + 1)
        } else {
            String::new()
        }
    });
    assert!(
        answer.contains("Maximum call stack size exceeded"),
        "{answer}"
    );
}

#[test]
fn an_import_chain_evaluated_where_the_stack_is_nearly_spent_ends_in_a_range_error() {
    let answer = chain_near_the_stack_end(true, |at| {
        if at + 1 < CHAIN {
            format!("import 'm{}';", at + 1)
        } else {
            String::new()
        }
    });
    assert!(
        answer.contains("Maximum call stack size exceeded"),
        "{answer}"
    );
}

#[test]
fn a_namespace_made_where_the_stack_is_nearly_spent_walks_a_long_star_chain() {
    // `export *` a module a level, the names listed and the far one resolved where the machine
    // stack is all but spent, which a walk of the chain on that stack would overflow.
    let answer = on_a_thread(CHAIN_STACK, |engine, top| {
        let ids = host_linked_chain(engine, CHAIN, |at| {
            if at + 1 < CHAIN {
                format!("export * from 'm{}';", at + 1)
            } else {
                "export const x = 'far'; export default 'not re-exported';".to_string()
            }
        });
        let _ = engine.evaluate_module(ids[0]).expect("the chain runs");
        let mut made = Value::UNDEFINED;
        near_the_stack_end(top, CHAIN_STACK, 192 << 10, &mut || {
            made = engine.module_namespace(ids[1]);
        });
        let global = engine.global_object();
        let key = engine.key("made");
        Api::set(engine, global, key, made).expect("the namespace kept");
        let read = engine
            .eval("Object.keys(made).join() + ':' + made.x")
            .expect("the namespace read");
        engine.to_rust_string(read).expect("a string")
    });
    assert_eq!(answer, "x:far", "a star passes on no default");
}

#[test]
fn a_long_chain_waiting_on_one_awaiting_module_runs_where_the_stack_is_nearly_spent() {
    // Only the last module awaits, every one above waits on it alone, and its finish gathers them
    // all and runs them, where the machine stack has room for a body but not for a walk of them.
    let (status, ran) = on_a_thread(CHAIN_STACK, |engine, top| {
        let ids = host_linked_chain(engine, CHAIN, |at| {
            if at + 1 < CHAIN {
                format!(
                    "import 'm{}'; globalThis.ran = (globalThis.ran ?? 0) + 1;",
                    at + 1
                )
            } else {
                "await 0;".to_string()
            }
        });
        let _ = engine.evaluate_module(ids[0]).expect("the chain begins");
        near_the_stack_end(top, CHAIN_STACK, 640 << 10, &mut || {
            let _ = engine.run_microtasks();
        });
        let ran = engine
            .eval_to_string("String(globalThis.ran)")
            .expect("a count");
        (engine.module_status(ids[0]), ran)
    });
    assert_eq!((status, ran.as_str()), ("evaluated", "'19999'"));
}

#[test]
fn a_long_chain_waiting_on_one_awaiting_module_that_throws_is_rejected_where_the_stack_is_nearly_spent()
 {
    // The same, the last one throwing after its `await`, the error handed up the whole chain.
    let status = on_a_thread(CHAIN_STACK, |engine, top| {
        let ids = host_linked_chain(engine, CHAIN, |at| {
            if at + 1 < CHAIN {
                format!("import 'm{}';", at + 1)
            } else {
                "await 0; throw new Error('the last one');".to_string()
            }
        });
        let _ = engine.evaluate_module(ids[0]).expect("the chain begins");
        near_the_stack_end(top, CHAIN_STACK, 640 << 10, &mut || {
            let _ = engine.run_microtasks();
        });
        engine.module_status(ids[0])
    });
    assert_eq!(status, "errored");
}

#[test]
fn a_namespace_lists_its_names_in_code_unit_order() {
    // U+FFFF is one code unit above every surrogate, U+10000 two below them, so it sorts first,
    // which an order of code points or of UTF-8 bytes puts the other way.
    let files = [
        (
            "names",
            r#"const a = 1, b = 2; export { a as "\u{FFFF}", b as "\u{10000}" };"#,
        ),
        (
            "main",
            "import * as ns from 'names';\n\
             globalThis.answer = Object.keys(ns).map((k) => k.codePointAt(0).toString(16)).join() + ':' + ns['\\u{10000}'];",
        ),
    ];
    let (interpreted, compiled, _) = both_ways(&files, "main");
    assert_eq!(interpreted, "10000,ffff:2");
    assert_eq!(compiled, interpreted);
}

/// `(module (func (export "f") (result i32) i32.const 7))`.
const SEVEN: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, 0x03,
    0x02, 0x01, 0x00, 0x07, 0x05, 0x01, 0x01, 0x66, 0x00, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41,
    0x07, 0x0b,
];

/// A loader whose `seven.wasm` is [`SEVEN`], `bad.wasm` no module and `main` the text given.
struct WithWasm(String);

impl ModuleLoader for WithWasm {
    fn resolve(&self, _: &mut Engine, _: &str, specifier: &str) -> Result<String, LoadError> {
        Ok(specifier.trim_start_matches("./").to_string())
    }

    fn load(&self, _: &mut Engine, resolved: &str, _: &str) -> Result<Source, LoadError> {
        match resolved {
            "seven.wasm" => Ok(Source::Wasm(SEVEN.to_vec())),
            "bad.wasm" => Ok(Source::Wasm(b"no module".to_vec())),
            "main" => Ok(Source::Module(self.0.clone().into_bytes())),
            _ => Err(format!("no module named `{resolved}`").into()),
        }
    }
}

/// Runs `main` beside the two WebAssembly modules, answering `globalThis.answer` or the error.
fn with_wasm(main: &str) -> String {
    let mut engine = Engine::new();
    engine.set_module_loader(Box::new(WithWasm(main.to_string())));
    if let Err(thrown) = engine.run_module_file("main") {
        return format!("!! {}", engine.to_rust_string(thrown).expect("printable"));
    }
    let _ = engine.run_microtasks();
    let answer = engine.eval("String(globalThis.answer)").expect("an answer");
    engine.to_rust_string(answer).expect("a printable answer")
}

#[test]
fn a_webassembly_module_is_imported_as_its_source_and_only_so() {
    let answer = with_wasm(
        "import source seven from './seven.wasm';\n\
         const again = await import.source('./seven.wasm');\n\
         const answers = [seven instanceof WebAssembly.Module, seven === again,\n\
             new WebAssembly.Instance(seven).exports.f()];\n\
         for (const ask of [() => import('./seven.wasm'), () => import.defer('./seven.wasm'),\n\
             () => import.source('./bad.wasm')]) {\n\
             try { await ask(); answers.push('loaded'); } catch (e) { answers.push(e.name); }\n\
         }\n\
         globalThis.answer = answers.join();",
    );
    assert_eq!(answer, "true,true,7,Error,Error,CompileError");
    assert_eq!(
        with_wasm("import './seven.wasm';"),
        "!! Error: WebAssembly modules are only supported in source phase imports"
    );
}

#[test]
fn a_module_of_many_exports_is_linked_and_named_in_linear_time() {
    use std::fmt::Write as _;
    // Each name an import or a namespace resolved searched the module's list of exports.
    let count = 60_000;
    let mut big = String::new();
    let mut names = Vec::with_capacity(count);
    for at in 0..count {
        writeln!(big, "export const e{at} = {at};").expect("a String takes every write");
        names.push(format!("e{at}"));
    }
    let main = format!(
        "import {{ {} }} from './big.mjs';\nimport * as ns from './big.mjs';\nglobalThis.answer = Object.keys(ns).length + e{};",
        names.join(", "),
        count - 1
    );
    let mut engine = Engine::new();
    let files = HashMap::from([("big.mjs".to_string(), big), ("main.mjs".to_string(), main)]);
    engine.set_module_loader(Box::new(InMemory { files }));
    let started = std::time::Instant::now();
    engine.run_module_file("main.mjs").expect("it runs");
    let took = started.elapsed();
    let answer = engine.eval("String(globalThis.answer)").expect("an answer");
    assert_eq!(engine.to_rust_string(answer).expect("a string"), "119999");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) {
        20_000
    } else {
        2_000
    });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_long_chain_of_re_exports_is_linked_in_linear_time() {
    // Every module of the chain checked its own re-export by walking the rest of the chain, each
    // step searching the list of the names on the way.
    let count = 4_000;
    let mut files = HashMap::new();
    for at in 0..count {
        let text = if at + 1 == count {
            "export const x = 1;".to_string()
        } else {
            format!("export {{ x }} from './m{}.mjs';", at + 1)
        };
        files.insert(format!("m{at}.mjs"), text);
    }
    files.insert(
        "main.mjs".to_string(),
        "import { x } from './m0.mjs';\nglobalThis.answer = x;".to_string(),
    );
    // A module a level of the machine stack as the link walks the chain.
    let (answer, took) = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut engine = Engine::new();
            engine.set_stack_budget(192 << 20);
            engine.set_module_loader(Box::new(InMemory { files }));
            let started = std::time::Instant::now();
            engine.run_module_file("main.mjs").expect("it runs");
            let took = started.elapsed();
            let answer = engine.eval("String(globalThis.answer)").expect("an answer");
            (engine.to_rust_string(answer).expect("a string"), took)
        })
        .expect("a thread")
        .join()
        .expect("it ends");
    assert_eq!(answer, "1");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) {
        20_000
    } else {
        1_000
    });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_module_asking_for_many_modules_is_compiled_in_linear_time() {
    use std::fmt::Write as _;
    // Each specifier was searched for among those the module had asked for before it.
    let count = 80_000;
    let mut main = String::new();
    let mut files = HashMap::new();
    for at in 0..count {
        writeln!(main, "import './l{at}.mjs';").expect("a String takes every write");
        files.insert(format!("l{at}.mjs"), String::new());
    }
    main.push_str("globalThis.answer = 'asked';");
    files.insert("main.mjs".to_string(), main);
    let mut engine = Engine::new();
    engine.set_module_loader(Box::new(InMemory { files }));
    let started = std::time::Instant::now();
    engine.run_module_file("main.mjs").expect("it runs");
    let took = started.elapsed();
    let answer = engine.eval("String(globalThis.answer)").expect("an answer");
    assert_eq!(engine.to_rust_string(answer).expect("a string"), "asked");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) {
        20_000
    } else {
        2_000
    });
    assert!(took < most, "{took:?}");
}
