// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The built-ins' tests that read the engine's own state as well as the answer.
//!
//! An array's kind, a string's form, the realm's lists. The ones that need only the answer are
//! `tests/builtins.rs`.

use crate::Engine;

/// Runs a program and renders its result, or its error with a `!` in front.
#[track_caller]
fn run(source: &str) -> String {
    let mut engine = Engine::new();
    match engine.eval_to_string(source) {
        Ok(value) => value,
        Err(error) => format!("!{error}"),
    }
}

#[track_caller]
fn shows(source: &str, expected: &str) {
    assert_eq!(run(source), expected, "{source}");
}

#[test]
fn fresh_small_functions_made_in_a_loop_bring_the_major_that_frees_them() {
    // A small body is mostly its own record and tables rather than its instructions, so it counts
    // as its whole size.
    let mut engine = Engine::new();
    engine.set_memory_budget(64 << 20);
    let majors = engine.majors;
    engine
        .eval("for (let i = 0; i < 50000; i++) new Function('a', 'return a + ' + i)(1);")
        .unwrap();
    assert!(
        engine.majors - majors >= 2,
        "{} majors",
        engine.majors - majors
    );
}

#[test]
fn fresh_wasm_modules_made_in_a_loop_bring_the_major_that_frees_them() {
    // A module and an instance are the store's, freed only by a major, and a loop that makes them
    // makes little else a collection comes for, so 160 000 of each held 570 MB. Each pair is
    // counted some five kilobytes, a major every 64 MB of them, three for these.
    let mut engine = Engine::new();
    let majors = engine.majors;
    engine
        .eval(
            "const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 3, 2, 1, 0, 7, 5, 1, 1, 102, 0, 0, 10, 6, 1, 4, 0, 65, 7, 11]);
             for (let i = 0; i < 40000; i++) new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports.f();",
        )
        .unwrap();
    let held = engine.wasm_store_counts();
    assert!(
        engine.majors - majors >= 3,
        "{} majors, {held:?}",
        engine.majors - majors
    );
}

#[test]
fn fresh_patterns_made_in_a_loop_bring_the_major_that_frees_them() {
    // A compiled pattern is memory no counter sees, freed only by a major, and a loop that makes
    // them makes little else a collection comes for, and a million and a half held 5.7 GB.
    let mut engine = Engine::new();
    let majors = engine.majors;
    engine
        .eval("for (let i = 0; i < 40000; i++) new RegExp('a' + i + '(b|c)*d').test('a' + i + 'bcbd')")
        .unwrap();
    assert!(engine.majors > majors, "no major came for the patterns");
    assert!(
        engine.patterns.len() < 30000,
        "{} patterns held",
        engine.patterns.len()
    );
}

#[test]
fn segment_walks_made_in_a_loop_bring_the_major_that_frees_them() {
    // A segment iterator keeps its string's code points, offsets and boundaries in Rust lists,
    // freed only with it, and a loop of them made little a collection would come for. Two hundred
    // over a 1.5 MB string held 5.8 GB.
    let mut engine = Engine::new();
    let majors = engine.majors;
    engine
        .eval(
            "const s = 'ab c. '.repeat(1 << 18);
             for (let i = 0; i < 60; i++) new Intl.Segmenter('en', { granularity: 'word' }).segment(s)[Symbol.iterator]().next();",
        )
        .unwrap();
    assert!(
        engine.majors >= majors + 3,
        "{} majors came for the walks",
        engine.majors - majors
    );
}

#[test]
fn text_compiled_in_a_loop_brings_the_major_that_frees_its_bodies() {
    // What `eval` and `new Function` compile lies outside the heap, freed only by a major once its
    // functions are gone, and a loop compiling fresh text made little a collection would come for.
    // Three hundred texts of 600 KB held 1.8 GB.
    let mut engine = Engine::new();
    engine
        .eval("var big = '1 + '.repeat(50000) + '1';")
        .unwrap();
    for each in [
        "(0, eval)(big + ' + ' + i)",
        "new Function('return ' + big + ' + ' + i)",
        "eval(big + ' + ' + i)",
    ] {
        let majors = engine.majors;
        engine
            .eval(&format!(
                "(() => {{ for (let i = 0; i < 100; i++) {each}; }})()"
            ))
            .unwrap();
        assert!(
            engine.majors >= majors + 2,
            "{} majors came for the bodies of {each}",
            engine.majors - majors
        );
    }
}

#[test]
fn concat_of_full_arrays_holey_by_kind_is_packed() {
    let mut engine = Engine::new();
    let answer = engine
        .eval("const a = Array(2); a[0] = 1; a[1] = 2; [0].concat(a)")
        .expect("runs");
    let object = crate::heap::object::ObjectId::from_raw(answer.as_handle());
    assert_eq!(
        engine.objects.get(object).elements_kind(),
        crate::heap::object::kind::PACKED_SMI
    );
    let answer = engine.eval("[0].concat([1, , 2])").expect("runs");
    let object = crate::heap::object::ObjectId::from_raw(answer.as_handle());
    assert_eq!(
        engine.objects.get(object).elements_kind(),
        crate::heap::object::kind::HOLEY_SMI
    );
}

#[test]
fn spread_of_a_packed_array_keeps_its_kind_and_a_program_s_iteration_is_asked() {
    let kind_of = |engine: &mut Engine, source: &str| {
        let answer = engine.eval(source).expect("runs");
        engine
            .objects
            .get(crate::heap::object::ObjectId::from_raw(answer.as_handle()))
            .elements_kind()
    };
    let mut engine = Engine::new();
    assert_eq!(
        kind_of(&mut engine, "const s = [1, 2, 3]; [...s]"),
        crate::heap::object::kind::PACKED_SMI
    );
    // A fraction makes a double run where runs hold doubles' own bits, one of numbers otherwise.
    let numbers = if crate::heap::object::raw_doubles() {
        crate::heap::object::kind::PACKED_DOUBLE
    } else {
        crate::heap::object::kind::PACKED_NUMBER
    };
    assert_eq!(
        kind_of(&mut engine, "const n = [1, 2.5]; [0, ...n]"),
        numbers
    );
    assert_eq!(
        kind_of(&mut engine, "const o = ['a', {}]; [...s, ...o]"),
        crate::heap::object::kind::PACKED
    );
    shows(
        "const s = [1, 2]; const o = ['a']; const r = [0, ...s, ...o, ...s]; r.join()",
        "'0,1,2,a,1,2'",
    );
    shows(
        "const h = [1, , 3]; const r = [...h]; r.hasOwnProperty(1) && r[1] === undefined",
        "true",
    );
    shows(
        "const s = [1, 2]; Array.prototype[Symbol.iterator] = function* () { yield 'own'; }; [...s].join()",
        "'own'",
    );
}

#[test]
fn an_array_is_made_with_the_room_and_kind_its_sites_last_came_to() {
    use crate::heap::object::{ObjectId, kind};
    if !crate::heap::object::raw_doubles() {
        return;
    }
    let mut engine = Engine::new();
    // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
    // allocation.
    if engine.stressing_gc() {
        return;
    }
    engine
        .eval(
            "function literal(n) { var a = []; for (var i = 0; i < n; i++) a.push(i); return a; }
             function made(n) { var a = new Array(); for (var i = 0; i < n; i++) a[i] = i + 0.5; return a; }",
        )
        .expect("runs");
    let mut made = |source: &str| {
        let answer = engine.eval(source).expect("runs");
        let array = engine.objects.get(ObjectId::from_raw(answer.as_handle()));
        (array.elements.capacity(), array.elements_kind())
    };
    assert_eq!(
        made("literal(0)"),
        (0, kind::PACKED_SMI),
        "a site that has made nothing yet"
    );
    assert_eq!(
        made("literal(5); literal(0)"),
        (0, kind::PACKED_SMI),
        "one array of five is no rule"
    );
    assert_eq!(
        made("literal(5); literal(5); literal(0)"),
        (5, kind::PACKED_SMI),
        "two that agree are"
    );
    assert_eq!(
        made("literal(40); literal(40); literal(0)"),
        (crate::bytecode::Code::ROOM_MOST, kind::PACKED_SMI)
    );
    assert_eq!(
        made("literal(0)"),
        (0, kind::PACKED_SMI),
        "the one before it stayed empty"
    );
    assert_eq!(
        made("literal(3); literal(7); literal(3); literal(0)"),
        (0, kind::PACKED_SMI),
        "lengths that differ are no rule"
    );
    assert_eq!(made("made(3); made(3); made(0)"), (3, kind::PACKED_DOUBLE));
    shows(
        "function made(n) { var a = new Array(); for (var i = 0; i < n; i++) a[i] = i + 0.5; return a; } made(3); made(2).join() + '|' + made(0).length",
        "'0.5,1.5|0'",
    );
}

#[test]
fn a_templates_long_join_is_not_a_copy_of_its_longest_part() {
    use crate::StringId;
    let mut engine = Engine::new();
    let mut copied = |source: &str| {
        let answer = engine.eval(source).expect("runs");
        let id = StringId::from_raw(answer.as_handle());
        engine.strings.flat_of(id).is_some() && engine.strings.view_of(id).is_none()
    };
    assert!(
        copied("var a = 'a'.repeat(100), b = 'b'.repeat(100); `${a}-${b}.`"),
        "202 units: one cell of them"
    );
    assert!(
        copied("`${a}-${b}.${a}`"),
        "302 units, none of the parts half of them: one cell still"
    );
    assert!(
        !copied("var c = 'c'.repeat(200); `${c}-${a}.`"),
        "302 units, 200 of them one part's: joined, not copied"
    );
    shows(
        "var s = ''; for (var i = 0; i < 300; i++) s = `${s}${i},`; s.length + s.slice(-9)",
        "'1090,298,299,'",
    );
    shows(
        "var c = 'c'.repeat(200), a = 'a'.repeat(100), t = `${c}-${a}.${c}${a}`; t.length + t.slice(198, 203) + t.slice(-2)",
        "'602cc-aaaa'",
    );
}

#[test]
fn live_realm_layouts_survive_collection() {
    let mut engine = Engine::new();
    engine
        .eval_to_string(
            r"
        var mapped = (function(a) { return arguments; })(1);
        var strict = (function(a) { 'use strict'; return arguments; })(2);
        var pattern = /([a-z])(\d)/g;
        var result = pattern.exec('a1');
    ",
        )
        .unwrap();
    let cached = |engine: &Engine| {
        [
            engine.realm.arguments_shape,
            engine.realm.arguments_shape_strict,
            engine.realm.regexp_instance_shape,
            engine.realm.regexp_result_shape,
        ]
    };
    let before = cached(&engine);
    assert!(before.iter().all(|shape| shape.is_some()));
    engine.collect();
    assert_eq!(cached(&engine), before);
    assert_eq!(
        engine
            .eval_to_string(
                r"
        mapped[0] === 1 && strict[0] === 2 && result[0] === 'a1'
            && 'a1b2'.match(pattern).join(',') === 'a1,b2' && RegExp.$1 === 'b'
    "
            )
            .unwrap(),
        "true"
    );
    assert_eq!(
        engine
            .eval_to_string(
                r"
        var calls = 0;
        RegExp.prototype.exec = function() { calls++; return null; };
        pattern.test('a1') === false && calls === 1
    "
            )
            .unwrap(),
        "true"
    );
}

#[test]
fn regexp_global_literal_interruption_keeps_the_last_successful_match() {
    let mut engine = Engine::new();
    engine.set_compiling(false);
    engine
        .eval("globalThis.re = /x/g; globalThis.subject = 'x'.repeat(10000); 0")
        .unwrap();
    engine.steps = 0;
    engine.set_step_budget(500);
    engine
        .eval("subject.match(re)")
        .expect_err("the budget stops the match");
    engine.set_step_budget(u64::MAX);
    engine.steps = 0;
    assert_eq!(
        engine
            .eval_to_string(
                "re.lastIndex > 0 && re.lastIndex < subject.length \
        && RegExp.lastMatch === 'x' && RegExp.leftContext.length + 1 === re.lastIndex \
        && RegExp.rightContext.length + re.lastIndex === subject.length"
            )
            .unwrap(),
        "true"
    );
}

#[test]
fn a_proxy_read_in_the_chain_leaves_the_root_list_as_it_was() {
    let mut engine = Engine::new();
    engine.set_compiling(false);
    let before = engine.roots.len();
    let read = engine
        .eval_to_string(
            "var p = new Proxy({ a: 1 }, { get(t, k) { return t[k]; } }); \
             function read(q) { var s = 0; for (var i = 0; i < 5000; i++) s += q.a + [q][0].a; return s; } read(p)",
        )
        .unwrap();
    assert_eq!(read, "10000");
    assert!(
        engine.roots.len() <= before + 8,
        "{} roots after the reads, {before} before",
        engine.roots.len()
    );
}

#[test]
fn a_splice_of_everything_hands_its_run_to_the_answer() {
    let mut engine = Engine::new();
    // Compiled at their first call, a compiled store writes a run in place unless its kind says it
    // is shared.
    engine.stress_jit(1);
    let global = engine.realm.global;
    engine.method(global, "gc", 0, |engine, _, _| {
        engine.collect();
        Ok(crate::value::Value::UNDEFINED)
    });
    let shown = engine.eval_to_string(
        r#"
        // A property's literal of integers shares its run (`shares_literal`).
        function literal() { return { v: [1, 2, 3] }.v; }
        function put(array, at, value) { array[at] = value; }
        for (let i = 0; i < 10; i++) put(literal(), 1, 0);
        const out = [];
        for (const make of [() => [1, 2, 3], () => [1.5, 2.5], () => [{ a: 1 }, "b"], () => [1, , 3], literal]) {
            const a = make();
            const taken = a.splice(0);
            out.push(taken.length + ":" + taken.map(String).join("/") + ":" + a.length + ":" + (1 in taken));
        }
        const one = literal(), two = literal();
        const all = one.splice(0, 3);
        put(all, 0, 9);
        all.push(4);
        one.push(7);
        gc();
        out.push(all.join("/") + "|" + one.join("/") + "|" + two.join("/"));
        const front = [5, 6, 7, 8];
        const part = front.splice(0, 2);
        const rest = front.splice(0, 2);
        out.push(part.join("/") + "|" + rest.join("/") + "|" + front.length + "|" + [].splice(0).length);
        out.join(" ")
        "#,
    );
    assert_eq!(
        shown.unwrap(),
        "'3:1/2/3:0:true 2:1.5/2.5:0:true 2:[object Object]/b:0:true 3:1//3:0:false 3:1/2/3:0:true \
         9/2/3/4|7|1/2/3 5/6|7/8|0|0'",
    );
}

#[test]
fn regexp_global_matcher_replace_interruption_keeps_where_its_searches_stopped() {
    let mut engine = Engine::new();
    engine.set_compiling(false);
    engine
        .eval("globalThis.re = /x(y)/g; globalThis.subject = 'xy'.repeat(10000); 0")
        .unwrap();
    engine.steps = 0;
    engine.set_step_budget(500);
    engine
        .eval("subject.replace(re, 'z')")
        .expect_err("the budget stops the replace");
    engine.set_step_budget(u64::MAX);
    engine.steps = 0;
    assert_eq!(
        engine
            .eval_to_string(
                "re.lastIndex > 0 && re.lastIndex < subject.length \
        && RegExp.lastMatch === 'xy' && RegExp.$1 === 'y'"
            )
            .unwrap(),
        "true"
    );
}

#[test]
fn keys_of_a_watched_object_follow_its_every_change() {
    let mut engine = Engine::new();
    engine
        .eval("var reducers = {todos: 1, filter: 2, user: 3};")
        .unwrap();
    let global = engine.realm.global;
    let key = engine.key("reducers");
    let held = engine.get(global, key).unwrap();
    let object = crate::heap::object::ObjectId::from_raw(held.as_handle());
    engine.watch(object);
    assert!(
        engine.shapes.get(engine.objects.get(object).shape).unique(),
        "watching gave it a layout of its own"
    );
    let listed = r"
        var seen = [Object.keys(reducers).join(), Object.keys(reducers).join()];
        reducers.extra = 4; seen.push(Object.keys(reducers).join());
        delete reducers.filter; seen.push(Object.keys(reducers).join());
        Object.defineProperty(reducers, 'todos', {enumerable: false}); seen.push(Object.keys(reducers).join());
        Object.defineProperty(reducers, 'todos', {enumerable: true}); seen.push(Object.keys(reducers).join());
        seen.join(' | ')
    ";
    assert_eq!(
        engine.eval_to_string(listed).unwrap().trim_matches('\''),
        "todos,filter,user | todos,filter,user | todos,filter,user,extra | todos,user,extra | user,extra | todos,user,extra"
    );
}

#[test]
fn an_element_on_any_realms_array_prototype_is_seen() {
    let mut engine = Engine::new();
    let realm = engine.create_realm_handle();
    let proto = engine.in_realm(realm.index(), |engine| engine.realm.array_prototype);
    assert!(engine.jit.no_elements(), "no prototype has an element yet");
    // From the realm that runs, to the other's prototype, which is in its slot.
    engine
        .set(
            proto,
            crate::PropertyKey::Index(1),
            crate::value::Value::TRUE,
        )
        .unwrap();
    assert!(
        !engine.jit.no_elements(),
        "the element on another realm's Array.prototype was seen"
    );
    assert_eq!(
        engine.in_realm(realm.index(), |engine| engine
            .eval_to_string("[0, , 2][1]")
            .unwrap()),
        "true"
    );
    let index = u32::try_from(realm.index()).unwrap();
    drop(realm);
    // Idle, then collected, the realm entered last is a root until the engine has been idle.
    engine.eval("0").unwrap();
    engine.run_microtasks();
    engine.collect_major();
    engine.collect_major();
    assert!(!engine.realm_is_alive(index as usize), "nothing holds it");
    assert!(
        !engine.live_realms.contains(&index),
        "a dead realm's slot is left out"
    );
}

#[test]
fn an_element_on_the_running_realms_array_prototype_is_seen() {
    let mut engine = Engine::new();
    engine.eval("Array.prototype[1] = 'inherited';").unwrap();
    assert!(!engine.jit.no_elements());
    assert_eq!(engine.eval_to_string("[0, , 2][1]").unwrap(), "'inherited'");
}

#[test]
fn a_pattern_compiled_from_text_is_kept_while_asked_for() {
    let mut engine = Engine::new();
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
    if crate::switches::incremental_stress() != 0 {
        return;
    }
    let made = |engine: &mut Engine| {
        engine
            .eval("new RegExp('^(?:' + 'break case'.replace(/ /g, '|') + ')$')")
            .unwrap();
        let index = engine
            .regexp_cached(
                b"^(?:break|case)$",
                rockjumper_syntax::regexp::Flags::empty(),
            )
            .expect("compiled and cached");
        std::rc::Rc::clone(engine.patterns.get(index))
    };
    let first = made(&mut engine);
    engine.collect_major();
    assert!(
        std::rc::Rc::ptr_eq(&made(&mut engine), &first),
        "asked for again after one major: the same pattern"
    );
    engine.collect_major();
    assert!(
        std::rc::Rc::ptr_eq(&made(&mut engine), &first),
        "and again after the next, since it was asked for between"
    );
    engine.collect_major();
    engine.collect_major();
    assert!(
        engine
            .regexp_cached(
                b"^(?:break|case)$",
                rockjumper_syntax::regexp::Flags::empty()
            )
            .is_none(),
        "two majors unasked: gone"
    );
}

#[test]
fn group_by_holds_its_answer_through_a_collection_in_a_define() {
    let mut engine = Engine::new();
    engine
        .eval("var items = [1, 2, 3, 4, 5, 6, 7, 8]; var by = (item) => item * 1000000;")
        .unwrap();
    engine.heap_budget = engine.memory() + 8 * 1024 * 1024;
    engine
        .strings
        .from_str(&"discarded".repeat(2 * 1024 * 1024));
    engine.note_bytes(4 * 1024 * 1024 - 1).unwrap();
    let collections = engine.collections;
    let groups = engine.eval("Object.groupBy(items, by)").unwrap();
    assert!(engine.collections > collections, "no define collected");
    engine.global_property("groups", groups);
    engine.collect_major();
    assert_eq!(
        engine
            .eval_to_string("Object.keys(groups).join() + '|' + Object.values(groups).join()")
            .unwrap()
            .trim_matches('\''),
        "1000000,2000000,3000000,4000000,5000000,6000000,7000000,8000000|1,2,3,4,5,6,7,8",
    );
}

#[test]
fn a_set_made_an_array_in_one_pass_counts_the_steps_of_the_walk() {
    let mut engine = Engine::new();
    let stressed = engine.stressing_gc();
    engine
        .eval_to_string(
            "class S extends Set {} var values = Array.from({ length: 300 }, (_, i) => i); \
             var set = new Set(values), sub = new S(values), map = new Map(values.map((v) => [v, v])); \
             var moved = (iterator) => Object.setPrototypeOf(iterator, Object.create(Object.getPrototypeOf(iterator))); var near, far;",
        )
        .unwrap();
    let mut counted = |made: &str, source: &str| {
        engine.eval_to_string(made).unwrap();
        let before = engine.steps;
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            "300",
            "{made} {source}"
        );
        engine.steps - before
    };
    for (made, short, long) in [
        ("", "Array.from(set).length", "Array.from(sub).length"),
        ("", "[...set].length", "[...sub].length"),
        (
            "near = set.values(); far = moved(set.values())",
            "Array.from(near).length",
            "Array.from(far).length",
        ),
        (
            "near = map.keys(); far = moved(map.keys())",
            "[...near].length",
            "[...far].length",
        ),
        (
            "near = map.values(); far = moved(map.values())",
            "Array.from(near).length",
            "Array.from(far).length",
        ),
    ] {
        let (short_steps, long_steps) = (counted(made, short), counted("", long));
        assert!(short_steps >= 300, "{short}: {short_steps}");
        // Not under `ROCKJUMPER_GC_STRESS`, whose due collections make the loop poll count a step
        // of its own (`Engine::loop_poll_with`).
        if !stressed {
            assert_eq!(short_steps, long_steps, "{short} against {long}");
        }
    }
    engine.steps = 0;
    engine.set_step_budget(50);
    let error = engine.eval_to_string("Array.from(set)").unwrap_err();
    assert!(error.rendered().contains("ran for too long"), "{error}");
    engine.set_step_budget(u64::MAX);
}

#[test]
fn a_typed_array_reverses_and_copies_as_its_elements_would() {
    let source = r"
const out = [];
const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array];
const big = K => K === BigInt64Array || K === BigUint64Array;
const show = a => Array.from(a, x => String(x)).join(' ');
// reverse, every kind, lengths 0 to 5, a window with an offset, and the bytes beside it untouched.
for (const K of kinds) {
  const line = [];
  for (let n = 0; n <= 5; n++) {
    const whole = new K(n + 2);
    for (let i = 0; i < n + 2; i++) whole[i] = big(K) ? BigInt(i * 3 - 4) : i * 3.5 - 4;
    const window = whole.subarray(1, 1 + n);
    const same = window.reverse() === window;
    line.push(show(whole) + (same ? '' : ' !'));
  }
  out.push(K.name + ' reverse: ' + line.join(' | '));
}
const nan = new Float64Array(3); new Uint8Array(nan.buffer).set([1, 2, 3, 4, 5, 0xf8, 0x7f], 1); nan[2] = -0;
out.push('nan bits: ' + show(new Uint8Array(nan.reverse().buffer)));
// from, kind into kind, converting, and what refuses.
const sources = [new Uint8Array([1, 200, 255]), new Int16Array([-2, 300, 32767]), new Float64Array([1.5, -3.7, 1e10, NaN, Infinity]), new BigInt64Array([-1n, 2n ** 62n])];
for (const source of sources) {
  const line = [];
  for (const K of kinds) {
    try { const made = K.from(source); line.push(K.name.replace('Array', '') + ' ' + show(made) + (made.buffer === source.buffer ? ' shared!' : '')); }
    catch (e) { line.push(K.name.replace('Array', '') + ' ' + e.constructor.name); }
  }
  out.push(source.constructor.name + ' from: ' + line.join(' | '));
}
// from, a window, a mapper, a subclass, an iterator of the program's, a resized source.
const base = new Uint8Array([9, 8, 7, 6, 5, 4]);
out.push('window: ' + show(Uint8Array.from(base.subarray(2, 5))) + ' / ' + show(Uint16Array.from(base.subarray(1, 3))));
out.push('mapper: ' + show(Uint8Array.from(base, (x, i) => x * 2 + i)));
class Mine extends Uint8Array { constructor(n) { super(n); Mine.made++; } } Mine.made = 0;
const mine = Mine.from(base); out.push('subclass: ' + (mine instanceof Mine) + ' ' + Mine.made + ' ' + show(mine));
const odd = new Uint8Array([1, 2, 3]); odd[Symbol.iterator] = function* () { yield 7; yield 8; };
out.push('own iterator: ' + show(Uint8Array.from(odd)));
const proto = Object.getPrototypeOf(Uint8Array.prototype), values = proto[Symbol.iterator];
proto[Symbol.iterator] = function* () { yield 4; }; out.push('prototype iterator: ' + show(Uint8Array.from(base))); proto[Symbol.iterator] = values;
const step = Object.getPrototypeOf([][Symbol.iterator]()), next = step.next; let steps = 0;
step.next = function () { steps++; return next.call(this); }; out.push('next counted: ' + show(Uint8Array.from(base.subarray(0, 2))) + ' ' + steps); step.next = next;
const growable = new ArrayBuffer(4, { maxByteLength: 8 }); const tracking = new Uint8Array(growable); tracking.set([1, 2, 3, 4]); growable.resize(6);
out.push('tracking: ' + show(Uint8Array.from(tracking)) + ' / ' + show(tracking.reverse()));
out.push('from not constructor: ' + (() => { try { return show(Uint8Array.from.call(function () { return 1; }, base)); } catch (e) { return e.constructor.name; } })());
globalThis.answer = out.join('\n');
globalThis.answer
";
    let expected = r"Int8Array reverse: -4 0 | -4 0 3 | -4 3 0 6 | -4 6 3 0 10 | -4 10 6 3 0 13 | -4 13 10 6 3 0 17
Uint8Array reverse: 252 0 | 252 0 3 | 252 3 0 6 | 252 6 3 0 10 | 252 10 6 3 0 13 | 252 13 10 6 3 0 17
Uint8ClampedArray reverse: 0 0 | 0 0 3 | 0 3 0 6 | 0 6 3 0 10 | 0 10 6 3 0 14 | 0 14 10 6 3 0 17
Int16Array reverse: -4 0 | -4 0 3 | -4 3 0 6 | -4 6 3 0 10 | -4 10 6 3 0 13 | -4 13 10 6 3 0 17
Uint16Array reverse: 65532 0 | 65532 0 3 | 65532 3 0 6 | 65532 6 3 0 10 | 65532 10 6 3 0 13 | 65532 13 10 6 3 0 17
Int32Array reverse: -4 0 | -4 0 3 | -4 3 0 6 | -4 6 3 0 10 | -4 10 6 3 0 13 | -4 13 10 6 3 0 17
Uint32Array reverse: 4294967292 0 | 4294967292 0 3 | 4294967292 3 0 6 | 4294967292 6 3 0 10 | 4294967292 10 6 3 0 13 | 4294967292 13 10 6 3 0 17
Float32Array reverse: -4 -0.5 | -4 -0.5 3 | -4 3 -0.5 6.5 | -4 6.5 3 -0.5 10 | -4 10 6.5 3 -0.5 13.5 | -4 13.5 10 6.5 3 -0.5 17
Float64Array reverse: -4 -0.5 | -4 -0.5 3 | -4 3 -0.5 6.5 | -4 6.5 3 -0.5 10 | -4 10 6.5 3 -0.5 13.5 | -4 13.5 10 6.5 3 -0.5 17
BigInt64Array reverse: -4 -1 | -4 -1 2 | -4 2 -1 5 | -4 5 2 -1 8 | -4 8 5 2 -1 11 | -4 11 8 5 2 -1 14
BigUint64Array reverse: 18446744073709551612 18446744073709551615 | 18446744073709551612 18446744073709551615 2 | 18446744073709551612 2 18446744073709551615 5 | 18446744073709551612 5 2 18446744073709551615 8 | 18446744073709551612 8 5 2 18446744073709551615 11 | 18446744073709551612 11 8 5 2 18446744073709551615 14
nan bits: 0 0 0 0 0 0 0 128 0 0 0 0 0 0 0 0 0 1 2 3 4 5 248 127
Uint8Array from: Int8 1 -56 -1 | Uint8 1 200 255 | Uint8Clamped 1 200 255 | Int16 1 200 255 | Uint16 1 200 255 | Int32 1 200 255 | Uint32 1 200 255 | Float32 1 200 255 | Float64 1 200 255 | BigInt64 TypeError | BigUint64 TypeError
Int16Array from: Int8 -2 44 -1 | Uint8 254 44 255 | Uint8Clamped 0 255 255 | Int16 -2 300 32767 | Uint16 65534 300 32767 | Int32 -2 300 32767 | Uint32 4294967294 300 32767 | Float32 -2 300 32767 | Float64 -2 300 32767 | BigInt64 TypeError | BigUint64 TypeError
Float64Array from: Int8 1 -3 0 0 0 | Uint8 1 253 0 0 0 | Uint8Clamped 2 0 255 0 255 | Int16 1 -3 -7168 0 0 | Uint16 1 65533 58368 0 0 | Int32 1 -3 1410065408 0 0 | Uint32 1 4294967293 1410065408 0 0 | Float32 1.5 -3.700000047683716 10000000000 NaN Infinity | Float64 1.5 -3.7 10000000000 NaN Infinity | BigInt64 TypeError | BigUint64 TypeError
BigInt64Array from: Int8 TypeError | Uint8 TypeError | Uint8Clamped TypeError | Int16 TypeError | Uint16 TypeError | Int32 TypeError | Uint32 TypeError | Float32 TypeError | Float64 TypeError | BigInt64 -1 4611686018427387904 | BigUint64 18446744073709551615 4611686018427387904
window: 7 6 5 / 8 7
mapper: 18 17 16 15 14 13
subclass: true 1 9 8 7 6 5 4
own iterator: 7 8
prototype iterator: 4
next counted: 9 8 6
tracking: 1 2 3 4 0 0 / 0 0 4 3 2 1
from not constructor: TypeError";
    let mut engine = Engine::new();
    let value = engine.eval(source).expect("the program runs");
    assert_eq!(engine.to_rust_string(value).expect("a string"), expected);
}
