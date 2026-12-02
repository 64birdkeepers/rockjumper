// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tests of the built shell binary.

use std::process::Command;

/// Runs `-e source` and returns both output streams and whether it panicked.
fn run(source: &str) -> (String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--expose-gc", "-e", source])
        .output()
        .expect("the shell runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let panicked = text.contains("panicked");
    (text, panicked)
}

#[test]
fn the_consoles_stats_are_a_figure_a_line() {
    use std::io::Write as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the shell runs");
    child
        .stdin
        .take()
        .expect("a pipe")
        .write_all(b".stats\n")
        .expect("the command is written");
    let out = child.wait_with_output().expect("the shell ends");
    let text = String::from_utf8_lossy(&out.stdout);
    let figures: Vec<&str> = text
        .lines()
        .skip_while(|line| !line.starts_with("stack "))
        .collect();
    let names: Vec<&str> = figures
        .iter()
        .map(|figure| figure.split(' ').next().unwrap_or(""))
        .collect();
    for name in [
        "stack",
        "frames",
        "objects",
        "shapes",
        "heap",
        "functions",
        "codes",
    ] {
        assert!(names.contains(&name), "no {name} line in {text:?}");
    }
    assert!(
        figures.iter().all(|figure| !figure.contains("  ")),
        "a line with two figures in {text:?}"
    );
}

#[test]
fn a_refused_address_space_ends_the_run_with_its_reason() {
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["-e", "print(1)"])
        .env("ROCKJUMPER_GC_REFUSE_CAGE", "1")
        .output()
        .expect("the shell runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert_eq!(text, "the system refused an engine's address space\n");
}

#[test]
fn every_unhandled_rejection_is_reported_though_reporting_one_collects() {
    // Printing the first reason runs its `toString`, which collects while the second is held.
    let (text, panicked) = run("Promise.reject({ toString() { gc(); return 'first'; } }); \
         Promise.reject({ toString() { return 'second'; } });");
    assert!(!panicked, "{text}");
    assert!(text.contains("first") && text.contains("second"), "{text}");
    assert!(
        text.contains("2 pending unhandled Promise rejection(s) detected."),
        "{text}"
    );
}

#[test]
fn the_shell_nests_as_deep_as_its_stack_allows() {
    // The engine's thread has a large stack, and past its count the answer is an error, not a
    // fault.
    let (out, panicked) = run("var a = {}; a.b = a; \
         const deep = (text) => { try { (0, eval)(text); return 'ok'; } catch (e) { return e.name; } }; \
         print([deep('a' + '.b'.repeat(20000)), deep('('.repeat(12000) + '1' + ')'.repeat(12000)), \
                deep('function F() { return F } ' + 'new '.repeat(20000) + 'F'), deep('('.repeat(1000000) + '1' + ')'.repeat(1000000))].join())");
    assert!(!panicked && out.contains("ok,ok,ok,RangeError"), "{out}");
}

#[test]
fn a_suite_that_tells_shells_apart_by_their_globals_finds_one_shell() {
    // JetStream's shell setup reads through `read` when `Realm` exists, and through
    // `readRelativeToScript` and `scriptArgs` when `newGlobal` does, which this shell lacks.
    let (out, panicked) = run(
        "const realms = typeof Realm !== 'undefined'; if (realms) globalThis.readFile = read; \
         if (typeof newGlobal !== 'undefined') { globalThis.readFile = readRelativeToScript; \
         globalThis.arguments = scriptArgs; } print(realms, readFile === read)",
    );
    assert!(!panicked && out.trim() == "true true", "{out}");
}

#[test]
fn the_shell_names_itself_in_the_errors_it_writes() {
    let folder = std::env::temp_dir().join(format!("rockjumper-names-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a scratch folder");
    let main = folder.join("main.mjs");
    std::fs::write(&main, "import './missing.mjs';").expect("the module written");
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .arg(&main)
        .output()
        .expect("the shell runs");
    std::fs::remove_dir_all(&folder).expect("the scratch folder removed");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("rockjumper: Error reading module from") && !text.contains("d8:"),
        "{text}"
    );
}

#[test]
fn a_copy_of_console_keeps_its_methods() {
    let (out, panicked) = run(
        "print(typeof Object.assign({}, console).assert, Object.keys(console).includes('log'))",
    );
    assert!(!panicked && out.contains("function true"), "{out}");
}

#[test]
fn a_disposed_realm_goes_once_the_next_is_made() {
    // A harness disposes a realm while still holding what it made, and lets go before the next.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .env("ROCKJUMPER_GC_OLD_HEADROOM_MB", "0")
        .args([
            "--expose-gc",
            "-e",
            "var realm = Realm.create(); \
             var held = Realm.eval(realm, 'var made = []; for (var i = 0; i < 200000; i++) made.push({ i }); made'); \
             var ref = new WeakRef(held); gc(); \
             setTimeout(() => { Realm.dispose(realm); held = null; Realm.create(); print(ref.deref() === undefined); });",
        ])
        .output()
        .expect("the shell runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text.trim(),
        "true",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_fuzzed_program_finds_nothing_that_changes_the_machine() {
    let shown = |flags: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(flags)
            .args(["-e", "print(typeof os, typeof writeFile, typeof read)"])
            .output()
            .expect("the shell runs");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert_eq!(shown(&[]), "object function function");
    assert_eq!(shown(&["--fuzzing"]), "undefined undefined function");
}

#[test]
fn a_second_isolate_makes_its_realms_on_an_engine_of_its_own() {
    // The global proxy class and the realms belong to the first engine.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["-e", "print(typeof Realm.create())", "--isolate", "-e"])
        .arg("print(typeof Realm.createAllowCrossRealmAccess(), Realm.global(1) === Realm.global(1))")
        .output()
        .expect("the shell runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked"));
    assert_eq!(text.trim(), "number\nnumber true");
}

#[test]
fn a_fuzzer_or_disable_abortjs_hears_of_an_asked_abort_and_goes_on() {
    // A program may ask for the abort, which a fuzzer would take for an engine crash.
    let run = |flags: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(flags)
            .args(["--allow-natives-syntax", "-e"])
            .arg("globalThis['%AbortJS']('asked'); print('after')")
            .output()
            .expect("the shell runs")
    };
    for flags in [&["--fuzzing"][..], &["--disable-abortjs"][..]] {
        let out = run(flags);
        assert!(out.status.success(), "{flags:?} {:?}", out.status);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "after");
        assert!(String::from_utf8_lossy(&out.stderr).contains("[disabled] abort: asked"));
    }
    let asked = run(&[]);
    assert!(
        !asked.status.success(),
        "without either the abort ends the process"
    );
    assert!(String::from_utf8_lossy(&asked.stdout).contains("abort: asked"));
}

#[test]
fn a_built_in_walking_an_endless_iterator_stops_at_the_heap_budget() {
    // Each element queues a job that runs after the walk, and the compiled `next` has no loop, so
    // only the walk's calls can collect.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const result = { value: 1, done: false };\n\
             const endless = { [Symbol.iterator]() { return { next() { return result; } }; } };\n\
             Promise.all(endless).catch(() => {}); print('walked')",
        )
        .output()
        .expect("the shell runs");
    assert!(
        out.status.success(),
        "{:?} {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().next(),
        Some("walked")
    );
}

#[test]
fn a_map_or_set_of_numbers_stops_at_the_heap_budget() {
    // Numbers make no cells, only the table grows, which the collection trigger must count.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "function fill(table, add) {\n\
               try { for (let i = 0;; i++) add.call(table, i, i); }\n\
               catch (e) { return `${e.message} ${table.size < 2 ** 23}`; }\n\
             }\n\
             print(fill(new Map(), Map.prototype.set));\n\
             print(fill(new Set(), Set.prototype.add));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: the heap is full true\nout of memory: the heap is full true\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_copy_of_a_sparse_array_asks_the_heap_budget_first() {
    // `toReversed`, `with` and `toSpliced` of an array-like count their index list against the
    // budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "function copied(copy) {\n\
               const sparse = []; sparse.length = 2 ** 24;\n\
               try { copy(sparse); return 'copied'; } catch (e) { return e.message; }\n\
             }\n\
             for (const copy of [(a) => a.toReversed(), (a) => a.with(0, 1), (a) => a.toSpliced(0, 0)]) {\n\
               print(copied(copy));\n\
             }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: too many elements to gather\n".repeat(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_built_in_growing_an_array_stops_at_the_hosts_budget() {
    // `fill` over holes and `Array.from` of a length count the run they grow against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "function grown(grow) { try { grow(); return 'grown'; } catch (e) { return e.message; } }\n\
             print(grown(() => new Array(2 ** 25).fill(0)));\n\
             print(grown(() => Array.from({ length: 2 ** 25 })));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: the heap is full\nout of memory: too many elements to gather\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_chain_of_delegating_generators_goes_as_deep_as_the_stack_allows() {
    // A deep `yield*` chain overflows with a `RangeError`, not a crash.
    let depth = if cfg!(debug_assertions) { 1000 } else { 5000 };
    let (text, panicked) = run(&format!(
        "function* g(n) {{ if (n) yield* g(n - 1); else yield 1 }} print([...g({depth})].length)"
    ));
    assert!(!panicked, "{text}");
    assert_eq!(text.trim(), "1");
}

#[test]
fn a_grouping_of_an_endless_source_stops_at_the_heap_budget() {
    // Groups held in Rust lists count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const endless = () => ({ [Symbol.iterator]() { const r = { value: 1, done: false }; return { next() { return r; } }; } });\n\
             for (const group of [Object.groupBy, Map.groupBy]) {\n\
               try { group(endless(), (x) => x); print('grouped'); } catch (e) { print(e.message); }\n\
             }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: too many elements to gather\n".repeat(2),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_helper_passing_empty_inner_iterators_holds_only_the_one_it_is_in() {
    // `flatMap` and `Iterator.concat` do not keep every inner iterator they opened alive.
    let flat = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=32", "--max-steps=10000000", "-e"])
        .arg(
            "try { Iterator.from({ next() { return { value: 1, done: false }; } }).flatMap(() => []).next(); print('returned'); }\n\
             catch (e) { print(e.message); }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&flat.stdout),
        "this program ran for too long\n",
        "{}",
        String::from_utf8_lossy(&flat.stderr)
    );
    let concat = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=128", "-e"])
        .arg(
            "const empty = []; const items = Array(2e6).fill(empty);\n\
             try { print(String(Iterator.concat(...items).next().done)); } catch (e) { print(e.message); }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&concat.stdout),
        "true\n",
        "{}",
        String::from_utf8_lossy(&concat.stderr)
    );
}

#[test]
fn a_split_into_more_pieces_than_the_budget_holds_is_refused_before_they_are_gathered() {
    // The pieces of a `split` count against the budget before the array is made.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return 'len ' + f().length; } catch (e) { return e.message; } };\n\
             print([t(() => 'ab'.repeat(2 ** 24).split('')), t(() => 'a,'.repeat(2 ** 24).split(',')),\n\
                    t(() => 'a,b,c'.split(',')), t(() => 'x'.repeat(1e7).split('y')),\n\
                    t(() => 'ab'.repeat(2 ** 24).split('', 5))].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: too many elements to gather | out of memory: too many elements to gather | len 3 | len 1 | len 5\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The same from compiled code.
    let hot = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "function f(s) { return s.split(',').length; }\n\
             let n = 0; for (let i = 0; i < 200000; i++) n += f('a,b,c');\n\
             let r; try { r = f('a,'.repeat(2 ** 24)); } catch (e) { r = e.message; }\n\
             print(n + ' ' + r + ' ' + f('x,y'));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&hot.stdout),
        "600000 out of memory: too many elements to gather 2\n",
        "{}",
        String::from_utf8_lossy(&hot.stderr)
    );
}

#[test]
fn matches_and_code_points_past_the_budget_are_refused_before_they_are_gathered() {
    // Lists gathered in Rust before the answer is built count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const s = 'a'.repeat(2 ** 25);\n\
             const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             print([t(() => s.replaceAll('a', '').length), t(() => s.replace(/a/g, '').length),\n\
                    t(() => s.replace(/(a)/g, '').length), t(() => s.match(/a/g).length),\n\
                    t(() => s.match(/a|b/g).length), t(() => Array.from(s).length), t(() => [...s].length),\n\
                    t(() => 'abcabc'.replaceAll('b', 'x') + 'abcabc'.replace(/b/g, 'y') + 'abc'.match(/b|c/g) + [...'x😀'].length)].join('|'));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{}axcaxcaycaycb,c2\n", "out of memory|".repeat(7)),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn what_a_caught_throw_left_in_its_frame_is_free_to_go() {
    // A `try` block's bindings and a `catch` parameter are released when the block ends.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const after = () => { const kept = []; for (let i = 0; i < 40; i++) kept.push(new Array(1 << 16).fill(i)); return kept.length; };\n\
             const said = (f) => { try { return String(f()); } catch (e) { return e.name; } };\n\
             const seen = [];\n\
             try { 'ab'.repeat(2 ** 24 + 2 ** 23).split(''); } catch (e) { seen.push(e.name); }\n\
             seen.push(said(after));\n\
             try { let big = 'ab'.repeat(2 ** 24 + 2 ** 23); big.split(''); } catch (e) { seen.push(e.name); }\n\
             seen.push(said(after));\n\
             try { 'ab'.repeat(2 ** 24 + 2 ** 23).normalize(Symbol()); } catch (e) { seen.push(e.name); }\n\
             seen.push(said(after));\n\
             print(seen.join(' '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "RangeError 40 RangeError 40 TypeError 40\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_segmentation_past_the_budget_is_refused_before_its_lists_are_made() {
    // The segmenter's lists count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const s = 'ab c. '.repeat(5 << 20); let r;\n\
             try { for (const seg of new Intl.Segmenter('en', { granularity: 'word' }).segment(s)) break; r = 'iterated'; } catch (e) { r = e.message.split(':')[0]; }\n\
             print(r + ' ' + [...new Intl.Segmenter('en', { granularity: 'word' }).segment('Hello, wörld!')].map((x) => x.segment).join('/'));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory Hello/,/ /wörld/!\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_list_format_s_parts_past_the_budget_are_refused() {
    // `Intl.ListFormat` counts its parts against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             print([t(() => new Intl.ListFormat('en').formatToParts(Array(3e6).fill('ab')).length),\n\
                    t(() => new Intl.ListFormat('en').formatToParts(['a', 'b', 'c']).map((p) => p.type + ':' + p.value).join())].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory | element:a,literal:, ,element:b,literal:, and ,element:c\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn groupings_into_more_groups_than_the_budget_holds_are_refused() {
    // Each group's key, list and table entry count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             const many = Array.from({ length: 1e6 }, (_, i) => i);\n\
             print([t(() => Object.keys(Object.groupBy(many, (x) => x)).length), t(() => Map.groupBy(many, (x) => x).size),\n\
                    t(() => JSON.stringify(Object.groupBy(many.slice(0, 5), (x) => x % 2))), t(() => Map.groupBy(many.slice(0, 5), (x) => x % 2).size)].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory | out of memory | {\"0\":[0,2,4],\"1\":[1,3]} | 2\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_document_parsed_past_the_budget_is_refused() {
    // `JSON.parse` counts its objects and arrays against the budget, with or without a reviver.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             const text = '[' + '{},'.repeat(6e6) + '{}]';\n\
             print([t(() => JSON.parse(text).length), t(() => JSON.parse(text, (k, v) => v).length),\n\
                    t(() => JSON.stringify(JSON.parse('{\"a\":[1,{\"b\":null}]}')))].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory | out of memory | {\"a\":[1,{\"b\":null}]}\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn keys_entries_and_descriptors_past_the_budget_are_refused_before_they_are_made() {
    // `Object.keys`, `entries` and `getOwnPropertyDescriptors` count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             const many = new Array(3e6).fill(1);\n\
             print([t(() => Object.keys(many).length), t(() => Object.keys(new Uint8Array(3e6)).length),\n\
                    t(() => Object.entries(many).length), t(() => Object.keys(Object.getOwnPropertyDescriptors(many.slice(0, 1e6))).length),\n\
                    t(() => Object.keys([5, 6]).join()), t(() => Object.keys(new Uint8Array(2)).join()), t(() => JSON.stringify(Object.entries([5]))),\n\
                    t(() => Object.keys(Object.getOwnPropertyDescriptors([5])).join())].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory | out of memory | out of memory | out of memory | 0,1 | 0,1 | [[\"0\",5]] | 0,length\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_length_alone_reserves_no_run_past_the_budget() {
    // A large array length reserves no memory up front.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             const keep = [];\n\
             print([t(() => { for (let i = 0; i < 20; i++) keep.push(new Array(3e7)); return keep.length; }),\n\
                    t(() => { for (let i = 0; i < 20; i++) { const a = []; a.length = 3e7; keep.push(a); } return keep.length; }),\n\
                    t(() => { const a = keep[3]; a[5] = 1; a[29999999] = 2; return [a.length, a.indexOf(1), 5 in a, 0 in a, a.at(-1)].join(); })].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20 | 40 | 30000000,5,true,false,2\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn loops_that_leave_only_garbage_run_on_under_a_tight_budget() {
    // The heap's figure leaves out what sweeps already freed, so a loop of short-lived allocations
    // stays under the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=16", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.message; } };\n\
             print([t(() => { let n = 0; for (let i = 0; i < 2e5; i++) n += eval('1 + ' + i); return n; }),\n\
                    t(() => { const a = new Array(10000).fill(0); let s = 0; for (let i = 0; i < 2000; i++) s += JSON.parse('[' + a.join(',') + ']').length; return s; }),\n\
                    t(() => { let s = 0; for (let i = 0; i < 2000; i++) s += new ArrayBuffer(100000).byteLength; return s; }),\n\
                    t(() => { const keep = []; for (let i = 0; i < 2000; i++) keep.push(new ArrayBuffer(100000)); return keep.length; }).split(':')[0]].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20000100000 | 20000000 | 200000000 | out of memory\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_recursion_passing_long_argument_lists_overflows_the_stack() {
    // Long argument lists count against the stack, so such a recursion overflows, as in d8.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const a = new Array(1e6).fill(0); let depth = 0;\n\
             function f(x) { depth++; if (x > 0) { a[0] = x - 1; return f.apply(null, a); } return 0; }\n\
             let r; try { r = f(60); } catch (e) { r = e.constructor.name + ': ' + e.message; }\n\
             print([depth < 60, r, Math.max.apply(null, a.fill(7)), ((...r) => r.length)(1, 2, 3)].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "true | RangeError: Maximum call stack size exceeded | 7 | 3\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wasm_structs_and_arrays_count_against_the_budget_and_stop_the_body_making_them() {
    // WebAssembly arrays and structs count against the budget.
    //
    //   (type $a (array (mut i32))) (type $r (array (mut anyref)))
    //   (func (export "keep") (param $n i32) (param $count i32) (result i32)
    //     $all = array.new_default $r $count, each element an array.new_default $a $n,
    //     answering how many were made)
    let source = format!(
        "const bytes = new Uint8Array([{BYTES}]);\n\
         const t = (f) => {{ try {{ return String(f()); }} catch (e) {{ return e.message.split(':')[0]; }} }};\n\
         const keep = (n, count) => new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.keep(n, count);\n\
         print([t(() => keep(4, 4)), t(() => keep(8e6, 16)), t(() => keep(4, 5e6)), t(() => keep(4, 4))].join(' | '));"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e", &source])
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "4 | out of memory | out of memory | 4\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The module of
/// [`wasm_structs_and_arrays_count_against_the_budget_and_stop_the_body_making_them`].
const BYTES: &str = "0, 97, 115, 109, 1, 0, 0, 0, 1, 13, 3, 94, 127, 1, 94, 110, 1, 96, 2, 127, 127, 1, 127, 3, 2, 1, 2, 7, 8, 1, 4, 107, 101, 101, 112, 0, 0, 10, 52, 1, 50, 2, 1, 127, 1, 99, 1, 32, 1, 251, 7, 1, 33, 3, 2, 64, 3, 64, 32, 2, 32, 1, 79, 13, 1, 32, 3, 32, 2, 32, 0, 251, 7, 0, 251, 14, 1, 32, 2, 65, 1, 106, 33, 2, 12, 0, 11, 11, 32, 2, 11";

#[test]
fn a_recursion_of_large_frames_overflows_the_stack() {
    // Interpreted frames' slots count against the stack budget, and deep recursion of small frames
    // still goes as deep.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const body = 'var ' + Array.from({ length: 1e5 }, (_, i) => 'v' + i + ' = ' + i).join(', ') + '; depth++; return x > 0 ? g(x - 1) : v1;';\n\
             let depth = 0; var g = new Function('x', body);\n\
             let r; try { r = g(200); } catch (e) { r = e.constructor.name + ': ' + e.message; }\n\
             function d(n) { return n === 0 ? 0 : 1 + d(n - 1); }\n\
             print([depth < 200, r, d(11000)].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "true | RangeError: Maximum call stack size exceeded | 11000\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn suspended_frames_count_against_the_budget() {
    // Suspended generator and async frames count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const decls = 'var ' + Array.from({ length: 20000 }, (_, i) => 'v' + i + ' = ' + i).join(', ') + ';';\n\
             const gen = new Function('return function* () { ' + decls + ' yield v1; return v2; };')();\n\
             const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             print([t(() => { let s = 0; for (let i = 0; i < 3000; i++) s += gen().next().value; return s; }),\n\
                    t(() => { const keep = []; for (let i = 0; i < 2000; i++) { const g = gen(); g.next(); keep.push(g); } return keep.length; }),\n\
                    t(() => { let s = 0; for (let i = 0; i < 3000; i++) s += gen().next().value; return s; })].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "3000 | out of memory | 3000\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn bound_arguments_count_against_the_budget() {
    // Bound functions' arguments count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const a = new Array(1e4).fill(1);\n\
             const t = (f) => { try { return String(f()); } catch (e) { return e.message.split(':')[0]; } };\n\
             print([t(() => { let s = 0; for (let i = 0; i < 2e4; i++) s += Math.max.bind(null, ...a)(); return s; }),\n\
                    t(() => { const keep = []; try { for (let i = 0; i < 2e4; i++) keep.push(Math.max.bind(null, ...a)); } catch (e) { return e.message.split(':')[0] + ' at ' + (keep.length < 2000 ? 'the budget' : keep.length); } return keep.length; }),\n\
                    t(() => Math.max.bind(null, 1, 2)(3))].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20000 | out of memory at the budget | 3\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn date_time_formats_count_against_the_budget() {
    // `Intl.DateTimeFormat` records count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const make = (i) => new Intl.DateTimeFormat('de', { dateStyle: 'full', timeZone: i % 2 ? 'UTC' : 'Europe/Berlin' });\n\
             const keep = []; let r;\n\
             try { for (let i = 0; i < 2e5; i++) keep.push(make(i)); r = 'all'; } catch (e) { r = e.message.split(':')[0] + (keep.length < 30000 ? ' at the budget' : ' at ' + keep.length); }\n\
             keep.length = 0;\n\
             let s = 0; for (let i = 0; i < 5e4; i++) s += make(i).format(0).length;\n\
             print([r, s].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory at the budget | 1300000\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn timers_and_waits_count_against_the_budget() {
    // Timers, their arguments and `Atomics.waitAsync` waiters count against the budget.
    let run = |few: u32, count: u32, step: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(["--max-old-space-size=64", "-e"])
            .arg(format!(
                "const f = () => {{}}; const a = new Array(1e4).fill(1);\n\
                 const i32 = new Int32Array(new SharedArrayBuffer(16));\n\
                 let n = 0, r = 'all';\n\
                 try {{ for (; n < {count}; n++) {step}; }} catch (e) {{ r = e.message.split(':')[0] + (n < {few} ? ' at the budget' : ' at ' + n); }}\n\
                 print(r);"
            ))
            .output()
            .expect("the shell runs");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for (few, count, step) in [
        (1_000_000, 3_000_000, "setTimeout(f, 1e9)"),
        (2_000, 4_000, "setTimeout(f, 1e9, ...a)"),
        (1_000_000, 4_000_000, "Atomics.waitAsync(i32, 0, 0)"),
    ] {
        let (out, err) = run(few, count, step);
        assert_eq!(out, "out of memory at the budget\n", "{step}: {err}");
    }
}

#[test]
fn messages_not_yet_read_count_against_the_senders_budget() {
    // Unread worker messages count against the sender's budget, both ways, until they are read.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const flood = (send) => { const c = new Uint8Array(1 << 20); let n = 0;\n\
                 try { for (; n < 1000; n++) send(c); return ['all', n]; } catch (e) { return [e.message.split(':')[0] + (n < 200 ? ' at the budget' : ' at ' + n), n]; } };\n\
             const w = new Worker(`const flood = ${flood}; onmessage = (e) => { onmessage = null;\n\
                 const [r, n] = flood(postMessage); Atomics.store(e.data, 0, 1); Atomics.notify(e.data, 0);\n\
                 const nap = new Int32Array(new SharedArrayBuffer(4));\n\
                 for (let i = 0; i < 1e4; i++) { try { postMessage(r + ' ' + n); break; } catch { Atomics.wait(nap, 0, 0, 1); } } };`, { type: 'string' });\n\
             const sent = new Int32Array(new SharedArrayBuffer(4)); w.postMessage(sent); Atomics.wait(sent, 0, 0, 60000);\n\
             let k = 0, m; while (typeof (m = w.getMessage()) === 'object') k++;\n\
             const at = String(m).lastIndexOf(' ');\n\
             const v = new Worker('while (true) {}', { type: 'string' });\n\
             const [r] = flood((c) => v.postMessage(c)); v.terminate();\n\
             const u = new Worker(`onmessage = (e) => { if (e.data instanceof Int32Array) { globalThis.seen = e.data; return; }\n\
                 Atomics.add(seen, 0, 1); Atomics.notify(seen, 0); };`, { type: 'string' });\n\
             const seen = new Int32Array(new SharedArrayBuffer(4)); u.postMessage(seen);\n\
             const c = new Uint8Array(1 << 20); let read = 0;\n\
             try { for (; read < 200; read++) { u.postMessage(c); if (Atomics.wait(seen, 0, read, 10000) === 'timed-out') break; } } catch {} u.terminate();\n\
             print([String(m).slice(0, at), k === +String(m).slice(at + 1), r, read].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory at the budget | true | out of memory at the budget | 200\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_worker_is_held_to_the_shells_heap_budget() {
    // `--max-old-space-size` applies to workers too.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const w = new Worker(`const keep = [];\n\
                 try { for (let i = 0; i < 1e8; i++) keep.push([i]); postMessage('all'); } catch (e) { const n = keep.length; keep.length = 0; postMessage(e.message.split(':')[0] + (n < 4e6 ? ' at the budget' : ' at ' + n)); }`, { type: 'string' });\n\
             print(w.getMessage());",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory at the budget\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wasm_tables_and_globals_count_against_the_budget() {
    // WebAssembly tables and globals count against the budget.
    let run = |few: u32, count: u32, step: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(["--max-old-space-size=64", "-e"])
            .arg(format!(
                "const keep = []; const t = new WebAssembly.Table({{ initial: 0, element: 'anyfunc' }});\n\
                 let n = 0, r = 'all';\n\
                 try {{ for (; n < {count}; n++) {step}; }} catch (e) {{ r = e.message.split(':')[0] + (n < {few} ? ' at the budget' : ' at ' + n); }}\n\
                 keep.length = 0; print(r);"
            ))
            .output()
            .expect("the shell runs");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for (few, count, step) in [
        (
            100,
            400,
            "keep.push(new WebAssembly.Table({ initial: 1e5, element: 'externref' }))",
        ),
        (50, 100, "t.grow(1e5)"),
        (
            450_000,
            3_000_000,
            "keep.push(new WebAssembly.Global({ value: 'i64', mutable: true }, 0n))",
        ),
    ] {
        let (out, err) = run(few, count, step);
        assert_eq!(out, "out of memory at the budget\n", "{step}: {err}");
    }
}

#[test]
fn base64_and_hex_decoding_past_the_budget_is_refused() {
    // Base64 and hex decoding measure the answer before reading the text.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const r = [];\n\
             for (const f of [() => Uint8Array.fromBase64('QUJD'.repeat(1.2e7)), () => Uint8Array.fromHex('ab'.repeat(3e7))]) {\n\
               try { r.push(f().length); } catch (e) { r.push(e.message.split(':')[0]); }\n\
             }\n\
             r.push(Uint8Array.fromBase64('QUJD'.repeat(1e5)).length, Uint8Array.fromHex('ab'.repeat(1e5)).length);\n\
             print(r.join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory | out of memory | 300000 | 100000\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn string_raw_of_many_short_pieces_holds_little_and_keeps_to_the_budget() {
    // Joining many short pieces collects as it grows and refuses a string past the budget.
    let run = |budget: &str, source: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args([budget, "-e", source])
            .output()
            .expect("the shell runs");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (out, err) = run(
        "--max-old-space-size=128",
        "const a = new Array(4e6).fill('ab');\n\
         print(String.raw({ raw: a }, ...a).length, 'x'.concat(...a, ...a).length);",
    );
    assert_eq!(out, "15999998 16000001\n", "{err}");
    let (out, err) = run(
        "--max-old-space-size=64",
        "const piece = 'x'.repeat(60);\n\
         const raw = new Array(1.5e6).fill(piece);\n\
         const t = (f) => { try { return f().length; } catch (e) { return e.message.split(':')[0]; } };\n\
         print(t(() => String.raw({ raw })), t(() => 'x'.concat(...raw)));",
    );
    assert_eq!(out, "out of memory out of memory\n", "{err}");
}

/// Runs the shell to its end and returns its output and peak memory in bytes.
#[cfg(unix)]
#[expect(
    unsafe_code,
    reason = "the child's peak is read through libc's wait4, which writes only what it is handed"
)]
#[expect(
    clippy::zombie_processes,
    reason = "wait4 reaps the child, std's wait having no way to give its peak"
)]
fn printed_and_peak(args: &[&str]) -> (String, u64) {
    use std::io::Read as _;
    let mut child = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the shell starts");
    let mut out = String::new();
    child
        .stdout
        .take()
        .expect("piped")
        .read_to_string(&mut out)
        .expect("its output");
    let pid = libc::pid_t::try_from(child.id()).expect("a pid");
    // SAFETY: a `rusage` of plain integers, for which all zeroes is a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let mut status = 0;
    // SAFETY: the child just started, and the call writes only the two values passed to it.
    unsafe { libc::wait4(pid, &raw mut status, 0, &raw mut usage) };
    // Bytes on Apple's systems, kilobytes elsewhere.
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    (out, u64::try_from(usage.ru_maxrss).unwrap_or(0) * unit)
}

#[cfg(unix)]
#[test]
fn a_promise_combinator_over_many_settled_items_collects_as_it_walks() {
    // Each item leaves a promise, a reaction and a job, so the walk collects as it goes.
    let (out, peak) = printed_and_peak(&[
        "--max-old-space-size=64",
        "-e",
        "const a = []; for (let i = 0; i < 3e6; i++) a.push(i);\n\
         let r = 'walked'; try { Promise.all(a); } catch (e) { r = e.message.split(':')[0]; }\n\
         print(r);",
    ]);
    // The walk past the budget rejects the answer, which the shell reports after the line.
    assert!(out.starts_with("walked\n"), "{out}");
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_locale_join_of_one_long_string_named_many_times_holds_no_copy_of_it() {
    // A locale join measures before it copies.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'x'.repeat(1e6); let r = 'made';\n\
         try { Array(600).fill(s).toLocaleString(); } catch (e) { r = e.name; }\n\
         print(r, Array(200).fill(s).toLocaleString().length);",
    ]);
    assert_eq!(out, "RangeError 200000199\n");
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_replace_answering_with_one_long_string_many_times_holds_no_copy_of_it() {
    // `replace` measures its answers before writing them.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'x'.repeat(1e6), a = 'a'.repeat(1e6), r = [];\n\
         const t = (f) => { try { f(); r.push('made'); } catch (e) { r.push(e.name); } };\n\
         t(() => a.replace(/a/g, () => s));\n\
         t(() => a.slice(0, 1e5).replace(/(?<n>a)/g, () => s));\n\
         t(() => s.replace(/(x)/g, '$`'));\n\
         t(() => s.replaceAll('x', '$`'));\n\
         const own = /(x)/g;\n\
         own.exec = function (text) { return RegExp.prototype.exec.call(this, text); };\n\
         t(() => s.slice(0, 1e5).replace(own, '$`'));\n\
         print(r.join(' '), 'abc'.replace(/b/g, () => s).length);",
    ]);
    assert_eq!(
        out,
        "RangeError RangeError RangeError RangeError RangeError 1000002\n"
    );
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_function_made_from_one_long_string_named_many_times_is_refused_before_its_text_is_written() {
    // `Function` measures its parameters before writing the source.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'x'.repeat(1e6), r = [];\n\
         const ps = Array(600).fill(0).map((_, i) => 'a' + i + '/*' + s + '*/');\n\
         try { new Function(...ps, 'return 1'); r.push('made'); } catch (e) { r.push(e.name); }\n\
         const f = new Function('a/*' + s + '*/', 'b', '/*' + s + '*/ return a + b');\n\
         print(r[0], f(1, 2), String(f).length);",
    ]);
    assert_eq!(out, "RangeError 3 2000050\n");
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_join_of_anything_but_an_array_naming_one_long_string_many_times_holds_no_copy_of_it() {
    // Joining an array-like, a proxy or a sparse array measures before copying.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'x'.repeat(1e6), many = Array(600).fill(s), r = [];\n\
         const t = (f) => { try { f(); r.push('made'); } catch (e) { r.push(e.name); } };\n\
         t(() => Array.prototype.join.call({ length: 600, __proto__: many }));\n\
         t(() => new Proxy(many, {}).join());\n\
         t(() => { const h = many.slice(); h[1e5] = 1; return h.join(); });\n\
         print(r.join(' '), Array.prototype.join.call({ length: 3, 0: s, 2: 'y' }, '-').length);",
    ]);
    assert_eq!(out, "RangeError RangeError RangeError 1000003\n");
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn an_uppercase_past_the_longest_string_is_refused_before_it_is_written() {
    // `toUpperCase` measures before writing, `ß` becoming two letters.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'ß'.repeat(2 ** 28); let r;\n\
         try { r = s.toUpperCase().length; } catch (e) { r = e.name; }\n\
         print(r, 'aßé'.toUpperCase());",
    ]);
    assert_eq!(out, "RangeError ASSÉ\n");
    assert!(peak < 600 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_long_text_shown_many_times_is_held_once() {
    // A long name, description, tag or source shown many times is held once.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "const s = 'x'.repeat(1e6), e = new Error(s), y = Symbol(s), r = [];\n\
         e.name = s;\n\
         const tagged = { [Symbol.toStringTag]: s }, re = { source: s, flags: 'g' };\n\
         for (let i = 0; i < 600; i++) {\n\
           r.push(String(e), y.toString(), Object.prototype.toString.call(tagged),\n\
             RegExp.prototype.toString.call(re));\n\
         }\n\
         print(r.length, r.slice(-4).map((t) => t.length).join(), r[r.length - 4].slice(999998, 1000004));",
    ]);
    assert_eq!(out, "2400 2000002,1000008,1000009,1000003 xx: xx\n");
    assert!(peak < 400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_stack_is_measured_in_units_not_in_the_bytes_of_its_text() {
    // A lone surrogate is three bytes of the trace's text and one unit of the string it makes.
    let (out, _) = printed_and_peak(&[
        "-e",
        "const e = new Error('\\uD800'.repeat(2 ** 27 + 2 ** 26));\n\
         let r; try { r = e.stack.split('\\n')[0].length; } catch (x) { r = x.name; }\n\
         print(r);",
    ]);
    assert_eq!(out, "201326599\n");
}

#[cfg(unix)]
#[test]
fn a_stack_naming_one_long_function_in_every_frame_is_refused_as_it_passes_the_longest_string() {
    // A stack trace is refused once it passes the longest string.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "Error.stackTraceLimit = Infinity;\n\
         function f(n) { return n === 0 ? new Error('m') : f(n - 1); }\n\
         Object.defineProperty(f, 'name', { value: 'x'.repeat(500000) });\n\
         let r; try { r = f(3000).stack.length; } catch (e) { r = e.name; }\n\
         print(r);",
    ]);
    assert_eq!(out, "RangeError\n");
    assert!(peak < 2400 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn base64_text_is_decoded_in_about_the_room_of_its_answer() {
    // Base64 text decodes in about the room of its answer.
    let (out, peak) = printed_and_peak(&[
        "--max-old-space-size=256",
        "-e",
        "print(Uint8Array.fromBase64('QUJD'.repeat(1.2e7)).length);",
    ]);
    assert_eq!(out, "36000000\n");
    assert!(peak < 250 << 20, "{} MB", peak >> 20);
}

#[cfg(unix)]
#[test]
fn a_device_is_refused_as_a_file_and_a_pipe_is_read_no_further_than_the_budget() {
    // `read`, `readbuffer` and `load` refuse a device such as `/dev/zero`, and read anything else
    // only up to the heap budget, a pipe included.
    let (out, peak) = printed_and_peak(&[
        "--max-old-space-size=1024",
        "-e",
        "const t = (f) => { try { f(); return 'read'; } catch (e) { return 'refused'; } };\n\
         print([t(() => read('/dev/zero')), t(() => readbuffer('/dev/zero')), t(() => load('/dev/zero'))].join(' '));",
    ]);
    assert!(out.ends_with("refused refused refused\n"), "{out}");
    assert!(peak < 200 << 20, "{} MB", peak >> 20);
    let mut zeros = Command::new("cat")
        .arg("/dev/zero")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("cat starts");
    let mut shell = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args([
            "--max-old-space-size=64",
            "-e",
            "try { read('/dev/stdin'); print('read'); } catch (e) { print('refused'); }",
        ])
        .stdin(zeros.stdout.take().expect("piped"))
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("the shell runs");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let status = loop {
        if let Some(status) = shell.try_wait().expect("it is waited for") {
            break Some(status);
        }
        if std::time::Instant::now() > deadline {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a shell that read without end is killed, whatever it says"
            )]
            let _ = shell.kill();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "cat writes zeros until stopped"
    )]
    let _ = zeros.kill();
    #[expect(clippy::let_underscore_must_use, reason = "it was killed")]
    let _ = zeros.wait();
    let mut printed = String::new();
    std::io::Read::read_to_string(&mut shell.stdout.take().expect("piped"), &mut printed)
        .expect("its output");
    assert!(status.is_some(), "the pipe was read without end");
    assert_eq!(printed, "refused\n");
}

#[test]
fn suspended_wasm_runs_count_against_the_budget_and_go_once_nothing_can_resume_them() {
    // Suspended runs count their frames, locals and references against the budget, and a run that
    // can never resume is freed.
    //
    // (import "m" "wait" (func $wait (result i32)))
    // (func $deep (export "deep") (param i32) (result i32)
    //   local.get 0  i32.eqz  if (result i32)  call $wait  else  local.get 0  i32.const 1  i32.sub
    //   call $deep  end)
    // (func (export "nums") (result i32) (local i64 × 4096)  call $wait)
    // (func (export "refs") (result i32) (local externref × 4096)  call $wait)
    let run = |export: &str, count: u32, kept: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(["--max-old-space-size=64", "-e"])
            .arg(format!(
                "const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 10, 2, 96, 0, 1, 127, 96, 1, 127,\n\
                     1, 127, 2, 10, 1, 1, 109, 4, 119, 97, 105, 116, 0, 0, 3, 4, 3, 1, 0, 0, 7, 22, 3, 4, 100,\n\
                     101, 101, 112, 0, 1, 4, 110, 117, 109, 115, 0, 2, 4, 114, 101, 102, 115, 0, 3, 10, 36, 3,\n\
                     18, 0, 32, 0, 69, 4, 127, 16, 0, 5, 32, 0, 65, 1, 107, 16, 1, 11, 11, 7, 1, 128, 32, 126,\n\
                     16, 0, 11, 7, 1, 128, 32, 111, 16, 0, 11]);\n\
                 const keep = [];\n\
                 let last;\n\
                 const wait = new WebAssembly.Suspending(() => new Promise((resolve) => {{ last = resolve; }}));\n\
                 const run = WebAssembly.promising(new WebAssembly.Instance(new WebAssembly.Module(bytes), {{ m: {{ wait }} }}).exports.{export});\n\
                 const kept = {kept};\n\
                 let n = 0, r = 'all';\n\
                 try {{ for (; n < {count}; n++) kept(run(100), last); }} catch (e) {{ r = e.message.split(':')[0] + ' at ' + n; }}\n\
                 print(r);"
            ))
            .output()
            .expect("the shell runs");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for (export, few) in [("deep", 30_000), ("nums", 5_000), ("refs", 5_000)] {
        let (out, err) = run(export, 200_000, "(p, resolve) => keep.push(resolve)");
        let at: u32 = out
            .strip_prefix("out of memory at ")
            .and_then(|rest| rest.trim().parse().ok())
            .unwrap_or_else(|| panic!("{export} kept: {out}{err}"));
        assert!(at < few, "{export}: {at} runs kept under the budget");
        for kept in ["() => {}", "(p, resolve) => p.then(() => resolve(0))"] {
            let (out, err) = run(export, 400_000, kept);
            assert_eq!(out, "all\n", "{export} let go with {kept}: {err}");
        }
    }
}

#[test]
fn a_compile_past_the_budget_is_refused_and_the_program_goes_on() {
    // Parsing and compiling count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const t = (f) => { try { return String(f()); } catch (e) { return e.constructor.name + ': ' + e.message.split(':')[0]; } };\n\
             var x = 0;\n\
             print([t(() => (0, eval)('x++;'.repeat(5e6))), t(() => (0, eval)('x++;'.repeat(6e5))),\n\
                    t(() => Function('y', 'x++;'.repeat(6e5))(0)), t(() => (0, eval)('x++; x++; x'))].join(' | '));",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "RangeError: out of memory | RangeError: out of memory | RangeError: out of memory | 2\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn names_a_program_keeps_evaluating_count_against_the_heap_budget() {
    // The compiler's interned names count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const tail = 'x'.repeat(400);\n\
             try { for (let i = 0; i < 400000; i++) (0, eval)('var n' + i + tail + ' = 1; delete globalThis.n' + i + tail); print('evaluated'); }\n\
             catch (e) { print(e.message); }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: the heap is full\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn registrations_a_loop_makes_count_against_the_heap_budget() {
    // Finalization registry cells count against the budget.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const registry = new FinalizationRegistry(() => {});\n\
             try { for (let i = 0; i < 4000000; i++) registry.register({}, i); print('registered'); }\n\
             catch (e) { print(e.message); }",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "out of memory: the heap is full\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_full_heap_heard_at_a_counted_step_collects_nothing() {
    // The walk counts a step while it holds a job it took off the queue, rooted nowhere.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--jitless", "--max-old-space-size=64", "-e"])
        .arg(
            "const result = { value: 1, done: false };\n\
             Array.fromAsync({ [Symbol.iterator]() { return { next() { return result; } }; } });\n\
             print('queued')",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().next(),
        Some("queued")
    );
    assert!(out.status.code().is_some(), "{:?}", out.status);
}

#[test]
fn jobs_the_compiled_loop_runs_count_against_the_step_budget() {
    // Each job is a function without a loop, so only a count between jobs can stop the chain.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-steps=1000000", "-e"])
        .arg(
            "let n = 0; function f() { n++; Promise.resolve({ n }).then(f); } f(); print('queued')",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().next(),
        Some("queued")
    );
    let told = String::from_utf8_lossy(&out.stdout);
    // An error without a place is its message alone, once.
    assert_eq!(told.matches("ran for too long").count(), 1, "{told}");
    assert!(!told.contains("undefined:0"), "{told}");
    assert!(out.status.code().is_some(), "{:?}", out.status);
}

#[test]
fn an_async_walk_of_an_endless_iterator_stops_at_the_heap_budget() {
    // Its steps are resumes the compiled loop takes, so a full heap is noticed between jobs.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "const result = { value: 1, done: false };\n\
             Array.fromAsync({ [Symbol.iterator]() { return { next() { return result; } }; } });\n\
             print('queued')",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().next(),
        Some("queued")
    );
    assert!(out.status.code().is_some(), "{:?}", out.status);
    let told = String::from_utf8_lossy(&out.stdout);
    assert!(
        told.contains("out of memory"),
        "the jobs it ended are reported, {told}"
    );
}

#[test]
fn a_program_that_lets_go_of_a_full_heap_runs_all_its_jobs() {
    // Stopped once for a full heap, it catches the error and frees what filled it, and the jobs it
    // queued after still find room.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--max-old-space-size=64", "-e"])
        .arg(
            "let caught = false;\n\
             try { const big = []; for (;;) big.push(new Array(1024).fill(0.5)); } catch (e) { caught = e instanceof RangeError; }\n\
             let done = 0; const all = [];\n\
             for (let i = 0; i < 1000; i++) all.push(Promise.resolve(i).then(() => done++));\n\
             Promise.all(all).then(() => print(caught, done))",
        )
        .output()
        .expect("the shell runs");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true 1000");
}

#[test]
fn a_file_that_cannot_be_read_is_reported_once_without_a_place() {
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .arg("/a/file/that/is/not/there.js")
        .output()
        .expect("the shell runs");
    let told = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        told.trim(),
        "Error: Error loading file: /a/file/that/is/not/there.js"
    );
    assert!(!out.status.success());
}

#[test]
fn what_a_native_made_outlives_a_collection_its_program_runs() {
    // Values made by natives stay rooted while a collecting `toString` or getter runs.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["--expose-gc", "--jitless", "--allow-natives-syntax", "-e"])
        .arg(
            r"const refill = () => { gc(); const keep = new Map(); for (let k = 0; k < 300; k++) keep.set(k, { k }); return keep.size; };
const key = { toString() { refill(); return 'k'; } };
for (let i = 0; i < 4; i++) {
  globalThis['%DefineObjectOwnProperty'](1024 + i, key, i);
  globalThis['%SetKeyedProperty'](2048 + i, key, i);
}
const w = new Worker(`Object.defineProperty(globalThis, 'onmessage', { get() { gc(); const keep = new Map(); for (let k = 0; k < 300; k++) keep.set(k, { k }); return (e) => postMessage(JSON.stringify(e.data)); } });`, { type: 'string' });
w.postMessage({ list: [1, 2, 3], text: 'x'.repeat(3) });
print('natives held, worker got ' + w.getMessage());
w.terminate();",
        )
        .output()
        .expect("the shell runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{:?} {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        text.trim(),
        r#"natives held, worker got {"list":[1,2,3],"text":"xxx"}"#
    );
}

#[cfg(unix)]
#[test]
fn the_words_os_system_reads_off_getters_are_held_until_it_runs() {
    // Each word stays rooted while the next getter and conversion run and collect.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args([
            "--expose-gc",
            "--enable-os-system",
            "-e",
            "const words = [];
             for (let i = 0; i < 3; i++) Object.defineProperty(words, i, { get() {
               for (let j = 0; j < 500; j++) ({ j });
               gc();
               return { toString() { gc(); return 'w' + i; } };
             } });
             print(os.system('echo', words).trim())",
        ])
        .output()
        .expect("the shell runs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert_eq!(text.trim(), "w0 w1 w2");
}

#[test]
fn a_wasm_file_is_imported_as_a_webassembly_module() {
    let folder = std::env::temp_dir().join(format!("rockjumper-wasm-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a scratch folder");
    // `(module (func (export "f") (result i32) i32.const 7))`.
    let seven = [
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f,
        0x03, 0x02, 0x01, 0x00, 0x07, 0x05, 0x01, 0x01, 0x66, 0x00, 0x00, 0x0a, 0x06, 0x01, 0x04,
        0x00, 0x41, 0x07, 0x0b,
    ];
    std::fs::write(folder.join("seven.wasm"), seven).expect("the module written");
    let main = folder.join("main.mjs");
    std::fs::write(
        &main,
        "import source seven from './seven.wasm';\n\
         print(new WebAssembly.Instance(seven).exports.f());",
    )
    .expect("the module written");
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .arg(&main)
        .output()
        .expect("the shell runs");
    std::fs::remove_dir_all(&folder).expect("the scratch folder removed");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "7");
}

/// What the shell prints for `-e` programs, or `None` if it was still running after `limit`.
fn printed_within(sources: &[&str], limit: std::time::Duration) -> Option<String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rockjumper"));
    for source in sources {
        command.args(["-e", source]);
    }
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the shell starts");
    let began = std::time::Instant::now();
    while child.try_wait().expect("the shell's status").is_none() {
        if began.elapsed() > limit {
            child.kill().expect("the shell is stopped");
            child.wait().expect("the shell ends");
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output().expect("the shell's output");
    Some(format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

#[test]
fn a_worker_objects_onmessage_hears_what_it_sends_and_the_shell_ends_once_it_idles() {
    // A worker object's `onmessage` is called. Each answer below is d8's.
    let limit = std::time::Duration::from_secs(30);
    let printed = |source: &str| printed_within(&[source], limit).expect("the shell ended");
    // Three round trips, each an event with an enumerable `data`, called with the global object.
    assert_eq!(
        printed(
            "const w = new Worker('onmessage = function (e) { postMessage([e.data * 2, Object.keys(e).join(), this === globalThis].join()); }', { type: 'string' });
             const got = [];
             w.onmessage = function (e) {
               got.push(e.data, this === globalThis, Object.keys(e).join());
               if (got.length < 9) w.postMessage(got.length); else print(got.join(' '));
             };
             w.postMessage(5);"
        ),
        "10,data,true true data 6,data,true true data 12,data,true true data\n"
    );
    // An answer awaited while a timer is pending. Timers do not wait out their delay, as in d8.
    assert_eq!(
        printed(
            "const w = new Worker('onmessage = (e) => postMessage(e.data + 1)', { type: 'string' });
             const ask = () => new Promise((resolve) => { w.onmessage = (e) => resolve(e.data); w.postMessage(41); });
             (async () => {
               setTimeout(() => print('timer'), 2000);
               print('answer', await ask());
               print('after');
             })();"
        ),
        "timer\nanswer 42\nafter\n"
    );
    // A worker sending from its own timer while the parent has nothing else to wait for.
    assert_eq!(
        printed(
            "const w = new Worker('setTimeout(() => postMessage(\"late\"), 300)', { type: 'string' });
             w.onmessage = (e) => print(e.data);"
        ),
        "late\n"
    );
    // `onmessage` is a prototype accessor that keeps a function and ignores other values.
    assert_eq!(
        printed(
            "const d = Object.getOwnPropertyDescriptor(Worker.prototype, 'onmessage');
             const w = new Worker('', { type: 'string' });
             const f = () => 0;
             const seen = [typeof d.get, typeof d.set, d.enumerable, d.configurable, w.onmessage];
             w.onmessage = f; seen.push(w.onmessage === f);
             w.onmessage = 5; seen.push(w.onmessage === f);
             try { d.get.call({}); } catch (e) { seen.push(e.constructor.name); }
             print(seen.join());
             w.terminate();"
        ),
        "function,function,true,true,,true,true,TypeError\n"
    );
    // An answer is taken as soon as it arrives, not at the next poll.
    assert_eq!(
        printed(
            "const w = new Worker('onmessage = (e) => postMessage(e.data)', { type: 'string' });
             const began = Date.now();
             let n = 0;
             w.onmessage = (e) => { if (++n < 200) w.postMessage(n); else print(Date.now() - began < 1000); };
             w.postMessage(0);"
        ),
        "true\n"
    );
    // A worker's own workers answer to their objects' `onmessage` inside it.
    assert_eq!(
        printed(
            "const outer = new Worker(`
               const inner = new Worker('onmessage = (e) => postMessage(e.data * 10)', { type: 'string' });
               inner.onmessage = (e) => postMessage('inner said ' + e.data);
               onmessage = (e) => inner.postMessage(e.data);
             `, { type: 'string' });
             outer.onmessage = (e) => { print(e.data); outer.terminate(); };
             outer.postMessage(4);"
        ),
        "inner said 40\n"
    );
    // A program's turn ends with what its workers sent, as with its timers, before the next runs.
    assert_eq!(
        printed_within(
            &[
                "const w = new Worker('onmessage = (e) => postMessage(e.data + 1)', { type: 'string' });
                 w.onmessage = (e) => print('answer', e.data);
                 w.postMessage(1);
                 setTimeout(() => print('timer'), 0);",
                "print('second')",
            ],
            limit
        )
        .expect("the shell ended"),
        "timer\nanswer 2\nsecond\n"
    );
}

#[cfg(unix)]
#[test]
fn a_worker_that_has_ended_gives_back_what_it_held() {
    // A finished worker's thread, stack and handler are freed.
    let (out, peak) = printed_and_peak(&[
        "-e",
        "let made = 0;
         (async () => {
           for (let i = 0; i < 3000; i++) {
             const w = new Worker('postMessage(1)', { type: 'string' });
             const held = new Array(25000).fill(i);
             await new Promise((resolve) => { w.onmessage = () => resolve(held.length); });
             made++;
           }
           for (let i = 0; i < 3000; i++) {
             const w = new Worker('postMessage(1)', { type: 'string' });
             w.getMessage();
             made++;
           }
           print(made);
         })();",
    ]);
    assert_eq!(out, "6000\n");
    assert!(peak < 250 << 20, "{} MB", peak >> 20);
}

#[test]
fn a_message_to_a_worker_that_has_ended_goes_nowhere_and_refuses_nothing() {
    // Messages to an ended worker are no longer counted as unread.
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args([
            "--max-old-space-size=64",
            "-e",
            "const w = new Worker('postMessage(\"bye\"); close();', { type: 'string' });
             w.getMessage();
             const until = Date.now() + 200; while (Date.now() < until) {}
             const big = new Uint8Array(10000);
             let sent = 0, r = 'all';
             try { for (; sent < 20000; sent++) w.postMessage(big); } catch (e) { r = e.message; }
             print(sent, r);",
        ])
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20000 all\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_percent_named_functions_are_there_only_under_allow_natives_syntax() {
    // The `%` functions exist only with `--allow-natives-syntax`, even through a computed name.
    let printed = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args(args)
            .output()
            .expect("the shell runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let probe = "const named = (g) => Object.getOwnPropertyNames(g).some((k) => k.startsWith('%'));
        print(typeof globalThis['%DebugPrint'], typeof globalThis['%ArrayBufferDetach'], named(globalThis),
              Realm.eval(Realm.create(), \"Object.getOwnPropertyNames(globalThis).some((k) => k.startsWith('%'))\"));";
    assert_eq!(printed(&["-e", probe]), "undefined undefined false false\n");
    assert_eq!(
        printed(&["--allow-natives-syntax", "-e", probe]),
        "function function true true\n"
    );
    assert_eq!(
        printed(&["--allow-natives-syntax", "-e", "print(%IsSmi(1))"]),
        "true\n"
    );
}

#[test]
fn a_handler_another_worker_replaced_is_not_the_one_called() {
    // A handler replaced during delivery is not called afterwards.
    let printed = printed_within(
        &["const flag = new Int32Array(new SharedArrayBuffer(4));
           const source = 'onmessage = (e) => { Atomics.add(new Int32Array(e.data), 0, 1); postMessage(1); }';
           const w1 = new Worker(source, { type: 'string' });
           const w2 = new Worker(source, { type: 'string' });
           w1.postMessage(flag.buffer);
           w2.postMessage(flag.buffer);
           while (Atomics.load(flag, 0) < 2) {}
           const until = Date.now() + 100; while (Date.now() < until) {}
           w1.onmessage = () => {
             print('w1');
             w2.onmessage = () => { print('new'); w2.terminate(); };
             gc();
             for (let i = 0; i < 2000; i++) globalThis['f' + i] = function () { print('stranger'); };
             w1.terminate();
           };
           w2.onmessage = function () { print('old'); };"],
        std::time::Duration::from_secs(30),
    )
    .expect("the shell ended");
    assert_eq!(printed, "w1\nnew\n");
}

/// What the shell prints to stdout for one command line.
fn shell_stdout(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(args)
        .output()
        .expect("the shell runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn an_unhandled_rejection_that_is_no_error_lists_where_it_was_rejected() {
    // As d8 lists it, from `Promise.reject`, and from the resolving function the program called.
    let told = shell_stdout(&["-e", "function g() { return Promise.reject(1) } g()"]);
    assert!(
        told.contains(
            "Error: Unhandled Promise.\n    at Promise.reject (<anonymous>)\n    at g (unnamed:1:31)\n"
        ),
        "{told}"
    );
    let told = shell_stdout(&["-e", "new Promise((res, rej) => rej(5))"]);
    assert!(
        told.contains("Error: Unhandled Promise.\n    at <anonymous>\n    at unnamed:1:27\n"),
        "{told}"
    );
}

#[test]
fn the_optimization_natives_ask_for_the_tier_v8_names() {
    let status = |flags: &[&str], ask: &str| {
        let source = format!(
            "function f(a) {{ return a + 1 }} f(1); f(2); %{ask}(f); f(3); print(%GetOptimizationStatus(f))"
        );
        let mut args = vec!["--allow-natives-syntax"];
        args.extend_from_slice(flags);
        args.extend(["-e", source.as_str()]);
        shell_stdout(&args).trim().parse::<u32>().expect("a status")
    };
    // TurboFan's request is Peak's and Maglev's is Fast's, each nothing where its tier is off.
    let (optimized, maglevved, turbofanned, interpreted) = (8, 16, 32, 64);
    let peak = status(&[], "OptimizeFunctionOnNextCall");
    assert_eq!(
        peak & (optimized | turbofanned),
        optimized | turbofanned,
        "{peak:b}"
    );
    let fast = status(&[], "OptimizeMaglevOnNextCall");
    assert_eq!(
        fast & (optimized | maglevved),
        optimized | maglevved,
        "{fast:b}"
    );
    for flags in [&["--no-turbofan"][..], &["--no-opt"], &["--max-opt=2"]] {
        let off = status(flags, "OptimizeFunctionOnNextCall");
        assert_eq!(
            off & (optimized | interpreted),
            interpreted,
            "{flags:?} {off:b}"
        );
    }
    let off = status(&["--no-maglev"], "OptimizeMaglevOnNextCall");
    assert_eq!(off & (optimized | interpreted), interpreted, "{off:b}");
    // Never optimized without a JavaScript tier, lite mode only without machine code.
    let (never, lite) = (2, 4096);
    let none = status(&["--max-opt=0"], "OptimizeFunctionOnNextCall");
    assert_eq!(none & (never | lite), never, "{none:b}");
    let jitless = status(&["--jitless"], "OptimizeFunctionOnNextCall");
    assert_eq!(jitless & (never | lite), never | lite, "{jitless:b}");
}

#[test]
fn a_chain_of_export_stars_keeps_to_the_stack_budget() {
    // Resolving a name through a deep chain of `export *` stays within the stack budget.
    let folder = std::env::temp_dir().join(format!("rockjumper-stars-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder");
    let count = 3_500;
    for at in 0..count {
        let text = if at + 1 == count {
            "export const x = 1;".to_string()
        } else {
            format!("export * from './m{}.mjs';", at + 1)
        };
        std::fs::write(folder.join(format!("m{at}.mjs")), text).expect("a module");
    }
    let main = folder.join("main.mjs");
    std::fs::write(&main, "import { x } from './m0.mjs';\nprint('linked', x);").expect("a module");
    let run = |kilobytes: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
            .args([&format!("--stack-size={kilobytes}"), "--module"])
            .arg(&main)
            .output()
            .expect("the shell runs");
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    let small = run("1000");
    let large = run("4000");
    std::fs::remove_dir_all(&folder).expect("the scratch folder removed");
    assert!(
        small.contains("Maximum call stack size exceeded"),
        "{small}"
    );
    assert!(large.contains("linked 1"), "{large}");
}

#[test]
fn a_function_of_many_parameters_called_with_few_runs_compiled() {
    // Compiled code read a parameter the caller did not pass from its place above the frame before
    // it chose `undefined`, past the stack's end for a function of tens of thousands of them.
    let source = "const n = 61441;
        const f = new Function(Array.from({ length: n }, (_, i) => 'p' + i).join(','), 'return p' + (n - 1) + ';');
        let r;
        for (let i = 0; i < 20000; i++) r = f(1);
        print(String(r), f(...Array.from({ length: n }, (_, i) => i)));";
    let out = Command::new(env!("CARGO_BIN_EXE_rockjumper"))
        .args(["-e", source])
        .output()
        .expect("the shell runs");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "undefined 61440\n",
        "{:?} {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
