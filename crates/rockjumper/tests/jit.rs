// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What compiled code must agree with the interpreter about.
//!
//! Each engine here compiles after a few calls (`Engine::stress_jit`), so short tests reach
//! compiled code and the deopt paths.

use rockjumper::{Api, Engine};

#[test]
fn weak_map_heap_primitives_survive_collection() {
    let source = concat!(
        include_str!("data/weak-map-values.js"),
        "\nweakMapValuesResult"
    );
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        if mode == 1 {
            engine.stress_gc(1);
        }
        if mode == 2 {
            engine.stress_jit(1);
        }
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect();
            Ok(rockjumper::Value::UNDEFINED)
        });
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "weak map values ok"
        );
    }
}

#[test]
fn a_shifted_run_trimmed_at_its_front_survives_collections_at_every_size() {
    let source = concat!(
        include_str!("data/shift-trims-front.js"),
        "\nshiftTrimsFrontResult"
    );
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 2 { 1 } else { 7 });
        if mode == 1 {
            engine.stress_gc(64);
        }
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect_major();
            Ok(rockjumper::Value::UNDEFINED)
        });
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "shift ok",
            "mode {mode}"
        );
    }
}

#[test]
fn a_for_of_step_compiled_on_smi_arrays_answers_for_every_other_array_too() {
    let source = concat!(
        include_str!("data/for-of-element-classes.js"),
        "\nforOfElementClassesResult"
    );
    assert_eq!(run(source), "for of ok");
    assert_eq!(run_under_stress(source), "for of ok");
    assert_eq!(run_while_deoptimizing(source), "for of ok");
}

#[test]
fn a_call_of_function_call_at_a_site_of_many_callees_answers_as_the_interpreter() {
    let source = concat!(
        include_str!("data/function-call-generic.js"),
        "\nfunctionCallGenericResult"
    );
    assert_eq!(run(source), "function call ok");
    assert_eq!(run_under_stress(source), "function call ok");
    assert_eq!(run_while_deoptimizing(source), "function call ok");
}

#[test]
fn a_views_byte_offset_and_buffer_answer_as_the_getters_compiled_or_not() {
    let source = concat!(
        include_str!("data/view-offset-buffer.js"),
        "\nviewOffsetBufferResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        "view offset buffer ok"
    );
    assert_eq!(run(source), "view offset buffer ok");
    assert_eq!(run_under_stress(source), "view offset buffer ok");
    assert_eq!(run_while_deoptimizing(source), "view offset buffer ok");
}

#[test]
fn arguments_handed_on_by_apply_are_what_the_caller_passed_compiled_or_not() {
    let source = concat!(
        include_str!("data/arguments-forwarded.js"),
        "\nargumentsForwardedResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        "arguments forwarded ok"
    );
    assert_eq!(run(source), "arguments forwarded ok");
    assert_eq!(run_under_stress(source), "arguments forwarded ok");
    assert_eq!(run_while_deoptimizing(source), "arguments forwarded ok");
}

#[test]
fn number_is_finite_answers_for_any_value_with_nothing_converted() {
    let source = concat!(
        include_str!("data/number-is-finite.js"),
        "\nnumberIsFiniteResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), "number is finite ok");
    assert_eq!(run(source), "number is finite ok");
    assert_eq!(run_under_stress(source), "number is finite ok");
    assert_eq!(run_while_deoptimizing(source), "number is finite ok");
}

#[test]
fn a_string_is_joined_with_strings_and_numbers_at_one_site() {
    let source = concat!(
        include_str!("data/join-text-or-number.js"),
        "\njoinTextOrNumberResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        "join text or number ok"
    );
    assert_eq!(run(source), "join text or number ok");
    assert_eq!(run_under_stress(source), "join text or number ok");
    assert_eq!(run_while_deoptimizing(source), "join text or number ok");
}

#[test]
fn object_has_own_answers_for_an_object_and_is_the_built_ins_for_the_rest() {
    let source = concat!(include_str!("data/has-own-of.js"), "\nhasOwnOfResult");
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), "has own of ok");
    assert_eq!(run(source), "has own of ok");
    assert_eq!(run_under_stress(source), "has own of ok");
    assert_eq!(run_while_deoptimizing(source), "has own of ok");
}

#[test]
fn a_push_of_an_object_onto_a_run_of_integers_widens_its_kind_before_the_store() {
    // Pushing an object onto an array of integers makes it an array of values first, so a sum
    // compiled for integers checks the kind, also across collections.
    let source = "
        var objs = [{k: 1}, {k: 2}, {k: 3}];
        function add(a, o) { var k = o.k; a.push(o); return a.length + k; }
        function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s; }
        var t = 0, last = '';
        for (var r = 0; r < 600; r++) t += add([objs[0]], objs[r % 3]);
        for (var r = 0; r < 600; r++) t += sum([r, 1, 2]);
        for (var r = 0; r < 600; r++) {
            var a = [7, 8];
            t += add(a, objs[r % 3]) + a[2].k + a[0];
            last = sum(a);
        }
        t + ' ' + last
    ";
    let answer = "192300 15[object Object]";
    assert_eq!(run(source), answer);
    assert_eq!(run_under_stress(source), answer);
    assert_eq!(run_while_deoptimizing(source), answer);
}

#[test]
fn a_hot_chain_past_eight_bodies_left_at_its_ninth_answers_with_every_frame() {
    // A chain of nine inlined callees meets a string at the ninth. Each frame is rebuilt with its
    // own values, and the stack names each in order.
    let source = "
        Error.stackTraceLimit = 20;
        function f10(x) { if (typeof x === 'string') return x.length * 1000 + depth(); return x + 10; }
        function f9(x) { return f10(x + 0) + 9; }
        function f8(x) { return f9(x) + 8; }
        function f7(x) { return f8(x) + 7; }
        function f6(x) { return f7(x) + 6; }
        function f5(x) { return f6(x) + 5; }
        function f4(x) { return f5(x) + 4; }
        function f3(x) { return f4(x) + 3; }
        function f2(x) { return f3(x) + 2; }
        function f1(x) { var s = 0; for (var k = 0; k < 4; k++) s += f2(x); return s + 1; }
        function depth() {
            var names = String(new Error().stack).match(/\\bf(?:10|[1-9])\\b/g) || [];
            return names.join(',') === 'f10,f9,f8,f7,f6,f5,f4,f3,f2,f1' ? 1 : 0;
        }
        function run(v) { var t = 0; for (var i = 0; i < 1500; i++) t += f1(v === undefined ? i & 7 : v); return t; }
        var t = 0;
        for (var r = 0; r < 80; r++) t += run();
        t + ' ' + run('abc')
    ";
    let answer = "27717440 24271500";
    assert_eq!(run(source), answer);
    assert_eq!(run_under_stress(source), answer);
    assert_eq!(run_while_deoptimizing(source), answer);
}

#[test]
fn a_kind_check_lifted_past_pushes_lets_an_empty_array_of_another_kind_through() {
    use rockjumper::host::Config;
    // Its check lifted out of a loop that pushes into an array of its own, taught on arrays of
    // objects, then asked of empty arrays of numbers, whose loop never turns, and of doubles.
    let warm = "
        function copy(from) {
            var out = [];
            for (var i = 0; i < from.length; i++) { var x = from[i]; out.push(x); }
            return out;
        }
        var objects = [{v: 1}, {v: 2}, {v: 3}];
        var n = 0;
        for (var r = 0; r < 3000; r++) n += copy(objects).length;
        n
    ";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(warm).expect("it runs"), "9000");
    let before = engine.jit_counters().deopts;
    let empty = engine
        .eval_to_string("var e = 0; for (var r = 0; r < 200; r++) e += copy([]).length; e")
        .expect("it runs");
    assert_eq!(empty, "0");
    assert_eq!(
        engine.jit_counters().deopts,
        before,
        "an empty array's loop turns none, so its kind is asked of nothing"
    );
    let doubles = engine
        .eval_to_string("copy([1.5, 2.5]).join() + ' ' + copy(objects)[2].v")
        .expect("it runs");
    assert_eq!(doubles.trim_matches(['"', '\'']), "1.5,2.5 3");
}

#[test]
fn arguments_handed_to_a_programs_own_slice_are_made_and_the_body_kept() {
    use rockjumper::host::Config;
    // The shape of `Array.prototype.slice.call(arguments, 2)`, a function of the program's own
    // called, which needs the object made.
    let source = r#""use strict";
        var _ = { slice: function (a, s) { return Array.prototype.slice.call(a, s); } };
        var seen = 0;
        function warning(code, token) { seen += _.slice(arguments, 2).length + code.length; }
        for (var i = 0; i < 3000; i++) {
            if (i % 3 == 0) warning("W1", null, i);
            else if (i % 3 == 1) warning("W2", null);
            else warning("W3", null, i, i, i);
        }
        seen"#;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(source).expect("it runs"), "10000");
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts < 20,
        "{deopts} deopts, the body handed back at the call each time"
    );
}

#[test]
fn a_bound_function_with_arguments_is_called_with_them_before_the_callers() {
    let source = concat!(
        include_str!("data/bound-arguments.js"),
        "\nboundArgumentsResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), "bound arguments ok");
    assert_eq!(run(source), "bound arguments ok");
    assert_eq!(run_under_stress(source), "bound arguments ok");
    assert_eq!(run_while_deoptimizing(source), "bound arguments ok");
}

#[test]
fn a_private_brand_check_answers_by_the_layouts_its_site_learned() {
    let source = concat!(
        include_str!("data/private-in-sites.js"),
        "\nprivateInSitesResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), "private in ok");
    assert_eq!(run(source), "private in ok");
    assert_eq!(run_under_stress(source), "private in ok");
    assert_eq!(run_while_deoptimizing(source), "private in ok");
}

#[test]
fn a_derived_classs_field_initializer_runs_in_place_on_its_super_answer() {
    let source = concat!(
        include_str!("data/derived-field-initializers.js"),
        "\nderivedFieldInitializersResult"
    );
    let expected = "31498500 1500 3000 3000 278970000 seed,open,varying,arrow,target,after,last \
                    2994 6 1350165000 25000500000 8997000";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_rest_in_an_array_destructuring_is_compiled_and_leaves_its_iterator_done() {
    // `[a, b, ...rest] = list` of arrays with holes, a string, a generator and the program's own
    // iterator. One whose `next` throws or answers no object is not closed.
    let source = r"
        function* gen(n) { for (let i = 0; i < n; i++) yield i * 2; }
        function own(n, log, bad) {
            let i = 0;
            return {
                [Symbol.iterator]() { return this; },
                next() {
                    if (bad === 'throw' && i === 2) throw new Error('next');
                    if (bad === 'primitive' && i === 2) return 7;
                    return i < n ? { value: i++, done: false } : { value: 'end', done: true };
                },
                return() { log.push('closed'); return {}; },
            };
        }
        function take(list) { const [a, b, ...rest] = list; return [a, b, rest.length, rest.join('.')].join(); }
        function nested(list) { let x, y, z; [x, ...[y, z]] = list; return [x, y, z].join(); }
        const sparse = [1, 2, 3];
        sparse.length = 5;
        let seen = new Set(), errors = [];
        for (let i = 0; i < 400; i++) {
            const log = [];
            seen.add([take([1, 2, 3, 4]), take([1]), take([1, , 3, , 5]), take(sparse), take(gen(3)),
                take('héllo'), nested([9, 8, 7, 6]), take(own(4, log)) + log.join()].join('|'));
        }
        for (const bad of ['throw', 'primitive']) {
            const log = [];
            try { take(own(5, log, bad)); } catch (e) { errors.push(e.constructor.name + log.join()); }
        }
        [...seen].join(' ') + ' ' + errors.join()
    ";
    let expected =
        "1,2,2,3.4|1,,0,|1,,3,3..5|1,2,3,3..|0,2,1,4|h,é,3,l.l.o|9,8,7|0,1,2,2.3 Error,TypeError";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    every_mode_compiles_to(source, expected);
}

#[test]
fn a_super_call_of_a_spread_list_is_compiled_written_out_or_through_the_engine() {
    // `super(...args)` passing on a rest is inlined with the caller's arguments. Other lists, a
    // parent that is no constructor and a second `super()` take the engine's construct.
    let source = r"
        class A { constructor(...xs) { this.xs = xs; this.nt = new.target.name; } }
        class B extends A { constructor(...args) { super(...args); this.b = 1; } }
        class C extends A { constructor(a, ...rest) { super(a, ...rest, 9); } }
        class D extends A { constructor(list) { super(...list); } }
        class E extends A { constructor(...args) { super(...args); } }
        class F extends A { constructor(...args) { super(...args); super(...args); } }
        function make(i) {
            const b = new B(i, 2), c = new C(i, 3, 4), d = new D(i % 2 ? [i, , 5] : new Set([i, 7]));
            return b.xs.join() + b.nt + b.b + c.xs.join() + c.nt + d.xs.join() + d.nt;
        }
        const big = Array.from({ length: 70 }, (_, i) => i);
        let seen = new Set(), wide = 0;
        for (let i = 0; i < 400; i++) {
            seen.add(make(i % 2));
            wide += new B(...big).xs[69];
        }
        Object.setPrototypeOf(E, null);
        let errors = [];
        try { new E(1); } catch (e) { errors.push(e.constructor.name); }
        try { new F(1); } catch (e) { errors.push(e.constructor.name); }
        [...seen].join(' ') + ' ' + wide + ' ' + errors.join()
    ";
    every_mode_compiles_to(
        source,
        "0,2B10,3,4,9C0,7D 1,2B11,3,4,9C1,,5D 27600 TypeError,ReferenceError",
    );
}

#[test]
fn a_closure_named_where_it_is_made_keeps_its_name_when_a_deopt_makes_it() {
    // `const f = () => …` names the closure where the code makes it. One that only a cold branch
    // reads is left for the hand-back to make, which gives it the name the code gave.
    let source = "function f(n) {
            var out = [];
            for (var r = 0; r < n; r++) {
                const arrow = () => r;
                const plain = function () {};
                if (r === n - 1) out.push(arrow.name, plain.name);
            }
            return out.join();
        }
        f(3000)";
    assert_eq!(run(source), "arrow,plain");
    every_mode_compiles_to(source, "arrow,plain");
}

#[test]
fn a_literal_built_across_a_yield_is_compiled_its_fields_written_by_the_engine() {
    // The object a generator's literal makes lives across its `yield`s, and comes back from the
    // generator's frame of no known layout or record, its later fields the engine's to write.
    let source = r"
        function* inner(x) { yield x; return x * 2; }
        function* load(x) { return { a: x, chain: yield* inner(x), b: 2, c: yield x + 1, d: [x] }; }
        let s = 0, k = '';
        for (let i = 0; i < 2000; i++) {
            const it = load(i % 7);
            let r;
            while (!(r = it.next(i)).done) s += r.value;
            s += r.value.a + r.value.chain + r.value.b + r.value.c + r.value.d[0];
            if (i === 1999) k = Object.keys(r.value).join();
        }
        s + ' ' + k
    ";
    every_mode_compiles_to(source, "2040970 a,chain,b,c,d");
}

#[test]
fn an_index_in_maps_whose_elements_are_now_a_run_and_now_not_settles() {
    // `id in ids` over fresh maps of ids, near zero a run, far from it no run, always found. A
    // compiled `in` bets on the run's kind, and the interpreter running it again after a lost bet
    // notes what answered, so the next body asks the engine rather than losing there again until
    // the body is refused.
    let source = r"
        function used(ids, list) {
            let n = 0;
            for (let i = 0; i < list.length; i++) if (list[i] in ids) n++;
            return n;
        }
        let total = 0;
        for (let r = 0; r < 3000; r++) {
            const ids = {}, list = [];
            const base = r % 4 === 3 ? 200000 + r : 0;
            for (let i = 0; i < 12; i++) { ids[base + i * 3] = true; list.push(base + i * 3); }
            total += used(ids, list);
        }
        total
    ";
    every_mode_compiles_to(source, "36000");
}

#[test]
fn own_symbols_are_listed_for_every_kind_of_object_and_none_for_a_layout_of_names() {
    // A layout of enumerable names only answers none at once. A symbol put in a literal or later,
    // a hidden one, a hidden name beside, a dictionary, an array, a class's instance, a proxy, a
    // frozen object and primitives take the long way.
    let source = r"
        const s1 = Symbol('a'), s2 = Symbol('b');
        const plain = { x: 1, y: 2 };
        const withSym = { x: 1, [s1]: 2 };
        const later = { x: 1 }; later[s2] = 3;
        const hidden = { x: 1 }; Object.defineProperty(hidden, s1, { value: 1, enumerable: false });
        const nonEnum = { x: 1 }; Object.defineProperty(nonEnum, 'y', { value: 2, enumerable: false });
        const dict = {}; for (let i = 0; i < 40; i++) dict['k' + i] = i; delete dict.k3; dict[s1] = 1;
        const arr = [1, 2]; arr[s2] = 1;
        class K { constructor() { this.a = 1; this[s1] = 2; } }
        const proxy = new Proxy({ [s2]: 1, z: 1 }, {});
        const frozen = Object.freeze({ q: 1, [s1]: 1 });
        const names = (o) => Object.getOwnPropertySymbols(o).map(String).join('+') || '-';
        const out = [];
        for (let r = 0; r < 300; r++) {
          const row = [plain, withSym, later, hidden, nonEnum, dict, arr, new K(), proxy, frozen, 'str', 5].map(names).join(' ');
          if (r === 0 || r === 299) out.push(row);
        }
        out.join(' | ')
    ";
    let row =
        "- Symbol(a) Symbol(b) Symbol(a) - Symbol(a) Symbol(b) Symbol(a) Symbol(b) Symbol(a) - -";
    every_mode_compiles_to(source, &format!("{row} | {row}"));
}

#[test]
fn a_get_trap_is_held_to_the_targets_fixed_properties_on_arrays_and_elements_too() {
    // The trap's answer is checked against a non-configurable property that is not writable, or an
    // accessor without a getter, such as a frozen array's elements and `length`, a `length` made
    // read-only, fixed names and fixed elements. Elements of a run, a sealed array's, writable
    // fixed names and anything absent constrain nothing.
    let source = r"
        const lie = { get(t, k) { return k === 'length' ? 99 : 'lie'; } };
        function read(target, key) { try { return String(new Proxy(target, lie)[key]); } catch (e) { return e.constructor.name; } }
        const plain = [1, 2, 3];
        const frozen = Object.freeze([1, 2, 3]);
        const sealed = Object.seal([1, 2, 3]);
        const holes = [1, , 3];
        const doubles = [1.5, 2.5];
        const fixedRO = {}; Object.defineProperty(fixedRO, 'x', { value: 1, writable: false, configurable: false });
        const fixedRW = {}; Object.defineProperty(fixedRW, 'x', { value: 1, writable: true, configurable: false });
        const noGetter = {}; Object.defineProperty(noGetter, 'x', { set(v) {}, configurable: false });
        const arrRO = [1]; Object.defineProperty(arrRO, 'name', { value: 'n', writable: false, configurable: false });
        const lenRO = [1, 2]; Object.defineProperty(lenRO, 'length', { writable: false });
        const objIdx = { 0: 'a', 1: 'b' };
        const objIdxRO = { 0: 'a' }; Object.defineProperty(objIdxRO, 1, { value: 'b', writable: false, configurable: false });
        const cases = [[plain, 0], [plain, 5], [plain, 'length'], [frozen, 0], [frozen, 'length'], [sealed, 1], [sealed, 'length'],
          [holes, 1], [doubles, 0], [fixedRO, 'x'], [fixedRW, 'x'], [noGetter, 'x'], [arrRO, 'name'], [lenRO, 'length'], [lenRO, 0],
          [objIdx, 0], [objIdxRO, 1], [objIdxRO, 0]];
        let out = [];
        for (let r = 0; r < 300; r++) {
          const row = cases.map(([t, k]) => read(t, k)).join(',');
          if (r === 0 || r === 299) out.push(row);
        }
        out.join(' | ')
    ";
    let row = "lie,lie,99,TypeError,TypeError,lie,99,lie,lie,TypeError,lie,TypeError,TypeError,TypeError,lie,lie,TypeError,lie";
    every_mode_compiles_to(source, &format!("{row} | {row}"));
}

#[test]
fn a_derived_constructors_this_kept_in_a_scope_is_bound_by_compiled_code() {
    // The bound `this` is checked for the hole and stored. A second `super()` throws, and `this`
    // read before `super()` is still in its dead zone, also from an inner block's `return`.
    let source = concat!(
        include_str!("data/derived-this-in-scope.js"),
        "\nderivedThisInScopeResult"
    );
    let expected = "199990000 6667 5990 ReferenceError: Super constructor may only be called once \
                    ReferenceError 3995 ReferenceError 37495000";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn private_methods_installed_as_on_the_last_instance_of_a_layout_answer_as_installed_one_by_one() {
    // Instances of two layouts in turn, an object handed back twice, a non-extensible one, a proxy,
    // a prototype, and classes made after collections.
    let source = concat!(
        include_str!("data/private-methods-remembered.js"),
        "\nprivateMethodsRememberedResult"
    );
    let expected = "63007500 6000 mgmgmg TypeError: Cannot initialize private methods of class Takes \
                    twice on the same object TypeError unbranded mg mg false 82500";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for mode in 0..2 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect_major();
            Ok(rockjumper::Value::UNDEFINED)
        });
        let answer = engine.eval_to_string(source).expect("the source runs");
        assert_eq!(answer.trim_matches(['"', '\'']), expected, "mode {mode}");
    }
}

#[test]
fn a_derived_classs_private_methods_put_on_its_super_answer_by_compiled_code_answer_as_installed() {
    // Fields that call the methods, a field that changes kind late so the body hands back, bases
    // of two layouts, one that hands back an object of its own twice, an initializer that throws.
    let source = concat!(
        include_str!("data/derived-private-in-place.js"),
        "\nderivedPrivateInPlaceResult"
    );
    let expected = "73991001 6000 mmnmmnmmnmmn TypeError 4";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_base_classs_private_fields_and_methods_answer_on_every_subclasss_instances() {
    let source = concat!(
        include_str!("data/private-fields-of-subclasses.js"),
        "\nprivateFieldsOfSubclassesResult"
    );
    let expected = "11599 3000 true false true m TypeError TypeError string";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn object_keys_of_a_dense_run_lists_its_indices_then_its_names() {
    let source = concat!(
        include_str!("data/object-keys-dense.js"),
        "\nobjectKeysDenseResult"
    );
    assert_eq!(run(source), "object keys ok");
    assert_eq!(run_under_stress(source), "object keys ok");
    assert_eq!(run_while_deoptimizing(source), "object keys ok");
}

#[test]
fn a_typed_arrays_byte_length_is_read_from_its_window_and_a_changed_getter_is_asked() {
    let source = concat!(
        include_str!("data/typed-byte-length-compiled.js"),
        "\ntypedByteLengthResult"
    );
    assert_eq!(run(source), "byte length ok");
    assert_eq!(run_under_stress(source), "byte length ok");
    assert_eq!(run_while_deoptimizing(source), "byte length ok");
}

#[test]
fn a_plain_arrays_species_is_made_in_place_and_a_changed_species_is_asked() {
    let source = concat!(
        include_str!("data/array-species-compiled.js"),
        "\narraySpeciesResult"
    );
    assert_eq!(run(source), "array species ok");
    assert_eq!(run_under_stress(source), "array species ok");
    assert_eq!(run_while_deoptimizing(source), "array species ok");
}

#[test]
fn a_plain_arrays_filter_species_is_made_in_place_and_a_changed_species_is_asked() {
    let source = concat!(
        include_str!("data/filter-species-compiled.js"),
        "\nfilterSpeciesResult"
    );
    assert_eq!(run(source), "filter species ok");
    assert_eq!(run_under_stress(source), "filter species ok");
    assert_eq!(run_while_deoptimizing(source), "filter species ok");
}

#[test]
fn a_typed_array_read_by_name_is_answered_by_its_layout_and_its_numeric_names_by_itself() {
    let source = concat!(
        include_str!("data/typed-array-keyed-call.js"),
        "\ntypedArrayKeyedCallResult"
    );
    assert_eq!(run(source), "typed array keyed call ok");
    assert_eq!(run_under_stress(source), "typed array keyed call ok");
    assert_eq!(run_while_deoptimizing(source), "typed array keyed call ok");
    // The interpreter alone remembers what a read of a name found as compiled code does.
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine.eval_to_string(source).expect("the source runs"),
        "'typed array keyed call ok'"
    );
}

#[test]
fn a_base_classs_fields_are_defined_per_subclass_layout_and_fitted_on_the_objects_own() {
    let source = concat!(
        include_str!("data/class-fields-polymorphic-compiled.js"),
        "\nclassFieldsPolymorphicResult"
    );
    assert_eq!(run(source), "class fields polymorphic ok");
    assert_eq!(run_under_stress(source), "class fields polymorphic ok");
    assert_eq!(
        run_while_deoptimizing(source),
        "class fields polymorphic ok"
    );
}

#[test]
fn babels_for_of_helper_steps_arrays_in_place_and_calls_everything_else() {
    let source = concat!(
        include_str!("data/for-of-helper-compiled.js"),
        "\nforOfHelperResult"
    );
    assert_eq!(run(source), "for of helper ok");
    assert_eq!(run_under_stress(source), "for of helper ok");
    assert_eq!(run_while_deoptimizing(source), "for of helper ok");
}

#[test]
fn remainders_by_constants_answer_as_d8_does() {
    let source = "
        function rems(a) { return [a % 3, a % 7, a % 10, a % 1000, a % -3, a % 641, a % 2147483647, a % -2147483647, a % 6]; }
        const vals = [0, 1, -1, 2, -2, 3, -3, 9, -9, 10, -10, 999, -999, 1000, -1000, 123456789, -987654321, 2147483647, -2147483648, 2147483646, -2147483647, 641, -641];
        let h = 0, negzero = 0;
        for (let r = 0; r < 3000; r++) {
            for (const a of vals) for (const x of rems(a ^ (r & 7))) { h = (h * 31 + (x | 0)) | 0; if (x === 0 && 1 / x < 0) negzero++; }
        }
        [h, negzero, String(rems(-6)), String(rems(-2147483648))].join(';')";
    assert_eq!(
        run(source),
        "-259222287;33750;0,-6,-6,-6,0,-6,-6,-6,0;-2,-2,-8,-648,-2,-320,-1,-1,-2"
    );
}

#[test]
fn checked_sums_with_negative_constants_overflow_as_d8_does() {
    let source = "
        function sub6(a) { return a + -6; }
        function add6(a) { return a - -6; }
        function neg6(a) { return -6 + a; }
        function edge(a) { return [a + -4095, a - -4095, a + -4096, a - 4095]; }
        let h = 0;
        for (let r = 0; r < 20000; r++) { const a = (r * 7919) | 0; h = (h + sub6(a) + add6(a) + neg6(a) + edge(a)[0] + edge(a)[1] + edge(a)[2] + edge(a)[3]) | 0; }
        [h, sub6(-2147483648), add6(2147483647), neg6(-2147483647), sub6(5), add6(-10), neg6(4095), String(edge(-2147483648)), String(edge(2147483647))].join(';')";
    assert_eq!(
        run(source),
        "571139024;-2147483654;2147483653;-2147483653;-1;-4;4089;-2147487743,-2147479553,-2147487744,-2147487743;2147479552,2147487742,2147479551,2147479552"
    );
}

#[test]
fn for_of_over_an_array_with_fields_of_its_own_opens_in_the_code_and_sees_every_change() {
    let source = include_str!("data/for-of-array-with-fields.js");
    let expected = "9006000,NaN,7,100,7,0,6";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn new_typed_array_of_the_realms_constructor_answers_as_the_construct() {
    let source = include_str!("data/new-typed-array.js");
    let expected = "0,0/1/0/2,3,7/4294967288,2,1/2/3,9/4,RangeError,true,false ; 2,50/51/-50/2,3,7/-8,8,1/2/3,9/4,RangeError,true,false ; 0,100/101/4294967196/2,3,7/4294967288,2,1/2/3,9/4,RangeError,true,false ; 2,-106/-105/106/2,3,7/-8,8,1/2/3,9/4,RangeError,true,false ; 0,200/201/4294967096/2,3,7/4294967288,2,1/2/3,9/4,RangeError,true,false ; 2,-6/-5/6/2,3,7/-8,8,1/2/3,9/4,RangeError,true,false ; 0,300/301/4294966996/2,3,7/4294967288,2,1/2/3,9/4,RangeError,true,false ; 2,94/95/-94/2,3,7/-8,8,1/2/3,9/4,RangeError,true,false";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn an_index_that_wraps_round_lands_on_its_element() {
    let source = include_str!("data/wrapped-indices.js");
    let expected = "54/54/54/54/54/v16/16.125 55/55/55/55/55 55";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_parameter_the_caller_passed_nothing_for_is_undefined() {
    let source = include_str!("data/few-arguments.js");
    let expected = "u 1 1 1 1 1 1 ; u/u/u 1/u/u 1/2/u 1/2/3 1/2/3 1/2/3 1/2/3 ; 0:uuu 1:1uu 2:12u 3:123 4:123 11:123 12:123 ; \
                    uuuuuuuuuuuu 1uuuuuuuuuuu 12uuuuuuuuuu 123uuuuuuuuu 1234uuuuuuuu 12345678901u 123456789012";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_ropes_units_are_laid_out_where_they_are_first_read() {
    let source = "
        function units(s, i) { return s.length * 1000 + s.charCodeAt(i) + s.charCodeAt(s.length - 1 - i); }
        let sum = 0;
        for (let k = 0; k < 300; k++) {
            const rope = 'ab'.repeat(20) + (k % 10) + 'cd'.repeat(20);
            sum += units(rope, 40) + units(rope, 3) + (rope ? 1 : 0);
        }
        sum";
    let expected = "48690900";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_splice_whose_answer_is_dropped_splices_all_the_same() {
    let source = include_str!("data/splice-dropped.js");
    let expected =
        "7/1,28,0,1,3,4,5/2/1,28,0,1,3,4,5/5/5/0/0/5/5/true/5/1/28,1,44,28,0,2,28,273,112";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_single_character_out_of_the_table_is_compared_by_its_word() {
    let source = include_str!("data/single-characters.js");
    let expected = "454419/454419/454419/454419/454419/454019/454019/454019 56011/56011/56011/56011/56011/56211/56011/56011";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn doubles_kept_across_calls_come_back_where_they_were() {
    let source = include_str!("data/kept-doubles.js");
    let expected = "-8503099.730999";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_double_no_float_immediate_holds_is_read_whole_from_the_code() {
    // None of the three is a float move's immediate, each is loaded from the code's own data.
    let source = r"
        function f(x) { return x * 3.141592653589793 + 2147483648.25 - 1e-300; }
        let s = 0;
        for (let i = 0; i < 20000; i++) s += f(i & 7);
        String(s)";
    let expected = "42949673184904.33";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn array_is_array_of_one_value_is_asked_once() {
    let source = include_str!("data/is-array-twice.js");
    let expected = "-488468822,-979042244,-480553745,1063446774,true,-1671995110";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn an_array_buffer_read_by_index_is_undefined_in_compiled_code() {
    let source = include_str!("data/buffer-by-index.js");
    let expected = "20000 140000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_strings_to_string_is_the_string() {
    let source = include_str!("data/string-itself.js");
    let expected = "80 ; abc0//0/true/true | abc1/x/61/true/true ; abc0/xx/378/true/true/w0/string/false/string/TypeError/TypeError | abc1/xxx/439/true/true/w1/string/false/string/TypeError/TypeError";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_pattern_anchored_at_the_end_is_searched_from_there() {
    let source = include_str!("data/end-anchored.js");
    let expected = "1 ; 5888 ; 40:%a:0,40:%a:1,40:%a:40,40:%a:42,xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx#,40,%a,40:%:0,40:%:1,40:%:39,40:%:41,xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx#,40,%,-0,-1,-1,-3,%ab,-1,null,3:%:0,3:%:1,3:%:2,3:%:4,a%b#,3,%,-0,-1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn new_proxy_reads_no_prototype_of_new_target() {
    let source = "
        let reads = 0;
        const target = new Proxy(function () {}, { get(t, key) { reads++; return t[key]; } });
        const made = Reflect.construct(Proxy, [{ x: 1 }, {}], target);
        let sum = 0;
        for (let i = 0; i < 20000; i++) sum += new Proxy({ x: i }, {}).x;
        [reads, made.x, sum].join()";
    assert_eq!(run(source), "0,1,199990000");
}

#[test]
fn a_rest_handed_on_after_other_arguments_makes_no_array_and_sees_a_replaced_iterator() {
    let source = concat!(
        include_str!("data/rest-forwarded-compiled.js"),
        "\nrestForwardedResult"
    );
    assert_eq!(run(source), "rest forwarded ok");
    assert_eq!(run_under_stress(source), "rest forwarded ok");
    assert_eq!(run_while_deoptimizing(source), "rest forwarded ok");
}

#[test]
fn instanceof_of_a_constant_constructor_answers_by_layout_and_sees_every_change() {
    let source = concat!(
        include_str!("data/instanceof-cases-compiled.js"),
        "\ninstanceofCasesResult"
    );
    assert_eq!(run(source), "instanceof cases ok");
    assert_eq!(run_under_stress(source), "instanceof cases ok");
    assert_eq!(run_while_deoptimizing(source), "instanceof cases ok");
}

#[test]
fn proxy_reads_from_compiled_code_call_the_trap_and_keep_its_invariants() {
    let source = concat!(
        include_str!("data/proxy-reads-compiled.js"),
        "\nproxyReadsResult"
    );
    assert_eq!(run(source), "proxy reads ok");
    assert_eq!(run_under_stress(source), "proxy reads ok");
    assert_eq!(run_while_deoptimizing(source), "proxy reads ok");
}

#[test]
fn a_forwarding_trap_reads_data_from_the_target_and_calls_accessors_with_the_receiver() {
    let source = concat!(
        include_str!("data/proxy-receiver-reads.js"),
        "\nproxyReceiverReadsResult"
    );
    let expected = "total 512008|size through the proxy TypeError|size for another TypeError|hole the receiver another|frozen length 4|getter now data 9";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn names_added_to_maps_and_sets_stay_fields_and_a_proxy_beside_them_keeps_its_traps() {
    let source = concat!(
        include_str!("data/table-named-additions.js"),
        "\ntableNamedAdditionsResult"
    );
    let expected = "total 111185|map 5 9 1 w,n|set true false 4 1|frozen undefined false|strict TypeError|strict ok 1|prototype undefined 0 0|proxy of {} set w,set n,get n,set n,get w,set w,get w|proxy read trap get w|proxy put set extra";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_proxy_over_arrays_keeps_the_invariants_of_frozen_lengths_and_pinned_elements() {
    let source = concat!(
        include_str!("data/proxy-array-invariants.js"),
        "\nproxyArrayInvariantsResult"
    );
    let expected = "plain length 42|plain index 42|frozen length TypeError|frozen array index TypeError|sealed index 42|pinned index TypeError|pinned other index 42|object index TypeError|hole 42|set plain ok|set frozen TypeError|set pinned TypeError|set frozen length TypeError";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn computed_proxy_reads_from_compiled_code_call_the_trap_and_keep_its_invariants() {
    let source = concat!(
        include_str!("data/proxy-keyed-reads.js"),
        "\nproxyKeyedReadsResult"
    );
    assert_eq!(run(source), "proxy keyed reads ok");
    assert_eq!(run_under_stress(source), "proxy keyed reads ok");
    assert_eq!(run_while_deoptimizing(source), "proxy keyed reads ok");
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "proxy keyed reads ok",
        "interpreter"
    );
}

#[test]
fn a_computed_read_of_a_proxy_by_one_symbol_or_name_calls_its_trap_straight() {
    use rockjumper::host::Config;
    for key in ["Symbol('k')", "'name'"] {
        let mut engine = Engine::with_config(Config {
            compile_in_line: true,
            ..Config::default()
        });
        engine
            .eval(&format!(
                "var key = {key}; var target = {{}}; target[key] = 7; var calls = 0;
                 var p = new Proxy(target, {{ get(t, k, r) {{ calls++; return t[k] + 1; }} }});
                 function read(o, k) {{ return o[k]; }}
                 function loop(n) {{ var s = 0; for (var i = 0; i < n; i++) s += read(p, key); return s; }}
                 loop(5000);"
            ))
            .expect("it warms");
        assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
        let before = engine.jit_counters();
        let answer = engine
            .eval_to_string("calls = 0; loop(1000) + ':' + calls")
            .expect("it runs");
        let after = engine.jit_counters();
        assert_eq!(answer.trim_matches(['"', '\'']), "8000:1000", "{key}");
        // A trap the engine's general read calls enters compiled code once a read.
        assert!(
            after.entered < before.entered + 100,
            "{key}: the traps were called the general way: {} -> {}",
            before.entered,
            after.entered
        );
        assert_eq!(
            after.deopts, before.deopts,
            "{key}: the reads left their body"
        );
    }
}

#[test]
fn arguments_past_the_mapped_parameters_read_as_the_callers_words() {
    let source = concat!(
        include_str!("data/arguments-past-mapped.js"),
        "\nargumentsPastMappedResult"
    );
    assert_eq!(run(source), "arguments past mapped ok");
    assert_eq!(run_under_stress(source), "arguments past mapped ok");
    assert_eq!(run_while_deoptimizing(source), "arguments past mapped ok");
}

#[test]
fn a_catch_the_body_runs_itself_checks_what_the_throwing_call_changed() {
    let source = concat!(
        include_str!("data/catch-after-resize.js"),
        "\ncatchAfterResizeResult"
    );
    assert_eq!(run(source), "catch after resize ok");
    assert_eq!(run_under_stress(source), "catch after resize ok");
    assert_eq!(run_while_deoptimizing(source), "catch after resize ok");
}

#[test]
fn a_read_only_arguments_in_a_local_or_read_from_its_end_is_made_only_where_the_body_leaves() {
    let source = concat!(
        include_str!("data/arguments-unmade.js"),
        "\nargumentsUnmadeResult"
    );
    assert_eq!(run(source), "arguments unmade ok");
    assert_eq!(run_under_stress(source), "arguments unmade ok");
    assert_eq!(run_while_deoptimizing(source), "arguments unmade ok");
}

#[test]
fn a_dictionary_object_deletes_in_place_and_keeps_its_order() {
    let source = concat!(
        include_str!("data/delete-in-place.js"),
        "\ndeleteInPlaceResult"
    );
    assert_eq!(run(source), "delete in place ok");
    assert_eq!(run_under_stress(source), "delete in place ok");
    assert_eq!(run_while_deoptimizing(source), "delete in place ok");
}

#[test]
fn typeof_of_proxies_and_collections_is_answered_in_compiled_code() {
    let source = concat!(
        include_str!("data/typeof-internal.js"),
        "\ntypeofInternalResult"
    );
    assert_eq!(run(source), "typeof internal ok");
    assert_eq!(run_under_stress(source), "typeof internal ok");
    assert_eq!(run_while_deoptimizing(source), "typeof internal ok");
}

#[test]
fn a_global_learned_before_others_were_added_folds_and_follows_changes() {
    let source = concat!(include_str!("data/global-fold.js"), "\nglobalFoldResult");
    assert_eq!(run(source), "global fold ok");
    assert_eq!(run_under_stress(source), "global fold ok");
    assert_eq!(run_while_deoptimizing(source), "global fold ok");
}

#[test]
fn index_of_and_reflect_get_in_compiled_code_answer_as_the_methods() {
    let source = concat!(
        include_str!("data/index-of-reflect-get.js"),
        "\nindexOfReflectGetResult"
    );
    assert_eq!(run(source), "index of reflect get ok");
    assert_eq!(run_under_stress(source), "index of reflect get ok");
    assert_eq!(run_while_deoptimizing(source), "index of reflect get ok");
}

#[test]
fn a_step_whose_next_died_is_written_out_for_its_body_and_checked() {
    let source = concat!(include_str!("data/dead-callees.js"), "\ndeadCalleesResult");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 2 { 1 } else { 7 });
        if mode == 1 {
            engine.stress_gc(1);
        }
        engine.host_function("gc", 0, |engine, _, _| {
            engine.collect();
            Ok(rockjumper::Value::UNDEFINED)
        });
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "dead callees ok",
            "mode {mode}"
        );
    }
}

#[test]
fn for_of_loops_over_a_programs_own_iterators_in_compiled_code_answer_as_the_loop() {
    let source = concat!(include_str!("data/for-of-own.js"), "\nforOfOwnResult");
    assert_eq!(run(source), "for of own ok");
    assert_eq!(run_under_stress(source), "for of own ok");
    assert_eq!(run_while_deoptimizing(source), "for of own ok");
}

#[test]
fn array_joins_in_compiled_code_answer_as_the_method() {
    let source = concat!(include_str!("data/array-join.js"), "\narrayJoinResult");
    assert_eq!(run(source), "array join ok");
    assert_eq!(run_under_stress(source), "array join ok");
    assert_eq!(run_while_deoptimizing(source), "array join ok");
}

#[test]
fn string_splits_in_compiled_code_answer_as_the_method() {
    let source = concat!(include_str!("data/string-split.js"), "\nstringSplitResult");
    assert_eq!(run(source), "string split ok");
    assert_eq!(run_under_stress(source), "string split ok");
    assert_eq!(run_while_deoptimizing(source), "string split ok");
}

#[test]
fn parse_int_of_an_integer_in_compiled_code_answers_as_the_function() {
    let source = concat!(include_str!("data/parse-int.js"), "\nparseIntResult");
    assert_eq!(run(source), "parse int ok");
    assert_eq!(run_under_stress(source), "parse int ok");
    assert_eq!(run_while_deoptimizing(source), "parse int ok");
}

#[test]
fn a_boolean_compared_loosely_with_a_boolean_in_compiled_code_answers_as_the_operator() {
    let source = concat!(
        include_str!("data/loose-boolean.js"),
        "\nlooseBooleanResult"
    );
    assert_eq!(run(source), "loose boolean ok");
    assert_eq!(run_under_stress(source), "loose boolean ok");
    assert_eq!(run_while_deoptimizing(source), "loose boolean ok");
}

#[test]
fn closures_only_hand_backs_name_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/closure-hand-backs.js"),
        "\nclosureHandBacksResult"
    );
    assert_eq!(run(source), "9740,11256.5,146295");
    assert_eq!(run_in_fast_tier(source), "9740,11256.5,146295");
    assert_eq!(run_under_stress(source), "9740,11256.5,146295");
    assert_eq!(run_while_deoptimizing(source), "9740,11256.5,146295");
}

/// The Fast tier as the top one (`--no-turbofan`), so nothing later hoists a check.
fn run_in_fast_tier(source: &str) -> String {
    let config = rockjumper::host::Config {
        compiler_policy: rockjumper::CompilationTier::Fast,
        fast_tier: false,
        ..rockjumper::host::Config::default()
    };
    let mut engine = Engine::with_config(config);
    engine.stress_jit(7);
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn loops_written_out_once_before_themselves_answer_as_the_interpreter() {
    let source = concat!(include_str!("data/loop-peel.js"), "\nloopPeelResult");
    assert_eq!(run_in_fast_tier(source), "loop peel ok");
    assert_eq!(run(source), "loop peel ok");
    assert_eq!(run_under_stress(source), "loop peel ok");
    assert_eq!(run_while_deoptimizing(source), "loop peel ok");
}

#[test]
fn an_instanceof_answered_in_place_and_what_it_decided_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/instanceof-decides.js"),
        "\ninstanceofDecidesResult"
    );
    assert_eq!(run(source), "instanceof decides ok");
    assert_eq!(run_in_fast_tier(source), "instanceof decides ok");
    assert_eq!(run_under_stress(source), "instanceof decides ok");
    assert_eq!(run_while_deoptimizing(source), "instanceof decides ok");
}

#[test]
fn bounds_checks_against_power_of_two_views_answer_as_the_interpreter() {
    let source = concat!(include_str!("data/view-masks.js"), "\nviewMasksResult");
    assert_eq!(run(source), "view masks ok");
    assert_eq!(run_in_fast_tier(source), "view masks ok");
    assert_eq!(run_under_stress(source), "view masks ok");
    assert_eq!(run_while_deoptimizing(source), "view masks ok");
}

#[test]
fn sign_extensions_and_constant_tests_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/sign-extensions.js"),
        "\nsignExtensionsResult"
    );
    assert_eq!(run(source), "sign extensions ok");
    assert_eq!(run_in_fast_tier(source), "sign extensions ok");
    assert_eq!(run_under_stress(source), "sign extensions ok");
    assert_eq!(run_while_deoptimizing(source), "sign extensions ok");
}

#[test]
fn loose_equality_of_references_answers_as_the_interpreter() {
    let source = concat!(
        include_str!("data/loose-references.js"),
        "\nlooseReferencesResult"
    );
    assert_eq!(run(source), "loose references ok");
    assert_eq!(run_in_fast_tier(source), "loose references ok");
    assert_eq!(run_under_stress(source), "loose references ok");
    assert_eq!(run_while_deoptimizing(source), "loose references ok");
}

#[test]
fn loose_equality_of_strings_beside_references_answers_as_the_interpreter() {
    let source = concat!(include_str!("data/loose-texts.js"), "\nlooseTextsResult");
    assert_eq!(run(source), "loose texts ok");
    assert_eq!(run_in_fast_tier(source), "loose texts ok");
    assert_eq!(run_under_stress(source), "loose texts ok");
    assert_eq!(run_while_deoptimizing(source), "loose texts ok");
}

#[test]
fn a_loose_equality_of_booleans_and_strings_is_not_bet_to_be_of_strings_and_references() {
    use rockjumper::host::Config;
    // `a.awake() == b.awake()` and a string compare at one site. A pair of booleans is not one
    // the text-or-reference compare takes, so it is not taken, and nothing leaves.
    let source = r#"
        function same(a, b) { return a == b ? 1 : 0; }
        let n = 0;
        for (let i = 0; i < 40000; i++) {
            n += same(i % 3 == 0, i % 2 == 0) + same(i % 5 ? "on" : "off", "on") + same(null, undefined);
        }
        n
    "#;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(source).expect("it runs"), "92000");
    assert_eq!(
        engine.jit_counters().deopts,
        0,
        "the compare left for a pair of booleans"
    );
}

#[test]
fn object_create_of_a_prototype_not_known_when_built_answers_as_the_built_in() {
    // The prototypes taking turns, one of them `null`, so the build knows none of them, and once a
    // value that is no prototype, which throws in the compiled loop as the built-in does.
    let source = r#"
        const protos = [{ kind: 1 }, { kind: 2 }, null, { kind: 3 }];
        function make(i, extra) {
            const t = Object.create(protos[i & 3], extra);
            t.at = i;
            return t;
        }
        let sum = 0, thrown = "";
        for (let i = 0; i < 40000; i++) {
            if (i === 30001) protos[1] = 7;
            try {
                const t = make(i, undefined);
                sum += (Object.getPrototypeOf(t) === protos[i & 3] ? 1 : 0) + (t.kind || 0) + (t.at === i ? 1 : 0);
            } catch (error) {
                thrown += error.constructor.name;
                protos[1] = { kind: 2 };
            }
        }
        const described = make(1, { x: { value: 5, enumerable: true } });
        sum + " " + thrown + " " + described.x + " " + described.kind
    "#;
    assert_eq!(run(source), "139996 TypeError 5 2");
    assert_eq!(run_in_fast_tier(source), "139996 TypeError 5 2");
    assert_eq!(run_while_deoptimizing(source), "139996 TypeError 5 2");
}

#[test]
fn a_slice_from_the_start_copies_as_the_built_in() {
    // A parser's stacks cut by `slice(0, -len)` in a hot loop, ends past the length and before the
    // start, runs of doubles and of holes, then an end that is no integer, which leaves.
    let source = r#"
        function cut(list, end) { return list.slice(0, end); }
        const ints = [1, 2, 3, 4, 5, 6, 7, 8];
        const doubles = [1.5, 2.5, 3.5, 4.5];
        const holes = [1, , 3, , 5];
        let out = "";
        let sum = 0;
        for (let i = 0; i < 40000; i++) {
            const a = cut(ints, -1 - (i & 3));
            const b = cut(ints, (i & 15) - 4);
            const c = cut(doubles, i & 7);
            sum += a.length + b.length + c.length + (c.length ? c[c.length - 1] : 0);
            if (i === 39999) {
                out = [a.join(), b.join(), c.join(), cut(ints, -20).length, cut(holes, -1).length,
                    1 in cut(holes, 3), cut(ints, 2.5).join()].join("|");
            }
        }
        sum + " " + out
    "#;
    let expected = "662500 1,2,3,4|1,2,3,4,5,6,7,8|1.5,2.5,3.5,4.5|0|4|false|1,2";
    assert_eq!(run(source), expected);
    assert_eq!(run_in_fast_tier(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn object_to_string_called_on_a_value_answers_as_the_built_in() {
    // `Object.prototype.toString.call(x)` in a hot loop over every kind, a tag of the program's
    // own, a tag getter that throws, then a tag put on `Array.prototype` late.
    let source = r#"
        function tag(x) { return Object.prototype.toString.call(x); }
        const tagged = { [Symbol.toStringTag]: "Mine" };
        const throwing = { get [Symbol.toStringTag]() { throw new RangeError("no tag"); } };
        const values = [[1], { a: 1 }, null, undefined, 3, "s", tag, new Date(0), tagged, true];
        let out = "";
        let thrown = 0;
        for (let i = 0; i < 40000; i++) {
            out = tag(values[i % values.length]);
            if (i % 1000 === 999) {
                try { tag(throwing); } catch (error) { if (error instanceof RangeError) thrown++; }
            }
        }
        const all = values.map(tag).join(",");
        Array.prototype[Symbol.toStringTag] = "Late";
        let late = "";
        for (let i = 0; i < 1000; i++) late = tag(values[0]);
        all + " " + thrown + " " + late
    "#;
    let expected = "[object Array],[object Object],[object Null],[object Undefined],[object Number],\
                    [object String],[object Function],[object Date],[object Mine],[object Boolean] \
                    40 [object Late]";
    assert_eq!(run(source), expected);
    assert_eq!(run_in_fast_tier(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn scopes_written_as_they_are_made_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/scope-stored-whole.js"),
        "\nscopeStoredWholeResult"
    );
    assert_eq!(run(source), "scope stored whole ok");
    assert_eq!(run_in_fast_tier(source), "scope stored whole ok");
    assert_eq!(run_under_stress(source), "scope stored whole ok");
    assert_eq!(run_while_deoptimizing(source), "scope stored whole ok");
}

#[test]
fn loops_answer_as_the_interpreter_for_the_locals_they_do_not_write() {
    let source = concat!(
        include_str!("data/loop-unwritten.js"),
        "\nloopUnwrittenResult"
    );
    assert_eq!(run(source), "loop unwritten ok");
    assert_eq!(run_in_fast_tier(source), "loop unwritten ok");
    assert_eq!(run_under_stress(source), "loop unwritten ok");
    assert_eq!(run_while_deoptimizing(source), "loop unwritten ok");
}

#[test]
fn a_prototypes_first_element_ends_the_bodies_that_took_it_to_have_none() {
    let source = concat!(
        include_str!("data/prototype-elements.js"),
        "\nprototypeElementsResult"
    );
    assert_eq!(run(source), "prototype elements ok");
    assert_eq!(run_in_fast_tier(source), "prototype elements ok");
    assert_eq!(run_under_stress(source), "prototype elements ok");
    assert_eq!(run_while_deoptimizing(source), "prototype elements ok");
}

#[test]
fn calls_of_fixed_and_written_function_declarations_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/fixed-functions.js"),
        "\nfixedFunctionsResult"
    );
    assert_eq!(run(source), "fixed functions ok");
    assert_eq!(run_in_fast_tier(source), "fixed functions ok");
    assert_eq!(run_under_stress(source), "fixed functions ok");
    assert_eq!(run_while_deoptimizing(source), "fixed functions ok");
}

#[test]
fn strings_loops_build_in_place_answer_as_the_interpreter() {
    let source = concat!(
        include_str!("data/string-builders.js"),
        "\nstringBuildersResult"
    );
    assert_eq!(run(source), "string builders ok");
    assert_eq!(run_in_fast_tier(source), "string builders ok");
    assert_eq!(run_under_stress(source), "string builders ok");
    assert_eq!(run_while_deoptimizing(source), "string builders ok");
}

#[test]
fn an_element_read_of_a_view_or_a_run_answers_as_the_engine() {
    let source = concat!(include_str!("data/view-or-run.js"), "\nviewOrRunResult");
    assert_eq!(run(source), "view or run ok");
    assert_eq!(run_under_stress(source), "view or run ok");
    assert_eq!(run_while_deoptimizing(source), "view or run ok");
}

#[test]
fn bigints_ordered_in_place_answer_as_the_operators() {
    let source = concat!(include_str!("data/bigint-order.js"), "\nbigintOrderResult");
    assert_eq!(run(source), "bigint order ok");
    assert_eq!(run_under_stress(source), "bigint order ok");
    assert_eq!(run_while_deoptimizing(source), "bigint order ok");
}

#[test]
fn strict_equality_by_bits_answers_as_the_operator_for_strings_not_canonical() {
    let source = concat!(
        include_str!("data/identity-compare.js"),
        "\nidentityCompareResult"
    );
    assert_eq!(run(source), "identity compare ok");
    assert_eq!(run_under_stress(source), "identity compare ok");
    assert_eq!(run_while_deoptimizing(source), "identity compare ok");
}

#[test]
fn a_chain_of_compares_against_canonical_strings_answers_as_the_operator_for_every_value() {
    let source = concat!(
        include_str!("data/canonical-chain.js"),
        "\ncanonicalChainResult"
    );
    assert_eq!(run(source), "canonical chain ok");
    assert_eq!(run_under_stress(source), "canonical chain ok");
    assert_eq!(run_while_deoptimizing(source), "canonical chain ok");
}

#[test]
fn a_function_becomes_its_source_until_something_overrides_how() {
    let source = concat!(
        include_str!("data/function-primitive.js"),
        "\nfunctionPrimitiveResult"
    );
    assert_eq!(run(source), "function primitive ok");
    assert_eq!(run_under_stress(source), "function primitive ok");
    assert_eq!(run_while_deoptimizing(source), "function primitive ok");
}

#[test]
fn weak_collections_looked_up_in_place_answer_as_the_methods() {
    let source = concat!(include_str!("data/weak-lookups.js"), "\nweakLookupsResult");
    assert_eq!(run(source), "weak lookups ok");
    assert_eq!(run_under_stress(source), "weak lookups ok");
    assert_eq!(run_while_deoptimizing(source), "weak lookups ok");
}

#[test]
fn char_at_outside_the_string_is_the_empty_string_without_leaving() {
    let source = concat!(
        include_str!("data/char-at-outside.js"),
        "\ncharAtOutsideResult"
    );
    assert_eq!(run(source), "char at ok");
    assert_eq!(run_under_stress(source), "char at ok");
    assert_eq!(run_while_deoptimizing(source), "char at ok");
}

#[test]
fn a_keyed_read_the_table_has_no_answer_for_walks_once_and_answers_as_the_general_read() {
    let source = concat!(include_str!("data/keyed-walk.js"), "\nkeyedWalkResult");
    assert_eq!(run(source), "keyed walk ok");
    assert_eq!(run_under_stress(source), "keyed walk ok");
    assert_eq!(run_while_deoptimizing(source), "keyed walk ok");
}

#[test]
fn one_inherited_getter_read_through_many_layouts_answers_as_the_getter() {
    let source = concat!(
        include_str!("data/shared-getter.js"),
        "\nsharedGetterResult"
    );
    assert_eq!(run(source), "shared getter ok");
    assert_eq!(run_under_stress(source), "shared getter ok");
    assert_eq!(run_while_deoptimizing(source), "shared getter ok");
}

#[test]
fn a_getter_one_layout_inherits_is_read_beside_a_name_others_lack_or_hold() {
    let source = concat!(
        include_str!("data/getter-among-fields.js"),
        "\ngetterAmongFieldsResult"
    );
    assert_eq!(run(source), "getter among fields ok");
    assert_eq!(run_under_stress(source), "getter among fields ok");
    assert_eq!(run_while_deoptimizing(source), "getter among fields ok");
}

#[test]
fn a_site_that_learned_a_getter_first_does_not_bet_on_it_against_every_other_receiver() {
    use rockjumper::host::Config;
    // A site that saw only a getter first, then reads off another receiver each time. Its body must
    // not guess the getter's layout.
    let source = r#"
        function Duplex() { this.w = true; }
        Object.defineProperty(Duplex.prototype, "writable", { get() { return this.w; } });
        function Request() { this.url = "/"; }
        function ended(stream) { return stream.writable ? 1 : 0; }
        function drive(count, every) {
            var n = 0;
            for (var i = 0; i < count; i++) n += ended(i % every ? req : sock);
            return n;
        }
        var sock = new Duplex(), req = new Request(), n = 0;
        for (var i = 0; i < 40; i++) n += ended(sock);
        n += drive(40000, 1e9);
        n += drive(40000, 8);
        n
    "#;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(source).expect("it runs"), "5041");
    let counters = engine.jit_counters();
    assert_eq!(
        counters.deopts, 0,
        "a bet on the getter's layout lost to the receiver without the name"
    );
    assert_eq!(
        counters.compiled, 3,
        "the reader once and the driver at each tier, the getter written into the reader"
    );
}

#[test]
fn the_prototype_of_an_object_of_known_layouts_follows_what_changes_under_it() {
    let source = concat!(
        include_str!("data/prototype-of-known.js"),
        "\nprototypeOfKnownResult"
    );
    assert_eq!(run(source), "prototype of known ok");
    assert_eq!(run_under_stress(source), "prototype of known ok");
    assert_eq!(run_while_deoptimizing(source), "prototype of known ok");
}

#[test]
fn a_parameter_nothing_writes_reads_as_its_call_passed_and_one_written_reads_as_written() {
    let source = concat!(
        include_str!("data/settled-parameters.js"),
        "\nsettledParametersResult + ' | ' + settledParametersWritten"
    );
    let expected = "800380000 | sloppyMapped 20000 40000, sloppyEval 20000 40000, \
        sloppyWith 20000 40000, withDefault 20000 40000, assigned 20000 40000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_prototype_change_after_the_instances_settled_keeps_each_record_to_its_size() {
    let source = concat!(
        include_str!("data/made-root-after-settling.js"),
        "\nmadeRootResult"
    );
    let expected = "bad 0 kept 6";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_key_deleted_from_objects_of_one_layout_again_and_again_leaves_them_as_one_rebuild_does() {
    let source = concat!(
        include_str!("data/delete-a-kept-key.js"),
        "\ndeleteAKeptKeyResult"
    );
    let expected = "600090000 | finish,close,data | 150033333.5 | object,end.close.data,number,\
        end.close.data,string,end.close.data | end,close,data,finish | 9 | 4 | b,c | 2 | 3 | 2 \
        |  | ";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_key_deleted_beside_accessors_keeps_each_getter_and_setter_in_its_place() {
    let source = concat!(
        include_str!("data/delete-beside-accessors.js"),
        "\ndeleteBesideAccessorsResult"
    );
    let expected = "31497000 | a,b,c,d | true/true true/true true/true true/true | t2007 | 12044 \
        | 152,154,158 | a,b,c,d";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_function_read_from_a_wrappers_scope_is_called_as_the_interpreter_calls_it() {
    let source = concat!(
        include_str!("data/peeked-callee.js"),
        "\npeekedCalleeResult"
    );
    let expected = "599990000 | 400080000 | TypeError | 0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_rest_handed_to_apply_calls_with_its_arguments_as_the_interpreter_does() {
    let source = concat!(
        include_str!("data/rest-handed-to-apply.js"),
        "\nrestHandedToApplyResult"
    );
    let expected = "604170000 | 59997 | TypeError: Function.prototype.apply was called on 42, \
        which is a number and not a function | TypeError: Function.prototype.apply was called on \
        #<Object>, which is an object and not a function | 200210000 | replaced 2 true6replaced 1 \
        true1004 | 216";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_callee_with_a_try_and_a_catch_written_out_catches_and_throws_as_the_interpreter_does() {
    let source = concat!(
        include_str!("data/inline-try-catch.js"),
        "\ninlineTryCatchResult"
    );
    let expected = "172322488 | again seventh 6,1006,2006,3006,4006,5006,6006,again seventh 7006,\
        8006,9006,thrown 9991,thrown 9992,thrown 9993,thrown 9994,thrown 9995,thrown 9996,\
        thrown 9997,thrown 9998,thrown 9999 | caught TypeError | caught TypeError | TypeError | \
        listener is not a function | true | true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_string_joined_with_a_value_of_no_known_kind_reads_as_the_interpreter_spells_it() {
    let source = concat!(
        include_str!("data/string-with-any.js"),
        "\nstringWithAnyResult"
    );
    assert_eq!(run(source), "string with any ok");
    assert_eq!(run_under_stress(source), "string with any ok");
    assert_eq!(run_while_deoptimizing(source), "string with any ok");
}

#[test]
fn a_string_joined_with_a_boolean_undefined_or_null_reads_as_the_interpreter_spells_it() {
    let source = concat!(
        include_str!("data/string-with-word.js"),
        "\nstringWithWordResult"
    );
    assert_eq!(run(source), "string with word ok");
    assert_eq!(run_under_stress(source), "string with word ok");
    assert_eq!(run_while_deoptimizing(source), "string with word ok");
}

#[test]
fn a_rest_parameter_made_in_place_holds_what_the_caller_passed() {
    let source = concat!(include_str!("data/rest-in-place.js"), "\nrestInPlaceResult");
    assert_eq!(run(source), "rest in place ok");
    assert_eq!(run_under_stress(source), "rest in place ok");
    assert_eq!(run_while_deoptimizing(source), "rest in place ok");
}

#[test]
fn a_dates_fields_read_where_the_engine_kept_them_answer_as_the_getters() {
    let source = concat!(include_str!("data/date-fields.js"), "\ndateFieldsResult");
    assert_eq!(run(source), "date fields ok");
    assert_eq!(run_under_stress(source), "date fields ok");
    assert_eq!(run_while_deoptimizing(source), "date fields ok");
}

#[test]
fn a_strings_case_changed_in_compiled_code_answers_as_the_methods() {
    let source = concat!(include_str!("data/change-case.js"), "\nchangeCaseResult");
    assert_eq!(run(source), "change case ok");
    assert_eq!(run_under_stress(source), "change case ok");
    assert_eq!(run_while_deoptimizing(source), "change case ok");
}

#[test]
fn apply_of_an_unseen_array_literal_is_the_call_with_its_elements() {
    let source = concat!(
        include_str!("data/apply-fresh-literal.js"),
        "\napplyFreshLiteralResult"
    );
    assert_eq!(run(source), "apply fresh literal ok");
    assert_eq!(run_under_stress(source), "apply fresh literal ok");
    assert_eq!(run_while_deoptimizing(source), "apply fresh literal ok");
}

#[test]
fn apply_of_a_literal_with_holes_hands_on_no_hole() {
    let source = concat!(
        include_str!("data/apply-holed-literal.js"),
        "\napplyHoledLiteralResult"
    );
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        "apply holed literal ok"
    );
    assert_eq!(run(source), "apply holed literal ok");
    assert_eq!(run_under_stress(source), "apply holed literal ok");
    assert_eq!(run_while_deoptimizing(source), "apply holed literal ok");
}

#[test]
fn a_plain_arrays_layout_is_an_arrays_alone() {
    let source = concat!(
        include_str!("data/array-layout-is-an-arrays.js"),
        "\narrayLayoutIsAnArraysResult"
    );
    assert_eq!(run(source), "array layout ok");
    assert_eq!(run_under_stress(source), "array layout ok");
    assert_eq!(run_while_deoptimizing(source), "array layout ok");
}

#[test]
fn a_length_of_a_field_of_arrays_rests_on_the_fields_type() {
    let source = concat!(
        include_str!("data/array-length-by-field.js"),
        "\narrayLengthByFieldResult"
    );
    assert_eq!(run(source), "array length by field ok");
    assert_eq!(run_under_stress(source), "array length by field ok");
    assert_eq!(run_while_deoptimizing(source), "array length by field ok");
}

#[test]
fn a_constant_globals_value_written_again_is_checked_and_another_value_ends_it() {
    let source = concat!(
        include_str!("data/global-constant-store.js"),
        "\nglobalConstantStoreResult"
    );
    assert_eq!(run(source), "global constant store ok");
    assert_eq!(run_under_stress(source), "global constant store ok");
    assert_eq!(run_while_deoptimizing(source), "global constant store ok");
}

#[test]
fn an_ordering_that_lost_its_number_bet_to_undefined_converts_oddballs() {
    let source = concat!(
        include_str!("data/ordering-oddballs.js"),
        "\norderingOddballsResult"
    );
    assert_eq!(run(source), "ordering oddballs ok");
    assert_eq!(run_under_stress(source), "ordering oddballs ok");
    assert_eq!(run_while_deoptimizing(source), "ordering oddballs ok");
}

#[test]
fn integer_local_stores_preserve_negative_zero_after_control_flow() {
    let source = concat!(
        include_str!("data/integer-local-zero.js"),
        "\nintegerLocalZeroResult"
    );
    assert_eq!(run(source), "integer local zero ok");
    assert_eq!(run_under_stress(source), "integer local zero ok");
    assert_eq!(run_while_deoptimizing(source), "integer local zero ok");
}

#[test]
fn reads_through_a_value_leave_a_loop_only_with_their_checks() {
    let source = concat!(
        include_str!("data/arm-read-hoist.js"),
        "\narmReadHoistResult"
    );
    assert_eq!(run(source), "arm read hoist ok");
    assert_eq!(run_under_stress(source), "arm read hoist ok");
    assert_eq!(run_while_deoptimizing(source), "arm read hoist ok");
}

#[test]
fn number_tests_and_round_answer_as_the_natives_do_in_compiled_code() {
    let source = r#"
        function tests(x) { return [isNaN(x), isFinite(x), Number.isNaN(x), Number.isFinite(x)].join(); }
        function round(x) { return Math.round(x); }
        function reference(x) {
            var n = +x;
            var number = typeof x === "number";
            return [n !== n, n === n && n !== 1 / 0 && n !== -1 / 0, number && x !== x, number && x === x && x !== 1 / 0 && x !== -1 / 0].join();
        }
        for (var i = 0; i < 4000; i++) { tests(i % 7 - 3.5); round(i % 9 - 4.5); }
        var values = [NaN, 1 / 0, -1 / 0, -0, 0.5, -0.5, 2.5, -2.5, 0.49999999999999994, 4503599627370497, "12", "x", null, void 0, true, { valueOf() { return 3.5; } }];
        var wrong = values.filter(function (x) { return tests(x) !== reference(x); });
        // Of a value the graph knows to be a number, where the converting three are written out
        // too.
        function numeric(x) { var n = x * 2; return [isNaN(n), isFinite(n), Number.isNaN(n), Number.isFinite(n)].join(); }
        for (var i = 0; i < 4000; i++) numeric(i % 7 - 3.5);
        wrong = wrong.concat([NaN, 1 / 0, -1 / 0, -0, 0.5, 2 ** 53, -2.5, 1e308].filter(function (x) { return numeric(x) !== reference(x * 2); }));
        var rounded = [round(-0.5), round(0.5), round(2.5), round(-2.5), round(0.49999999999999994), round(4503599627370497), round(-0.4), round(NaN), round("2.5")];
        var expected = [-0, 1, 3, -2, 0, 4503599627370497, -0, NaN, 3];
        var off = rounded.filter(function (x, at) { var y = expected[at]; return !(x === y && 1 / x === 1 / y || x !== x && y !== y); });
        function same(x, y) { return Object.is(x, y); }
        for (var i = 0; i < 4000; i++) same(i & 3, 2);
        var pairs = [[NaN, NaN], [0, -0], [-0, -0], [0, 0], [1, 1.0], [1, 2], ["ab", "a" + "b"], ["a", "b"], [null, void 0], [1n, 1n], [{}, {}], [same, same], [0.1 + 0.2, 0.3], [2 ** 53, 2 ** 53 + 1]];
        var sameOff = pairs.filter(function (p) { var x = p[0], y = p[1]; return same(x, y) !== (x === y ? x !== 0 || 1 / x === 1 / y : x !== x && y !== y); });
        wrong = wrong.concat(sameOff.map(function (p) { return "is(" + String(p[0]) + "," + String(p[1]) + ")"; }));
        var threw = 0;
        try { tests(1n); } catch (error) { threw = error instanceof TypeError ? 1 : 2; }
        wrong.length === 0 && off.length === 0 && threw === 1 ? "number tests ok" : "wrong " + wrong.map(String) + " off " + off + " threw " + threw
    "#;
    assert_eq!(run(source), "number tests ok");
    assert_eq!(run_under_stress(source), "number tests ok");
    assert_eq!(run_while_deoptimizing(source), "number tests ok");
}

#[test]
fn a_compare_of_a_double_with_nought_answers_as_the_interpreter_does() {
    let source = "
function signs(x) { return '' + +(x < 0) + +(0 < x) + +(x <= 0) + +(0 <= x) + +(x == 0) + +(x > 0) + +(0 > x) + +(x >= 0) + +(0 >= x); }
for (let i = 0; i < 300; i++) signs(i * 0.25 - 37.5);
[-1.5, -0, 0, 0.5, NaN, Infinity, -Infinity].map(signs).join(' ')
";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0, "the test never made a compiled call");
    assert_eq!(
        interpreted.trim_matches('\''),
        "101000101 001110011 001110011 010101010 000000000 010101010 101000101"
    );
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_register_is_not_taken_from_a_phi_that_begins_there() {
    let source = concat!(include_str!("data/phi-eviction.js"), "\nphiEvictionResult");
    assert_eq!(run(source), "phi eviction ok");
    assert_eq!(run_under_stress(source), "phi eviction ok");
    assert_eq!(run_while_deoptimizing(source), "phi eviction ok");
}

#[test]
fn a_scope_write_behind_an_overflowing_sum_is_not_dead() {
    let source = concat!(
        include_str!("data/scope-store-overflow.js"),
        "\nscopeStoreResult"
    );
    assert_eq!(run(source), "scope store overflow ok");
    assert_eq!(run_under_stress(source), "scope store overflow ok");
    assert_eq!(run_while_deoptimizing(source), "scope store overflow ok");
}

#[test]
fn short_string_concatenation_preserves_units_and_coercion_effects() {
    let source = concat!(include_str!("data/short-concat.js"), "\nshortConcatResult");
    assert_eq!(run(source), "short concat ok");
    assert_eq!(run_under_stress(source), "short concat ok");
    assert_eq!(run_while_deoptimizing(source), "short concat ok");
}

#[test]
fn locale_compare_roots_converted_strings_through_collator_construction() {
    let source = r"
var values = ['a', 't', 'u', 'undefined', 'UNDEFINED', 'nicht definiert', 'xyz', '未定义'];
for (var value of values) {
    var a = value.localeCompare(), b = value.localeCompare(undefined), c = value.localeCompare('undefined');
    if (a !== b || b !== c) throw Error('converted comparison string');
}
var events = '';
var left = {toString: function () { events += 'L'; return ['a','b','c'].join(''); }};
var right = {toString: function () { events += 'R'; return ['a','b','c'].join(''); }};
var options = {get usage() {
    events += 'O';
    for (var i = 0; i < 30; i++) String(i).repeat(20);
    return 'sort';
}};
if (String.prototype.localeCompare.call(left, right, undefined, options) !== 0 || events !== 'LRO')
    throw Error('comparison conversion order');
'locale comparison roots ok'
";
    assert_eq!(run(source), "locale comparison roots ok");
    assert_eq!(run_under_stress(source), "locale comparison roots ok");
}

#[test]
fn code_point_reads_preserve_unicode_coercions_and_callee_identity() {
    let source = concat!(include_str!("data/code-point.js"), "\ncodePointResult");
    assert_eq!(run(source), "code points ok");
    assert_eq!(run_under_stress(source), "code points ok");
    assert_eq!(run_while_deoptimizing(source), "code points ok");
}

#[test]
fn arrow_new_target_survives_native_callbacks_and_compiled_callers() {
    let source = r"
function Maker() { this.target = () => new.target; }
var object = new Maker();
function read() { return object.target(); }
for (var warm = 0; warm < 640; warm++) {
    if (read() !== Maker || [1].map(object.target)[0] !== Maker)
        throw Error('callback new.target');
}
'arrow new.target ok'
";
    assert_eq!(run(source), "arrow new.target ok");
    assert_eq!(run_under_stress(source), "arrow new.target ok");
    assert_eq!(run_while_deoptimizing(source), "arrow new.target ok");
}

#[test]
fn derived_arrows_keep_the_this_binding_across_super_and_hot_loops() {
    let source = r"
class Base {}
class Derived extends Base {
    constructor() {
        var read = () => this;
        var loop = () => {
            for (var i = 0; i < 4000; i++) {
                if (this !== globalThis.expectedThis) throw Error('loop this');
            }
            return this;
        };
        for (var warm = 0; warm < 500; warm++) {
            var caught = false;
            try { read(); } catch (e) { caught = e instanceof ReferenceError; }
            if (!caught) throw Error('this before super');
        }
        super();
        this.read = read;
        this.loop = loop;
    }
}
var object = new Derived();
globalThis.expectedThis = object;
function callRead() { return object.read(); }
for (var warm = 0; warm < 640; warm++) {
    if (object.read() !== object || callRead() !== object) throw Error('this after super');
}
if (object.loop() !== object) throw Error('loop return');
'derived arrow this ok'
";
    assert_eq!(run(source), "derived arrow this ok");
    assert_eq!(run_under_stress(source), "derived arrow this ok");
    assert_eq!(run_while_deoptimizing(source), "derived arrow this ok");
}

#[test]
fn dynamic_name_reads_observe_eval_shadowing_getters_and_with_receivers() {
    let source = r"
function check(value) { if (!value) throw Error('dynamic name read'); }
function factory(initial) {
    var binding = initial;
    function lexicalCall() { 'use strict'; return this; }
    eval('');
    return {
        read: function () { return binding; },
        call: function () { return lexicalCall(); },
        change: function (text) { return eval(text); }
    };
}
var first = factory(7), second = factory(11), events = '';
globalThis.dynamicField = 19;
globalThis.dynamicMethod = function () { 'use strict'; return this; };
function globalRead() { eval(''); return dynamicField; }
function globalCall() { eval(''); return dynamicMethod(); }
function pending() { eval(''); return (events += 'L', 2) + dynamicField; }
for (var warm = 0; warm < 500; warm++) {
    check(first.read() === 7 && second.read() === 11);
    check(first.call() === undefined && globalCall() === undefined);
    check(globalRead() === 19 && pending() === 21);
}
first.change('binding = {stamp: 29}');
check(first.read().stamp === 29 && second.read() === 11);
function extras(action) {
    function read() { return dynamicField; }
    eval(action);
    return read();
}
for (var warm = 0; warm < 500; warm++) check(extras('') === 19);
check(extras('var dynamicField = 31') === 31 && globalRead() === 19);
check(extras('var dynamicField = 31; delete dynamicField') === 19);
events = '';
Object.defineProperty(globalThis, 'dynamicField', {configurable: true, get: function () {
    events += 'G'; return 37;
}});
check(pending() === 39 && events === 'LG');
delete globalThis.dynamicField;
var inherited = Object.create(Object.getPrototypeOf(globalThis));
inherited.dynamicField = 41;
Object.setPrototypeOf(globalThis, inherited);
check(globalRead() === 41);
delete inherited.dynamicField;
var missing = false;
try { globalRead(); } catch (e) { missing = e instanceof ReferenceError; }
check(missing);
globalThis.dynamicField = 43;
check(globalRead() === 43);
function uninitialized(early) {
    eval('');
    function read() { return held; }
    if (early) return read;
    let held = 47;
    return read;
}
var initialized = uninitialized(false);
for (var warm = 0; warm < 500; warm++) check(initialized() === 47);
var dead = uninitialized(true), caught = false;
try { dead(); } catch (e) { caught = e instanceof ReferenceError; }
check(caught);
var outer = 53, box = {outer: 59, method: function () { return this; }};
function withReader(object) { with (object) { return function () { return outer; }; } }
function withCaller(object) { with (object) { return function () { return method(); }; } }
var fromWith = withReader(box), callWith = withCaller(box);
for (var warm = 0; warm < 500; warm++) check(fromWith() === 59 && callWith() === box);
var unscopables = 0;
Object.defineProperty(box, Symbol.unscopables, {get: function () { unscopables++; return {outer: true}; }});
check(fromWith() === 53 && unscopables === 1);
var has = 0, gets = 0;
var proxy = new Proxy({outer: 61}, {
    has: function (target, key) { if (key === 'outer') has++; return key in target; },
    get: function (target, key) { if (key === 'outer') gets++; return target[key]; }
});
var proxyRead = withReader(proxy);
has = 0; gets = 0;
check(proxyRead() === 61 && gets === 1);
var coldHas = has;
for (var warm = 0; warm < 500; warm++) proxyRead();
has = 0; gets = 0;
check(proxyRead() === 61 && has === coldHas && gets === 1);
var closures = [];
for (let captured = 0; captured < 3; captured++) { eval(''); closures.push(function () { return captured; }); }
for (var warm = 0; warm < 500; warm++) check(closures[0]() === 0 && closures[1]() === 1 && closures[2]() === 2);
'dynamic names ok'
";
    assert_eq!(run(source), "dynamic names ok");
    assert_eq!(run_under_stress(source), "dynamic names ok");
    assert_eq!(run_while_deoptimizing(source), "dynamic names ok");
}

#[test]
fn twins_written_out_answer_as_their_natives() {
    let source = concat!(include_str!("data/twins.js"), "\ntwinsResult");
    assert_eq!(run(source), "twins ok");
    assert_eq!(run_under_stress(source), "twins ok");
    assert_eq!(run_while_deoptimizing(source), "twins ok");
}

#[test]
fn a_sort_written_out_answers_as_the_native() {
    let source = concat!(include_str!("data/twin-sort.js"), "\ntwinSortResult");
    let expected = "139731 | 12345 | 7 | 0123:undefined:false | 312 | 123 | 312 | threw 2 312 | 12344 | abc | 0123439 | 9.75,9.5,9.25;0 | 1302 | TypeError: The comparison function must be either a function or undefined: 7 | abc1,10,9 | true | get,stop";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_sort_by_a_function_held_as_a_constant_is_written_out_too() {
    use rockjumper::host::Config;
    let source = r"
        const byNumber = (p, q) => p - q;
        const rows = [];
        for (let r = 0; r < 64; r++) {
            const row = [];
            for (let j = 0; j < 16; j++) row.push((r * 31 + j * 17) & 255);
            rows.push(row);
        }
        function sorted(k) {
            const a = rows[k & 63].slice().sort(byNumber);
            return a[0] + a[7] * 16 + a[15] * 256;
        }
        function turn(n) {
            let x = 0;
            for (let i = 0; i < n; i++) x = (x + sorted(i)) & 0xffffff;
            return x;
        }
        turn(20000)
    ";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let warm = engine.eval_to_string(source).expect("it runs");
    let before = engine.jit_counters().entered;
    let answer = engine.eval_to_string("turn(2000)").expect("it runs");
    let entered = engine.jit_counters().entered - before;
    let mut plain = Engine::new();
    plain.set_compiling(false);
    assert_eq!(warm, plain.eval_to_string(source).expect("it runs"));
    assert_eq!(answer, plain.eval_to_string("turn(2000)").expect("it runs"));
    // The native calls the comparator from the engine, fifty times a sort.
    assert!(
        entered < 100,
        "the comparator is written out into the sort: {entered} entries from the engine"
    );
}

#[test]
fn a_sort_of_a_packed_array_written_out_loses_no_kind_bet() {
    use rockjumper::host::Config;
    let source = r#"
        function rank(card) { return card.charCodeAt(0); }
        function best(hand) { hand.sort((a, b) => rank(b) - rank(a)); return hand[0]; }
        const deck = ["a", "k", "c", "z", "e", "q", "g", "m", "b", "x"];
        function deal(rounds) {
            let out = "";
            for (let i = 0; i < rounds; i++) {
                const hand = [];
                for (let j = 0; j < 5; j++) hand.push(deck[(i * 7 + j * 3) % 10]);
                out += best(hand) === "z" ? "" : best(hand);
            }
            return out.length + out.slice(0, 6);
        }
        deal(10);
        deal(40000)
    "#;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let answer = engine.eval_to_string(source).expect("it runs");
    assert_eq!(answer.trim_matches(['"', '\'']), "20000mqqxxm");
    assert_eq!(
        engine.jit_counters().deopts,
        0,
        "the twin's list was bet to be the receiver's kind"
    );
}

#[test]
fn a_loop_handed_back_after_its_turns_reads_names_from_the_frames_scope() {
    // The loop is entered compiled while a turn's scope is open, and given back to the frame after
    // the last turn closed it, so the global read next goes from the function's scope.
    let source = r#"
        const g = "global";
        function f() {
            for (let i = 0; i < 3; i++) {
                for (const v of new Float32Array(4096)) {}
                function h() { return i; }
            }
            new Array();
            return g;
        }
        f()
    "#;
    let mut engine = Engine::with_config(rockjumper::host::Config {
        compile_in_line: true,
        ..rockjumper::host::Config::default()
    });
    let answer = engine.eval_to_string(source).expect("it runs");
    assert_eq!(answer.trim_matches(['"', '\'']), "global");
}

#[test]
fn group_by_called_from_compiled_code_steps_on_a_word_of_its_own() {
    // Compiled code calls the built-in straight, with nothing on the interpreter's stack.
    let source = r"
        let sizes = 0;
        async function f() {
            for await (const v of new Float64Array(1024)) {
                sizes += Map.groupBy(new Int16Array(2), Array).size;
            }
            return sizes;
        }
        f();
    ";
    let mut engine = Engine::with_config(rockjumper::host::Config {
        compile_in_line: true,
        ..rockjumper::host::Config::default()
    });
    engine.eval(source).expect("it runs");
    engine.run_jobs();
    let sizes = engine.eval_to_string("sizes").expect("it runs");
    // Two groups a call, `Array(value, index)` a fresh array each time.
    assert_eq!(sizes.trim_matches(['"', '\'']), "2048");
}

#[test]
fn table_steps_in_place_answer_as_the_engine() {
    let source = concat!(include_str!("data/table-steps.js"), "\ntableStepsResult");
    let expected = "a=1;b=2;c=3;d=4;e=5;f=6; abcdef 21 10 10 a2b2c2d2e2f2 ab[\"c\",3]false a1undefinedb2undefinedc3undefinedd4undefinede5undefinedf6undefined 21 a1b2c3d4e5f6 abcdef|4 abcdefg1g2g3g4g5g6g7g8g9g10g11g12g13g14g15g16g17g18g19g20 abz . xy 10";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_nan_stored_into_a_run_of_numbers_is_never_its_hole() {
    let source = r#"
        var buffer = new ArrayBuffer(8), view = new DataView(buffer);
        view.setUint32(0, 1, true); view.setUint32(4, 0x7FF80000, true);
        var bits = new Float64Array(buffer);
        var run = [1.5, 2.5, 3.5];
        function put(into, from, at) { into[at] = from[0] * 1; }
        for (var k = 0; k < 3000; k++) put(run, bits, 1);
        Array.prototype[1] = "inherited";
        var seen = [typeof run[1], run[1] !== run[1], 1 in run, run.length].join();
        delete Array.prototype[1];
        seen
    "#;
    let expected = "number,true,true,3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_hole_in_a_run_of_numbers_leaves_from_the_unboxing() {
    let source = r"
function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i] * 1.5; return s; }
var a = new Array(64); for (var i = 0; i < 64; i++) a[i] = i + 0.5;
var r = 0; for (var k = 0; k < 3000; k++) r = sum(a);
var ints = new Array(64); for (var i = 0; i < 64; i++) ints[i] = i;
var whole = 0; for (var k = 0; k < 3000; k++) whole = sum(ints);
var b = new Array(64); for (var i = 0; i < 64; i++) if (i !== 40) b[i] = i + 0.25;
var holey = sum(b);
Array.prototype[40] = 2;
var inherited = sum(b);
delete Array.prototype[40];
[r, whole, holey, inherited, sum(b), sum([1, 2.5, 3])].join(',')
";
    let expected = "3072,3024,NaN,2990.625,NaN,9.75";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_hole_read_into_arithmetic_is_nan_and_undefined_where_the_body_leaves() {
    let source = r#"
function total(a, b, n) { var t = 0; for (var i = 0; i < n; i++) t += a[i] + b[i]; return t; }
var a = new Array(64); for (var i = 0; i < 63; i++) a[i] = i + 0.5;
var b = []; for (var i = 0; i < 63; i++) b.push(1); b.push("x");
var ones = b.slice(); ones[63] = 1;
var r = 0; for (var k = 0; k < 3000; k++) r = total(a, b, 63);
var nan = total(a, ones, 64);
var joined = total(a, b, 64);
Array.prototype[63] = 2;
var inherited = total(a, ones, 64);
delete Array.prototype[63];
[r, nan, joined, inherited, total(a, ones, 64)].join(',')
"#;
    let expected = "2047.5,NaN,2047.5undefinedx,2050.5,NaN";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_class_without_a_constructor_runs_its_parents_body_for_itself_where_it_is_not_written_out() {
    // Parent bodies too long to write out, so `new` of a class without a constructor calls them.
    let long = (0..80).fold(String::new(), |mut held, k| {
        use std::fmt::Write as _;
        writeln!(held, "    x = (x * 31 + b + {k}) % 1009;").expect("a string takes text");
        held
    });
    let source = format!(
        r#"
class Base {{
  constructor(a, b) {{
    let x = a;
{long}    this.v = x;
    this.target = new.target;
  }}
}}
class Mid extends Base {{}}
class Leaf extends Mid {{ get kind() {{ return "leaf"; }} }}
class Answering {{
  constructor(a, b) {{
    let x = a;
{long}    if (a < 0) return {{ replaced: a, x }};
    this.a = a;
    this.x = x;
  }}
}}
class Child extends Answering {{}}
function make(i) {{ return new Leaf(i, 7); }}
function other(i) {{ return new Child(i % 5 - 1, 3); }}
let sum = 0, ok = true;
for (let i = 0; i < 3000; i++) {{
  const o = make(i);
  sum += o.v;
  ok = ok && o.target === Leaf && Object.getPrototypeOf(o) === Leaf.prototype && o.kind === "leaf" && o instanceof Mid;
  const c = other(i);
  if (c.replaced !== undefined) sum += 1000 + c.x; else ok = ok && c instanceof Child && c.a === i % 5 - 1 && Object.getPrototypeOf(c) === Child.prototype;
}}
[sum, ok].join(" ")
"#
    );
    let expected = "2036535 true";
    assert_eq!(run(&source), expected);
    assert_eq!(run_under_stress(&source), expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn instanceof_sites_of_one_body_answer_for_their_own_constructors_before_and_after_a_change() {
    // Several sites of one constructor and of others, records of every pair in the engine's table.
    let source = r#"
class A {} class B extends A {} class C {} class D extends C {}
function E() {} E.prototype = Object.create(A.prototype);
const things = [new A(), new B(), new C(), new D(), new E(), {}, null, 1, "s"];
function sites(x) {
  return (x instanceof A ? 1 : 0) + (x instanceof B ? 2 : 0) + (x instanceof C ? 4 : 0) + (x instanceof A ? 8 : 0)
    + (x instanceof D ? 16 : 0) + (x instanceof E ? 32 : 0) + (x instanceof C ? 64 : 0) + (x instanceof B ? 128 : 0);
}
let sum = 0;
for (let i = 0; i < 3000; i++) sum += sites(things[i % things.length]);
const each = things.map(sites).join(",");
Object.setPrototypeOf(D.prototype, A.prototype);
const moved = sites(new D());
[sum, each, moved].join(" ")
"#;
    let expected = "113769 9,139,68,84,41,0,0,0,0 25";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_bound_function_is_named_for_its_target_however_many_targets_are_bound_in_turn() {
    // More targets than the engine keeps names for, bound in turn, collections in between.
    let source = r#"
const fns = [];
for (let k = 0; k < 100; k++) fns.push(new Function("return function f" + k + "(a, b) { return a + b + " + k + "; }")());
fns.push(function () {}); fns.push(() => 1);
const anon = (() => function () {})();
fns.push(anon);
function bindAll(round) {
  let bad = 0, sum = 0;
  for (let k = 0; k < fns.length; k++) {
    const g = fns[k].bind(null, round);
    if (g.name !== "bound " + fns[k].name) bad++;
    sum += g.length;
  }
  return bad * 100000 + sum;
}
let out = 0;
for (let r = 0; r < 300; r++) out += bindAll(r);
const twice = fns[3].bind(null).bind(null).name;
[out, twice].join(" ")
"#;
    let expected = "30000 bound bound f3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_callback_passed_in_is_callable_as_a_function_a_proxy_over_one_or_a_class_and_nothing_else() {
    // The array methods written out check their callback with `%IsCallable`, of a callback the
    // body did not make.
    let source = r#"
function each(list, cb) { let n = 0; list.forEach(function (x) { n += cb(x); }); return n; }
function viaTwin(list, cb) { let n = 0; list.forEach(cb); return n; }
const values = [1, 2, 3];
class K { static m(x) { return x; } }
const bound = function (x) { return x * 2; }.bind(null);
const proxied = new Proxy(function (x) { return x * 3; }, {});
const revoked = Proxy.revocable(function () {}, {}); revoked.revoke();
let total = 0;
for (let i = 0; i < 3000; i++) { total += each(values, bound); values.forEach(proxied); values.map(K.m); viaTwin(values, bound); }
const errors = [];
// An empty list calls nothing, so only the check throws, in the compiled `viaTwin`.
for (const cb of [undefined, null, 1, "f", {}, new Proxy({}, {})]) {
  try { viaTwin([], cb); errors.push("ran"); } catch (e) { errors.push(e instanceof TypeError ? "T" : "?"); }
}
try { viaTwin([], revoked.proxy); errors.push("ran"); } catch (e) { errors.push(e instanceof TypeError ? "T" : "?"); }
let classCalled;
try { values.forEach(class C {}); classCalled = "ran"; } catch (e) { classCalled = e instanceof TypeError ? "T" : "?"; }
[total, errors.join(""), classCalled].join(" ")
"#;
    let expected = "36000 TTTTTTran T";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_proxy_made_in_compiled_code_traps_throws_and_leaves_for_another_constructor() {
    let source = r#"
const handler = { get(t, k) { return k === "seen" ? "trapped" : t[k]; } };
function make(C, t, h) { return new C(t, h); }
let sum = 0, text = "";
for (let i = 0; i < 3000; i++) { const p = make(Proxy, { a: i }, handler); sum += p.a; if (i === 2999) text = p.seen; }
function Other(t, h) { this.replaced = t + h; }
const replaced = make(Other, 5, 6).replaced;
const errors = [];
for (const [t, h] of [[1, handler], [{}, null], [{}, 2]]) {
  try { make(Proxy, t, h); errors.push("made"); } catch (e) { errors.push(e instanceof TypeError ? "TypeError" : String(e)); }
}
const fnProxy = make(Proxy, function () { return 7; }, {});
const callable = typeof fnProxy === "function" && fnProxy() === 7;
[sum, text, replaced, errors.join(","), callable].join(" ")
"#;
    let expected = "4498500 trapped 11 TypeError,TypeError,TypeError true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_collection_made_of_items_in_compiled_code_is_filled_as_the_constructor_fills_it() {
    // Arrays, a set, a string and a generator's items, entries, weak keys, the throws, and an
    // `add` of the program's, under collections at every allocation.
    let source = r#"
function set(items) { return new Set(items); }
function map(items) { return new Map(items); }
function weak(items) { return new WeakSet(items); }
const custom = { *[Symbol.iterator]() { for (let i = 0; i < 4; i++) yield { i }; } };
const objects = [{}, {}, {}];
let total = 0;
for (let i = 0; i < 3000; i++) {
  total += set([i, i + 1, i]).size + set(new Set([1, 2])).size + set("abca").size + set(custom).size;
  total += map([[i, 1], [i + 1, 2]]).get(i) + (weak(objects).has(objects[1]) ? 1 : 0);
}
const errors = [];
for (const bad of [5, {}, Symbol.iterator]) {
  try { set(bad); errors.push("made"); } catch (e) { errors.push(e instanceof TypeError ? "T" : String(e)); }
}
try { map([1, 2]); errors.push("made"); } catch (e) { errors.push(e instanceof TypeError ? "T" : String(e)); }
try { weak([1]); errors.push("made"); } catch (e) { errors.push(e instanceof TypeError ? "T" : String(e)); }
const add = Set.prototype.add;
let seen = 0;
Set.prototype.add = function (v) { seen += v; return add.call(this, v); };
const own = set([1, 2, 3]).size;
Set.prototype.add = add;
[total, errors.join(""), own, seen].join(" ")
"#;
    let expected = "39000 TTTTT 3 6";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_collection_made_of_undefined_or_null_is_empty_and_of_anything_else_is_filled() {
    let source = r#"
function make(items) { return new Set(items); }
function makeMap(items) { return new Map(items); }
const origAdd = Set.prototype.add;
let total = 0;
for (let i = 0; i < 3000; i++) {
  const s = make(i % 3 === 0 ? undefined : i % 3 === 1 ? null : [i, i + 1, i]);
  total += s.size;
  total += makeMap(i % 2 ? undefined : [[i, 1]]).size;
}
let added = 0;
Set.prototype.add = function (v) { added++; return origAdd.call(this, v); };
const late = [make(undefined).size, make(null).size, make([1, 2, 2]).size, added].join(",");
Set.prototype.add = origAdd;
[total, late].join(" ")
"#;
    let expected = "3500 0,0,2,3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_missing_element_of_a_plain_object_is_undefined_only_while_no_prototype_has_one() {
    let source = r#"
function make(s) { var row = {}; for (var k = 0; k < 40; k += 1 + (s % 3)) row[k + (s % 5)] = s * 100 + k; return row; }
var rows = []; for (var s = 0; s < 16; s++) rows.push(make(s));
var proto = {}; proto[7] = "proto"; proto[45] = "far";
var others = []; for (var s = 0; s < 4; s++) { var o = Object.create(proto); o[0] = s; others.push(o); }
function read(row, key) { return row[key]; }
function scan(list, n) {
  var hits = 0, misses = 0, text = "";
  for (var i = 0; i < n; i++) {
    var v = read(list[i % list.length], (i * 7) % 50);
    if (v === undefined) misses++; else if (typeof v === "string") text += v[0]; else hits++;
  }
  return hits + "/" + misses + "/" + text;
}
var plain = ""; for (var k = 0; k < 3000; k++) plain = scan(rows, 50);
var mixed = scan(others, 50);
Object.prototype[45] = "inherited";
var inherited = scan(rows, 50);
delete Object.prototype[45];
[plain, mixed, inherited, scan(rows, 50)].join(" ")
"#;
    let expected = "36/14/ 1/47/pf 36/13/i 36/14/";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_product_of_a_hole_is_stored_as_a_nan_not_as_the_hole() {
    let source = r#"
function scale(into, a, n) { for (var i = 0; i < n; i++) into[i] = a[i] * 2; }
var a = new Array(64); for (var i = 0; i < 63; i++) a[i] = i + 0.5;
var into = new Array(64); for (var i = 0; i < 64; i++) into[i] = 0.25;
for (var k = 0; k < 3000; k++) scale(into, a, 63);
scale(into, a, 64);
Array.prototype[63] = "inherited";
var seen = [into[62], typeof into[63], into[63] !== into[63], 63 in into].join();
delete Array.prototype[63];
seen
"#;
    let expected = "125,number,true,true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_search_for_a_pattern_with_one_first_unit_finds_it_anywhere_in_the_scan() {
    let source = r#"
function find(s) { var m = s.match(/\{(b+)/); return m ? m.index : -1; }
var r = []; for (var k = 0; k < 3000; k++) r = [find("aaaa{b"), find("{b"), find("aaaaaaa"), find("\u0100\u0100{b"), find("{a{b"), find("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa{b"), find("{"), find("aaa{")];
r.join()
"#;
    let expected = "4,0,-1,2,2,56,-1,-1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn strings_compared_by_less_than_in_compiled_code_answer_as_the_language_does() {
    let source = r#"
function lt(a, b) { return a < b; } function le(a, b) { return a <= b; }
var rope = "abc".repeat(20) + "x".repeat(30);
var pairs = [["a","b"],["b","a"],["ab","abc"],["abc","ab"],["abc","abc"],["","a"],["a",""],["",""],["\xe9","z"],["z","\xe9"],["\u0100","a"],["a","\u0100"],[rope, rope + "a"],[rope + "b", rope + "a"],["apple","apricot"],["Zeta","alpha"]];
var out = [];
for (var k = 0; k < 3000; k++) { out = []; for (var p of pairs) out.push((lt(p[0], p[1]) ? 1 : 0) + "" + (le(p[0], p[1]) ? 1 : 0)); }
out.join(" ")
"#;
    let expected = "11 00 11 00 01 11 00 01 00 11 00 11 11 00 11 11";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_closure_made_and_called_in_place_answers_as_one_made() {
    let source = r#"
const make = (n) => () => n + 1;
function sum(k) { let s = 0; for (let i = 0; i < 100; i++) s += make(k === 7 && i === 50 ? "x" : i)(); return s; }
let r = 0; for (let k = 0; k < 3000; k++) r = sum(k & 3);
function keep() { const fs = []; for (let i = 0; i < 4; i++) fs.push(make(i)); return fs.map((f) => f()).join(""); }
function counter() { let c = 0; const inc = () => ++c; for (let i = 0; i < 10; i++) inc(); return c; }
let c = 0; for (let k = 0; k < 3000; k++) c = counter();
function late() { let t = 0; for (let i = 0; i < 100; i++) { let v = i; const get = () => v; v += 2; t += get(); } return t; }
let l = 0; for (let k = 0; k < 3000; k++) l = late();
[r, sum(7), keep(), c, l].join(",")
"#;
    let expected = "5050,1275x1525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899100,1234,10,5150";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_loop_written_four_times_a_turn_answers_as_one_written_once() {
    let source = r#"
function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }
function fib(n) { let a = 0, b = 1; for (let i = 0; i < n; i++) { const t = a + b; a = b; b = t; } return a; }
function last(a) { let i = 0, x = -1; while (i < a.length) { x = a[i] * 2; i++; } return x + i; }
function grid(n) { let s = 0; for (let i = 0; i < n; i++) for (let j = 0; j < i; j++) s += i ^ j; return s; }
function down(n) { let s = 0; do { s += n; n -= 3; } while (n > 0); return s; }
const ints = Array.from({ length: 1003 }, (_, i) => i);
let r = 0; for (let k = 0; k < 2000; k++) r = sum(ints) + fib(30) + last(ints) + grid(40) + down(100 + (k & 3));
const holey = ints.slice(); holey[502] = 0.5; holey[1001] = "x";
[r, sum(holey), fib(80), last([1, 2, 3]), grid(7), sum([]), last([]), down(-5), down(10)].join(",")
"#;
    let expected = "1359578,499998.5x1002,23416728348467684,9,84,0,-1,-5,22";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_string_wrapper_made_in_compiled_code_is_the_one_the_constructor_makes() {
    let source = r#"
function wrap(x) { return new String(x); }
function pad(x, n) { var r = new String(x); while (r.length < n) r = "0" + r; return r; }
function tail(x) { return new String(x) + "!"; }
function both(x) { var w = new String(x); return w + "/" + w.length + "/" + typeof w + "/" + (w instanceof String) + "/" + w[0]; }
class Mine extends String { get twice() { return this + this; } }
function sub(x) { return new Mine(x).twice; }
var n = 0, seen = [];
for (var k = 0; k < 4000; k++) n += wrap(k).length + pad(k & 7, 3).length + tail(k & 15).length + both(k & 3).length + sub(k & 1).length + wrap("s" + (k & 3)).length + wrap(k / 8).length;
seen.push(n, wrap(7) == "7", wrap(7) === "7", typeof wrap(1.5), wrap(-0) + "", wrap(1e21) + "", wrap(NaN) + "", pad(5, 4), pad("abc", 2), tail(12), both(42), sub("ab"));
seen.push(wrap(undefined) + "", wrap(null) + "", wrap(true) + "", wrap({ toString() { return "obj"; } }) + "", wrap([1, 2]) + "", Object.keys(wrap("ab")).join(), wrap("x").valueOf === String.prototype.valueOf);
try { wrap(Symbol("s")); seen.push("no throw"); } catch (error) { seen.push(error instanceof TypeError); }
var Kept = String; String = function (x) { this.other = x; }; seen.push(wrap(3).other, pad(1, 2) + ""); String = Kept;
seen.push(wrap(9) + "", pad(9, 2) + "");
seen.join(" | ")
"#;
    let expected = "143510 | true | false | object | 0 | 1e+21 | NaN | 0005 | abc | 12! | 42/2/object/true/4 | abab | undefined | null | true | obj | 1,2 | 0,1 | true | true | 3 | [object Object] | 9 | 09";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_number_read_as_a_double_is_the_double_it_is_whatever_it_is_boxed_as() {
    let source = r#"
function Body(x, v, m) { this.x = x; this.v = v; this.m = m; }
function step(b, dt) { b.x += dt * b.v; b.v -= b.x * b.m; return b.x * 0.5 + b.v; }
function half(o) { return o.x * 0.5; }
function sum(a) { var s = 0.5; for (var i = 0; i < a.length; i++) s += a[i] * 1.5; return s; }
var bodies = [new Body(0, 0, 1), new Body(1.5, -0.25, 0.5), new Body(3, 2, 2.5), new Body(-0.75, 4, 3)], r = 0, seen = [];
for (var k = 0; k < 4000; k++) r += step(bodies[k & 3], 0.01) + half(bodies[k & 3]) + sum([1, 2.5, k & 7]);
seen.push(r.toFixed(6), half({ x: NaN }), 1 / half({ x: -0 }), half({ x: Infinity }), half({ x: 7 }), half({ x: 2147483648 }), half({ x: -1.5e300 }), half({ x: 5e-324 }));
seen.push(half({ x: "7" }), half({ x: undefined }), half({ x: null }), half({ x: { valueOf() { return 9; } } }), half({ x: true }), sum([1, NaN, 3]), sum([-0, 0.5]), sum(["2", 4]));
var b = new Body(NaN, 1, 1); seen.push(step(b, 1), b.x); b = new Body(1, -0, 2); seen.push(1 / step(b, 0), step(new Body(5, 6, 7), 1));
seen.join(" | ")
"#;
    let expected = "43787.256785 | NaN | -Infinity | Infinity | 3.5 | 1073741824 | -7.5e+299 | 0 | 3.5 | NaN | 0 | 4.5 | 0.5 | NaN | 1.25 | 9.5 | NaN | NaN | -0.6666666666666666 | -65.5";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_literal_made_with_its_elements_answers_as_one_appended_to() {
    let source = r#"
function pair(a, o) { return [a * 2, o.x, a + 1]; }
function objects(o, s) { return [o, s + "!", null]; }
function numbers(a, b) { return [a * 0.5, b / 4, a + b]; }
function nested(a, o) { return [[a, a + 1], [o.x], a]; }
function made(a, o) { return new Array(a, o.x, a - 1); }
function grown(a, b) { var v = [a | 0, b | 0]; v.push(a + b); v[3] = 9; return v; }
function five(a, o) { return [a, a + 1, a + 2, o.x, a * 2]; }
function seven(a, o, p) { return [a * 0.5, a * 1.5, a * 2.5, o.x, a * 3.5, a * 4.5, p.x]; }
function ints(a, o) { return [a | 0, (a + 1) | 0, (a + 2) | 0, o.x | 0, 5]; }
function halves(a, o) { return [a * 0.5, a * 1.5, a * 2.5, o.x * 2, a * 4.5]; }
function texts(s, o) { return [s + "!", s + "?", s + ".", o.x + "", "end"]; }
// Sixty-four elements are appended together, the sixty-fifth is worked out after them.
var long = new Function("a", "o", "return [" + new Array(64).fill("a | 0").join(", ") + ", o.x | 0, 7];");
function thrower(a, o) { return [a, a, a, o.missing.x, a]; }
var r = 0, seen = [];
for (var k = 0; k < 4000; k++) r += pair(k, { x: k & 7 })[1] + objects({ k: k }, "s").length + numbers(k, 3)[2] + nested(k, { x: 1 })[1][0] + made(k, { x: 2 })[1] + grown(k, 2).length + five(k, { x: 1 })[4] + seven(k, { x: 0.5 }, { x: 1 }).length + ints(k, { x: 3 })[3] + halves(k, { x: 0.25 })[3] + texts("t", { x: k }).length + long(k & 3, { x: 1 }).length;
var late = long(3, { y: 0, x: 9.5 });
seen.push(late.length, late[0] + late[63], late[64], late[65]);
seen.push(r, pair(3, { y: 1, x: "late" }).join(), pair(0.5, { x: 2.5 }).join(), JSON.stringify(objects({ a: 1 }, 7)), numbers("3", 8).join(), JSON.stringify(nested(1, { z: 0, x: [5] })));
seen.push(made(2, { q: 1, x: {} }).length, grown(2.7, "5").join(), JSON.stringify(pair(1, { get x() { return [1]; } })));
seen.push(five(1, { y: 0, x: "late" }).join(), five(1.5, { x: 2 }).join(), seven(2, { y: 0, x: "s" }, { x: 3 }).join(), seven(2, { x: 1 }, { y: 0, x: {} }).length, JSON.stringify(five(1, { get x() { return [1]; } })));
seen.push(ints(1, { y: 0, x: 7.9 }).join(), ints(2, { x: "8" }).join(), halves(2, { y: 0, x: 4 }).join(), halves(2, { x: "3" }).join(), texts("a", { y: 0, x: [1, 2] }).join(), JSON.stringify(ints(3, { get x() { return {}; } })));
try { thrower(1, {}); } catch (error) { seen.push(error instanceof TypeError); }
seen.join(" | ")
"#;
    let expected = r#"66 | 6 | 9 | 7 | 24386000 | 6,late,4 | 1,2.5,1.5 | [{"a":1},"7!",null] | 1.5,2,38 | [[1,2],[[5]],1] | 3 | 2,5,2.75,9 | [2,[1],2] | 1,2,3,late,2 | 1.5,2.5,3.5,2,3 | 1,3,5,s,7,9,3 | 7 | [1,2,3,[1],2] | 1,2,3,7,5 | 2,3,4,8,5 | 1,3,5,8,9 | 1,3,5,6,9 | a!,a?,a.,1,2,end | [3,4,5,0,5] | true"#;
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_vector_of_doubles_read_and_let_go_answers_as_one_that_was_made() {
    let source = r#"
function scale(v, s) { return [v[0] * s, v[1] * s, v[2] * s]; }
function dot(a, b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
function used(a, b, o) { var t = scale(a, 0.5); var d = dot(t, b); return d + o.x + t.length + t[2]; }
function kept(a, o) { var t = scale(a, 0.25); var n = o.x; return [t, n + t[0]]; }
function whole(a) { var t = scale(a, 2); return t[0] + t[1] + t[2]; }
var a = [1.5, 2.5, 3.5], b = [4, 0.5, 6], ints = [2, 4, 6], r = 0, seen = [];
for (var k = 0; k < 4000; k++) r += used(a, b, { x: k & 3 }) + kept(a, { x: 1 })[1] + whole(a) + whole(ints);
seen.push(r, used(a, b, { y: 1, x: 2 }), used(a, b, { x: "s" }), kept(a, { y: 0, x: 5 }).join("/"), whole([1, "2", 3]), whole(ints), used(ints, ints, { x: 0.5 }));
seen.push(JSON.stringify(kept(ints, { x: 1 })), JSON.stringify(scale([0.1, NaN, -0], 1)), whole([1e308, 1e308, 1]));
seen.join(" | ")
"#;
    let expected = "243000 | 20.875 | 14.125s31.75 | 0.375,0.625,0.875/5.375 | 12 | 24 | 34.5 | [[0.5,1,1.5],1.5] | [0.1,null,0] | Infinity";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_string_joined_with_an_array_asks_whatever_the_array_inherits() {
    let source = r#"
function wrap(a) { return "[" + a + "],"; }
function tail(a) { return a + "!"; }
var plain = [0.5, 2, "x"], holey = [1, , 3], nested = [[1, 2], [3]], named = [7, 8], own = [1, 2], empty = [], seen = [], n = 0;
named.label = "n";
class Sub extends Array {}
var sub = Sub.from([4, 5]);
for (var k = 0; k < 4000; k++) n += wrap(plain).length + tail(plain).length + wrap(holey).length + wrap(nested).length + wrap(named).length + wrap(sub).length + wrap(empty).length + wrap("s").length + wrap(k).length;
seen.push(n, wrap(plain), tail(plain), wrap(holey), wrap(nested), wrap(named), wrap(sub), wrap(empty), wrap([null, undefined, true]), wrap([1e21, -0, NaN]));
own.toString = function () { return "own"; };
seen.push(wrap(own));
var join = Array.prototype.join;
Array.prototype.join = function () { return "joined"; };
seen.push(wrap(plain), tail(plain));
Array.prototype.join = join;
seen.push(wrap(plain));
Array.prototype.toString = function () { return "T" + this.length; };
seen.push(wrap(plain), tail(sub));
Array.prototype.valueOf = function () { return 42; };
seen.push(wrap(plain), tail(plain));
Array.prototype[Symbol.toPrimitive] = function (hint) { return hint; };
seen.push(wrap(plain), tail(plain));
join.call(seen, " | ")
"#;
    let expected = "234890 | [0.5,2,x], | 0.5,2,x! | [1,,3], | [1,2,3], | [7,8], | [4,5], | [], | [,,true], | [1e+21,0,NaN], | [own], | [joined], | joined! | [0.5,2,x], | [T3], | T2! | [42], | 42! | [default], | default!";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn an_array_filled_by_index_from_empty_answers_as_one_appended_to() {
    let source = r#"
function four(a, b) { var v = new Array(); v[0] = a * 0.5; v[1] = b + a; v[2] = a - b; v[3] = 1; return v; }
function five(a) { var v = []; v[0] = a; v[1] = a + 1; v[2] = a + 2; v[3] = a + 3; v[4] = a + 4; return v; }
function mixed(a, s) { var v = new Array(); v[0] = a * 0.25; v[1] = s; v[2] = a; return v; }
function gap(a, at) { var v = []; v[0] = a; v[at] = a + 1; v[2] = a + 2; return v; }
function looped(m, u) { var v = new Array(); for (var i = 0; i < 4; i++) v[i] = m[i] * u[0] + m[i] * u[1]; return v; }
var hits = 0, last = 0, seen = [], m = [1.5, 2, -3, 4.25], u = [2, 0.5], r = 0;
for (var k = 0; k < 4000; k++) r += four(k, 3)[2] + five(k)[4] + mixed(k, "s").length + gap(k, 1)[2] + looped(m, u)[3];
seen.push(r, four(3, 4).join(), five(7).join(), mixed(2, "x").join(), gap(1, 1).join(), gap(1, 3).length, gap(1, 3)[1], looped(m, u).join());
Object.defineProperty(Array.prototype, 1, { set(x) { hits += 1; last = x; }, get() { return "p"; }, configurable: true });
seen.push(four(3, 4).join(), five(7).join(), gap(1, 1).join(), looped(m, u).join(), hits, last);
delete Array.prototype[1];
seen.push(four(1, 2).join(), hits);
seen.join(" | ")
"#;
    let expected = "24060500 | 1.5,7,-1,1 | 7,8,9,10,11 | 0.5,x,2 | 1,2,3 | 4 |  | 3.75,5,-7.5,10.625 | 1.5,p,-1,1 | 7,p,9,10,11 | 1,p,3 | 3.75,p,-7.5,10.625 | 4 | 5 | 0.5,3,-1,1 | 4";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_write_into_a_made_array_is_seen_through_every_name_it_has() {
    let source = r#"
var g;
function handed(a) { var m = [[], []]; g = m; var r = g[0], n = r.length, x = a[0]; m[0][0] = 1; m[0][1] = x; return r.length - n; }
function twice(o, p) { var v = []; o.f = v; var w = p.f, n = w.length; v[0] = 1; return w.length - n; }
function joined(c, other) { var v = []; var w = c ? v : other; var n = w.length; v[0] = 1; return w.length - n; }
function foreign(a, o) { var m = [a]; var t = m[0], n = a.length; t[n] = 1; var d = a.length - n; o.m = m; return d; }
function same(i, j, x) { var m = [[1, 2], [3]]; var r = m[i], n = r.length, t = m[j]; t[t.length] = x; return r.length - n; }
function turns(n, o, p) { var v = [], seen = 0; for (var i = 0; i < n; i++) { var w = p.v; if (w) { var l = w.length; v[v.length] = i; seen += w.length - l; } else { v[v.length] = i; } o.v = v; } return seen; }
function carried(n) { var last = [0], s = 0; for (var i = 0; i < n; i++) { var v = []; var l = last.length; v[0] = i; v[1] = l; s += last.length + v.length; last = v; } return s; }
function rows(a, b) { var m = [[], []]; for (var i = 0; i < 2; i++) for (var j = 0; j < 3; j++) m[i][j] = a[i][j] * b[j][i] + a[i].length + b.length; return m[0][0] + m[0][2] + m[1][1] + m[1][2]; }
var a = [[1, 2, 3], [4, 5, 6]], b = [[1, 2], [3, 4], [5, 6]], sums = [0, 0, 0, 0, 0, 0, 0, 0, 0];
// One object and one array under two names no compile can tell are one, `k & 1` and `k % 2`.
var objects = [{}, {}], loops = [{ v: null }, { v: null }];
for (var k = 0; k < 4000; k++) {
  var x = k & 1, y = k % 2, arrays = [[1], [2]];
  var out = [handed([k]), twice(objects[x], objects[y]), joined(x, [5]), foreign(arrays[x], objects[y]), same(x, y, k), same(x, 1 - y, k), turns(6, loops[x], loops[y]), carried(5), rows(a, b)];
  for (var at = 0; at < 9; at++) sums[at] += out[at];
}
sums.join(" ")
"#;
    let expected = "8000 4000 2000 4000 4000 0 20000 76000 384000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn arrays_made_with_their_sites_room_and_kind_answer_as_any_other() {
    let source = r#"
function rows(a, b) { var m = [[], [], []]; for (var i = 0; i < 3; i++) for (var j = 0; j < 4; j++) m[i][j] = a[i] * b[j] + i; return m; }
function vect(a, n) { var v = new Array(); for (var i = 0; i < n; i++) v[i] = a[i % 3] / 2; return v; }
function list(n, x) { var l = []; for (var i = 0; i < n; i++) l.push(i & 1 ? x : i); return l; }
var a = [1.5, 2, -3], b = [4, 0.25, 6, 7], r = 0;
for (var k = 0; k < 3000; k++) { var m = rows(a, b); r += m[2][3] + vect(a, 4)[3] + vect(a, k & 7).length + list(k % 20, k).length; }
[r, rows(a, b).join(";"), vect(a, 20).join(), vect(a, 0).length, list(18, "s").join(""), list(3, {}).length, JSON.stringify(list(2, 1.5)), new Array().length].join("|")
"#;
    let expected = "-15750|6,0.375,9,10.5;9,1.5,13,15;-10,1.25,-16,-19|0.75,1,-1.5,0.75,1,-1.5,0.75,1,-1.5,0.75,1,-1.5,0.75,1,-1.5,0.75,1,-1.5,0.75,1|0|0s2s4s6s8s10s12s14s16s|3|[0,1.5]|0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_loop_counted_up_to_a_double_answers_as_one_written_once() {
    let source = r#"
function line(n) { let x = 0.5, i = 0; for (; i < n; i++) x += 1.25; return x + i; }
function upto(n) { let s = 0; for (let i = 0; i <= n; i++) s += i; return s; }
let r = 0; for (let k = 0; k < 4000; k++) r += line(Math.round(160.4 + (k & 7) / 4)) + upto(9.5);
[r, line(10.5), line(NaN), line(3), line(-0), line(0.25), line(1001), upto(-0.5), upto(2), upto(NaN)].join(",")
"#;
    let expected = "1633250,25.25,0.5,7.25,0.5,2.75,2252.75,0,3,0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn hypot_of_two_numbers_answers_as_the_built_in() {
    let source = r"
function h(x, y) { return Math.hypot(x, y); }
const legs = [[3, 4], [0, 0], [-0, -0], [1e200, 1e200], [1e-200, 3e-200], [Infinity, NaN], [NaN, -Infinity], [NaN, 1], [-5, 12],
  [0.1, 0.2], [2 ** 1023, 2 ** 1023], [5e-324, 0], [1, 1e-17], [123456789, 987654321], [-0.5, 0.25]];
let seen = '';
for (let k = 0; k < 3000; k++) {
  let row = [];
  for (const [x, y] of legs) row.push(h(x, y));
  if (k === 0 || k === 2999) seen += row.map((v) => Object.is(v, -0) ? '-0' : String(v)).join(',') + ';';
}
const one = { valueOf() { return 6; } };
seen + h(one, 8) + ',' + Math.hypot(3, 4, 12) + ',' + Math.hypot() + ',' + Math.hypot(-3)
";
    let row = "5,0,0,1.414213562373095e+200,3.1622776601683794e-200,Infinity,Infinity,NaN,13,0.223606797749979,\
               1.2711610061536464e+308,5e-324,1,995340462.62581,0.5590169943749475;";
    let expected = format!("{row}{row}10,13,0,3");
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_global_getter_read_by_name_is_called_where_the_line_found_it() {
    let source = r"
let n = 0;
Object.defineProperty(globalThis, 'own', { get() { return ++n; }, configurable: true });
Object.defineProperty(Object.prototype, 'inherited', { get() { return this === globalThis ? 7 : 0; }, configurable: true });
function f() { let s = 0; for (let i = 0; i < 1000; i++) s += own + inherited; return s; }
let r = 0; for (let k = 0; k < 300; k++) r = f();
Object.defineProperty(globalThis, 'own', { get() { return 1000; }, configurable: true });
const after = f();
Object.defineProperty(globalThis, 'own', { value: 5, writable: true, configurable: true });
const data = f();
delete Object.prototype.inherited; globalThis.inherited = 1;
const last = f();
Object.defineProperty(Object.prototype, 'late', { get() { return 3; }, configurable: true });
function g() { let s = 0; for (let i = 0; i < 1000; i++) s += late; return s; }
let q = 0; for (let k = 0; k < 300; k++) q = g();
Object.defineProperty(globalThis, 'late', { get() { return 4; }, configurable: true });
[r, after, data, last, q, g()].join()
";
    let expected = "299507500,1007000,12000,6000,3000,4000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_global_getter_is_written_out_where_it_is_read() {
    // An own getter of the global object read by name and inlined, with a hand-back from inside it,
    // a throw, `this`, a swapped getter, a new global layout and a getter turned into data.
    let source = r"
let turn = 0, calls = 0;
Object.defineProperty(globalThis, 'counted', { get() { calls++; return turn < 2000 ? 1 : 1.5; }, configurable: true });
Object.defineProperty(globalThis, 'mine', { get() { return this === globalThis; }, configurable: true });
Object.defineProperty(globalThis, 'thrower', { get() { if (turn === 2500) throw new RangeError('at ' + turn); return 2; }, configurable: true });
Object.defineProperty(globalThis, 'maker', { get() { return () => turn; }, configurable: true });
function hot() { turn++; return counted + (mine ? 10 : 0) + thrower + maker(); }
let s = 0, caught = '';
for (let k = 0; k < 3000; k++) { try { s += hot(); } catch (e) { caught = e.message; } }
const kinds = typeof counted + typeof missingGlobal;
Object.defineProperty(globalThis, 'counted', { get() { return 100; }, configurable: true });
const swapped = hot();
globalThis.addedLater = 1;
const reshaped = hot();
Object.defineProperty(globalThis, 'mine', { value: false, writable: true, configurable: true });
const data = hot();
[s, calls, caught, kinds, swapped, reshaped, data].join()
";
    let expected = "4538487,3001,at 2500,numberundefined,3113,3114,3105";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_global_getters_method_is_read_halfway_through_its_instruction() {
    // `GetGlobalPropForCall` with the getter written out, given back from inside the getter and
    // from the method read after it.
    let source = format!(
        "{}\nglobalGetterMethodResult",
        include_str!("data/global-getter-method.js")
    );
    let expected = "60345,2147508647,Cannot read properties of undefined (reading 'now')";
    assert_eq!(run(&source), expected);
    assert_eq!(run_under_stress(&source), expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn locale_compare_in_place_answers_as_the_engine() {
    let source = concat!(
        include_str!("data/locale-compare-in-place.js"),
        "\nlocaleHash"
    );
    let expected = "2624 1001771597";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn generators_made_in_place_answer_as_the_engine() {
    let source = concat!(
        include_str!("data/generator-made.js"),
        "\ngeneratorMadeResult"
    );
    let expected = "1,2,2,4 1,,1 1,2,3 object a1,b2 70,69 2 true [object Generator] 1 200010000,0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn an_iterator_is_opened_as_its_chain_is_now() {
    let source = r"
const out = [];
function* gen() { yield 1; yield 2; }
async function* agen() { yield 1; yield 2; }
const sum = it => { let s = 0; for (const x of it) s += x; return s; };
// Twenty opens after each change, enough for the loop to be compiled again from what its lines now
// hold.
const often = make => { let last; for (let i = 0; i < 20; i++) last = sum(make()); return last; };
for (let i = 0; i < 300; i++) { sum(gen()); sum([1, 2]); sum(new Set([1, 2])); sum(new Map([[1, 2]]).keys()); }
out.push(often(gen), often(() => [1, 2]), often(() => new Set([1, 2])));
const GP = Object.getPrototypeOf(gen.prototype), next = GP.next;
GP.next = function () { const r = next.call(this); return r.done ? r : { value: r.value * 10, done: false }; };
out.push(often(gen));
GP.next = next;
out.push(often(() => { const g = gen(); g.next = () => ({ done: true }); return g; }));
const values = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 100; };
out.push(often(() => [1, 2]));
Array.prototype[Symbol.iterator] = values;
out.push(often(() => [1, 2]));
let asked = 0;
Object.defineProperty(gen.prototype, 'next', { get() { asked++; return next; }, configurable: true });
out.push(often(gen), asked);
delete gen.prototype.next;
out.push(often(gen));
const ofSet = Set.prototype[Symbol.iterator];
delete Set.prototype[Symbol.iterator];
try { often(() => new Set([1])); out.push('iterated'); } catch (e) { out.push(e.constructor.name); }
Set.prototype[Symbol.iterator] = ofSet;
out.push(often(() => new Set([1, 2])));
(async () => {
  const asum = async it => { let s = 0; for await (const x of it) s += x; return s; };
  const aoften = async make => { let last; for (let i = 0; i < 20; i++) last = await asum(make()); return last; };
  for (let i = 0; i < 300; i++) await asum(agen());
  out.push(await aoften(agen));
  const AGP = Object.getPrototypeOf(agen.prototype), anext = AGP.next;
  AGP.next = function () { return anext.call(this).then(r => r.done ? r : { value: r.value * 10, done: false }); };
  out.push(await aoften(agen));
  AGP.next = anext;
  out.push(await aoften(() => { const g = agen(); g.next = async () => ({ done: true }); return g; }));
  const AIP = Object.getPrototypeOf(AGP), own = AIP[Symbol.asyncIterator];
  AIP[Symbol.asyncIterator] = function () { return { next: async () => ({ done: true }) }; };
  out.push(await aoften(agen));
  delete AIP[Symbol.asyncIterator];
  try { await aoften(agen); out.push('iterated'); } catch (e) { out.push(e.constructor.name); }
  AIP[Symbol.asyncIterator] = own;
  out.push(await aoften(agen));
  let read = 0;
  Object.defineProperty(agen.prototype, Symbol.asyncIterator, { get() { read++; return own; }, configurable: true });
  out.push(await aoften(agen), read);
  delete agen.prototype[Symbol.asyncIterator];
  out.push(await aoften(agen), await aoften(() => [1, Promise.resolve(2)]), await aoften(gen));
  globalThis.answer = out.join(',');
})();
";
    let expected = "3,3,3,30,0,100,3,3,20,3,TypeError,3,3,30,0,0,TypeError,3,3,20,3,3,3";
    for after in [None, Some(7), Some(1)] {
        let mut engine = Engine::new();
        match after {
            Some(after) => engine.stress_jit(after),
            None => engine.set_compiling(false),
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(answer, expected, "compiled after {after:?} calls");
    }
}

#[test]
fn an_async_generators_first_ask_is_answered_as_the_engine_answers_it() {
    let source = r"
async function* empty() {}
async function* one(x) { yield x; }
async function* throws() { throw new RangeError('at start'); }
async function* awaits(p) { const v = await p; yield v + 1; }
async function* args() { yield arguments.length; }
async function* fin(log) { try { return 5; } finally { log.push('fin'); } }
async function* dflt(a = (() => { throw new TypeError('default'); })()) { yield a; }
async function* outer(n) { for await (const x of one(n)) yield x * 2; }
async function* never() { yield 1; }
class C { constructor(v) { this.v = v; } async *m() { yield this.v; } }
(async () => {
  let out;
  for (let i = 0; i < 400; i++) {
    out = [];
    const log = [];
    for await (const x of empty()) out.push('never');
    for await (const x of one(7)) out.push(x);
    try { for await (const x of throws()) out.push('never'); } catch (e) { out.push(e.constructor.name + ':' + e.message); }
    for await (const x of awaits(Promise.resolve(1))) out.push(x);
    for await (const x of awaits(2)) out.push(x);
    for await (const x of args(1, 2, 3)) out.push(x);
    for await (const x of fin(log)) out.push('never');
    out.push(log.join());
    try { for await (const x of dflt()) out.push('never'); } catch (e) { out.push(e.constructor.name); }
    for await (const x of new C(9).m()) out.push(x);
    for await (const x of outer(4)) out.push(x);
    never();
    // Asked by hand before anything else, the queue made with the generator takes three requests.
    const g = one(1), asked = [g.next(), g.next(), g.return(4)];
    out.push((await asked[0]).value, (await asked[1]).done, (await asked[2]).value);
    // Against other jobs, where an empty generator's end, a thrown start and a first value land.
    const order = [];
    const walked = (async () => { for await (const x of empty()) {} order.push('E'); })();
    const threw = (async () => { try { for await (const x of throws()) {} } catch { order.push('T'); } })();
    const first = (async () => { for await (const x of one(0)) { order.push('V'); break; } order.push('B'); })();
    let chain = Promise.resolve();
    for (const mark of 'abcdefgh') chain = chain.then(() => order.push(mark));
    await Promise.all([walked, threw, first, chain]);
    out.push(order.join(''));
  }
  globalThis.answer = out.join(',');
})().catch(e => { globalThis.answer = '!! ' + e; });
";
    let expected = "7,RangeError:at start,2,3,3,fin,TypeError,9,8,1,true,4,ETaVbcBdefgh";
    for (after, collect) in [
        (None, false),
        (Some(7), false),
        (Some(7), true),
        (Some(1), false),
        (Some(1), true),
    ] {
        let mut engine = Engine::new();
        match after {
            Some(after) => engine.stress_jit(after),
            None => engine.set_compiling(false),
        }
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after:?} calls, collecting {collect}"
        );
    }
}

#[test]
fn a_for_await_closes_what_it_leaves_and_reads_a_then_anyone_put_there() {
    let source = r"
async function* empty() {}
async function* two() { yield 1; yield 2; }
const counting = log => ({
  i: 0,
  [Symbol.asyncIterator]() { return this; },
  next() { return Promise.resolve(this.i++ < 2 ? { value: this.i, done: false } : { value: undefined, done: true }); },
  return() { log.push('return'); return Promise.resolve({}); },
});
(async () => {
  let out;
  for (let round = 0; round < 300; round++) {
    out = [];
    const log = [];
    // Run to its end, nothing is closed. Left early, by a break, a throw or a return, closed once.
    for await (const x of counting(log)) log.push(x);
    for await (const x of counting(log)) { log.push(x); break; }
    try { for await (const x of counting(log)) { throw new RangeError('left'); } } catch (e) { log.push(e.message); }
    log.push(await (async () => { for await (const x of counting(log)) return 'returned'; })());
    for await (const x of two()) log.push(x);
    for await (const x of two()) { log.push(x); break; }
    out.push(log.join(' '));
    // A `then` anyone can read off a result, the generator's last answer is adopted through it.
    if (round % 100 === 99) {
      const seen = [];
      Object.prototype.then = function (resolve) { delete Object.prototype.then; seen.push('then ' + JSON.stringify(this)); resolve(this); };
      for await (const x of empty()) seen.push('never');
      seen.push('after', 'then' in Object.prototype);
      let reads = 0;
      Object.defineProperty(Object.prototype, 'then', { get() { reads++; return undefined; }, configurable: true });
      for await (const x of empty()) seen.push('never');
      for await (const x of two()) seen.push(x);
      // Twenty more through a loop of its own, compiled again while the getter is there, every
      // result is still asked for its `then`.
      const drain = async from => { let count = 0; for await (const x of from) count++; return count; };
      let drained = 0;
      for (let k = 0; k < 20; k++) drained += await drain(k % 2 ? two() : empty());
      delete Object.prototype.then;
      seen.push(drained, reads);
      out.push(seen.join(' '));
    }
  }
  globalThis.answer = out.join(' | ');
})().catch(e => { globalThis.answer = '!! ' + e; });
";
    let expected = "1 2 1 return return left return returned 1 2 1 | then {\"done\":true} after false 1 2 20 44";
    for (after, collect) in [
        (None, false),
        (Some(7), false),
        (Some(7), true),
        (Some(1), false),
    ] {
        let mut engine = Engine::new();
        match after {
            Some(after) => engine.stress_jit(after),
            None => engine.set_compiling(false),
        }
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer.replace("\\\"", "\""),
            expected,
            "compiled after {after:?} calls, collecting {collect}"
        );
    }
}

#[test]
fn async_generators_made_in_place_answer_as_the_engine() {
    let source = r"
async function* ls(m) { for (const [k, v] of m) yield k + v; }
async function* args(a, b) { yield arguments.length; yield a; yield b; }
class Dir { constructor(m) { this.m = m; } async *ls() { for (const [k, v] of this.m) yield k + v; } async *walk() { for await (const x of this.ls()) yield x; } }
const d = new Dir(new Map([['a', 1], ['b', 2]]));
(async () => {
  let out;
  for (let i = 0; i < 3000; i++) {
    out = [];
    for await (const x of ls(d.m)) out.push(x);
    for await (const x of d.walk()) out.push(x);
    for await (const x of args(1, 2, 3)) out.push(x);
    const g = args(7);
    out.push(Object.getPrototypeOf(g) === args.prototype, Object.prototype.toString.call(g));
    try { (function* () {}).prototype.next.call(g); out.push('took'); } catch (e) { out.push(e.constructor.name); }
    const h = ls(d.m), [p, q, r] = [h.next(), h.next(), h.next()];
    out.push((await p).value, (await q).value, (await r).done);
    if (i === 2000) args.prototype = Object.assign(Object.create(Object.getPrototypeOf(args.prototype)), { mark: 1 });
    out.push(args().mark);
  }
  globalThis.answer = out.join(',');
})();
";
    let expected = "a1,b2,a1,b2,3,1,2,true,[object AsyncGenerator],TypeError,a1,b2,true,1";
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn async_functions_called_through_their_way_answer_as_the_engine() {
    let source = r"
var log = [];
async function add(a, b = 10) { const x = await a; return x + b; }
async function sloppyThis() { await 0; return this === globalThis; }
async function strictThis() { 'use strict'; await 0; return this === undefined; }
const holder = { k: 5, async m(x) { await null; return this.k + x; }, arrow() { return (async () => { await 1; return this.k; })(); } };
async function args() { await 0; return arguments.length + ':' + [...arguments].join('/'); }
async function early(n) { if (n < 0) throw new Error('neg'); if (n === 0) return 'zero'; await n; return 'n' + n; }
async function badDefault(x = (() => { throw new Error('param'); })()) { await x; return x; }
async function pending(p) { const v = await p; return v * 2; }
async function deep(n) { return n === 0 ? 0 : 1 + await deep(n - 1); }
async function chain(n) { let s = 0; for (let i = 0; i < n; i++) s += await add(i); return s; }
async function destr({ a, b: [c] }) { await 0; return a + c; }
async function kind() { await 0; return typeof this + (this === globalThis); }
async function many(a, b, c, d, e) { await 0; return [a, b, c, d, e].join('.'); }
function handler() { return Promise.resolve(3).then(async v => { await 0; return v + 1; }); }
(async () => {
  let t = 0, out = [];
  for (let r = 0; r < 3000; r++) {
    out = [];
    out.push(await add(1), await add(2, 3), await sloppyThis(), await strictThis(), await holder.m(1), await holder.arrow());
    out.push(await args(1, 2, 3), await args());
    for (const n of [-1, 0, 4]) { try { out.push(await early(n)); } catch (e) { out.push('E:' + e.message); } }
    const p = early(-1); out.push(p instanceof Promise); try { await p; } catch (e) { out.push('later:' + e.message); }
    try { const q = badDefault(); out.push(q instanceof Promise); await q; } catch (e) { out.push('D:' + e.message); }
    let resolveIt; const pend = new Promise(r => resolveIt = r); const w = pending(pend); resolveIt(21); out.push(await w);
    out.push(await deep(20), await chain(5), await destr({ a: 1, b: [2] }), await handler());
    out.push(await kind(), await kind.call(5), await kind.call(null), await kind.call('s'), await kind.call(holder), await many(1), await many(1, 2, 3, 4, 5, 6, 7));
    t += out.length;
  }
  log.push(out.join(','), t);
  const order = [];
  async function a1() { order.push('a1-start'); await undefined; order.push('a1-end'); }
  async function a2() { order.push('a2-start'); await Promise.resolve(); order.push('a2-end'); }
  for (let i = 0; i < 2000; i++) { order.length = 0; a1(); a2(); order.push('sync'); await null; await null; await null; }
  log.push(order.join(','));
})().then(() => { globalThis.answer = log.join(' | '); });
";
    let expected = "11,5,true,true,6,5,3:1/2/3,0:,E:neg,zero,n4,true,later:neg,true,D:param,42,20,60,3,4,objecttrue,objectfalse,objecttrue,objectfalse,objectfalse,1....,1.2.3.4.5 | 81000 | a1-start,a2-start,sync,a1-end,a2-end";
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn promise_then_and_resolve_made_in_place_answer_as_the_stubs() {
    let source = r"
var log = [];
function step(v) { return v + 1; }
function chain(p) { return p.then(step).then(step, e => 'E' + e).then(undefined, e => 'never').then(v => { log.length < 3 && log.push('v' + v); return v; }); }
function res(x) { return Promise.resolve(x); }
function thenOf(p, f) { return p.then(f); }
class Sub extends Promise {}
(async () => {
  let out = [];
  for (let r = 0; r < 3000; r++) {
    out = [];
    out.push(await chain(Promise.resolve(r % 3)));
    out.push(await chain(res(10)), (await res('s')).length, await res(undefined), typeof res(null).then);
    const rejected = Promise.reject(new Error('x')); out.push(await thenOf(rejected, () => 'ok').catch(e => 'caught:' + e.message));
    const sub = Sub.resolve(1); const t = thenOf(sub, v => v * 5); out.push(t instanceof Sub, await t);
    const thenable = { then(ok) { ok(42); } }; out.push(await res(thenable));
    try { thenOf({ then: 1 }, step); } catch (e) { out.push(e.constructor.name); }
    const order = []; const a = res(1); a.then(() => order.push('a1')); res(2).then(() => order.push('b')); a.then(() => order.push('a2'));
    await null; await null; out.push(order.join(''));
    let settle; const pend = new Promise(ok => settle = ok); const later = thenOf(pend, v => v + '!'); settle('late'); out.push(await later);
  }
  log.push(out.join(','));
  // The protector given up, `constructor` on Promise.prototype redefined, species read.
  let reads = 0;
  Object.defineProperty(Promise.prototype, 'constructor', { get() { reads++; return Promise; }, configurable: true });
  for (let r = 0; r < 200; r++) { await thenOf(res(r), step); }
  log.push('reads>0:' + (reads > 0));
  delete Promise.prototype.constructor; Promise.prototype.constructor = Promise;
  const hits = []; const saved = Promise.prototype.then;
  Promise.prototype.then = function (f, g) { hits.push(1); return saved.call(this, f, g); };
  for (let r = 0; r < 200; r++) { thenOf(res(r), step); }
  Promise.prototype.then = saved;
  log.push('patched:' + hits.length);
})().then(() => { globalThis.answer = log.join(' | '); }, e => { globalThis.answer = 'threw ' + e; });
";
    let expected = "v2 | v12 | v3 | 4,12,1,,function,caught:x,true,5,42,TypeError,a1ba2,late! | reads>0:true | patched:200";
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn map_and_set_lookups_in_place_answer_as_the_engine_does() {
    let source = concat!(
        include_str!("data/map-lookup-compiled.js"),
        "\nmapLookupResult"
    );
    let expected = "899:-0-0zero1-0-0-0-0-0-0v11-0-0-0-0-0-0-0-0-0-0-0-0-0v31-0-0-0-0-0-0v41-0-0-0-0-0-0|definednanfalsetruetruetruetruetrueyyynyyyyyyyyyyyyyyyynnNaN / 899:-0-0zero1-0-0-0-0-0-0v11-0-0-0-0-0-0-0-0-0-0-0-0-0v31-0-0-0-0-0-0v41-0-0-0-0-0-0|definednanfalsetruetruetruetruetrueyyynyyyyyyyyyyyyyyyynnNaN";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn adoptions_and_passing_links_taken_by_the_jobs_thunk_keep_the_order() {
    let source = include_str!("data/promise-adopt-thunk.js");
    let expected = "378:1994242062:cp6 ap!ap bp!bp cp!cp allp patched true";
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("promiseAdoptResult").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn loose_equality_of_symbols_is_identity_and_converts_an_object() {
    let source = r"
const A = Symbol('a'), B = Symbol('b');
function eq(x, y) { return x == y; }
function ne(x, y) { return x != y; }
let t = 0;
for (let i = 0; i < 20000; i++) { if (eq(i & 1 ? A : B, A)) t++; if (ne(A, i & 2 ? A : B)) t += 2; }
const out = [t];
const wrapped = { [Symbol.toPrimitive]() { out.push('toPrimitive'); return A; } };
out.push(eq(A, wrapped), eq(wrapped, A), eq(A, 'a'), eq(A, undefined), eq(null, undefined), eq(A, Object(A)), ne(B, wrapped));
for (let i = 0; i < 10000; i++) { if (eq(A, A)) t++; }
out.push(t);
out.join(',')
";
    let expected =
        "30000,toPrimitive,toPrimitive,toPrimitive,true,true,false,false,true,true,true,40000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_shift_made_in_place_answers_as_the_native() {
    let source = r"
function deal(deck) { return deck.shift(); }
const out = [];
let total = 0;
for (let r = 0; r < 20000; r++) {
  const deck = [];
  for (let i = 0; i < 52; i++) deck.push(i % 7 ? i : 'c' + i);
  let s = 0;
  while (deck.length > 40) { const c = deal(deck); s += typeof c === 'number' ? c : c.length; }
  total += s + deck.length + deck[0];
}
out.push(total);
out.push(deal([]), String(deal([1.5, 2.5, 3.5])), deal([{ a: 1 }]).a);
const holey = [, 1, 2]; out.push(deal(holey), holey.length, 0 in holey, JSON.stringify(holey));
const mid = [0, , 2]; out.push(deal(mid), mid.length, 0 in mid, 1 in mid);
const frozen = Object.freeze([1, 2]); try { deal(frozen); out.push('no throw'); } catch (e) { out.push(e.constructor.name); }
Array.prototype[1] = 'proto'; const p = [0, , 2]; out.push(deal(p), p[0], p.length); delete Array.prototype[1];
const like = { length: 2, 0: 'a', 1: 'b' }; out.push(Array.prototype.shift.call(like), like.length, like[0]);
const big = Array.from({ length: 1000 }, (_, i) => i); let b = 0; for (let i = 0; i < 500; i++) b += deal(big); out.push(b, big.length, big[0]);
out.join(',')
";
    let expected =
        "2300000,,1.5,1,,2,true,[1,2],0,2,false,true,TypeError,0,proto,2,a,1,b,124750,500,500";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn date_readers_and_string_of_a_number_answer_as_the_natives() {
    let source = r"
function parts(d) { return [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds(), d.getTime(), d.valueOf(), d.getUTCHours(), d.getUTCDate(), d.getYear(), d.getTimezoneOffset()].join(':'); }
function str(x) { return String(x); }
class MyDate extends Date { getHours() { return 'mine'; } }
const out = [];
let acc = 0;
const d = new Date(2020, 1, 29, 13, 45, 7, 89);
for (let i = 0; i < 3000; i++) {
  d.setTime(d.getTime() + 3600000 * 7 + 1234);
  acc = (acc + d.getHours() + d.getDate() * 3 + d.getMonth() + d.getFullYear() + d.getMinutes() + d.getSeconds()) % 1000003;
  acc = (acc + str(d.getHours()).length + str(i * 0.5).length + str('x').length) % 1000003;
}
out.push(acc, parts(d), parts(new Date(NaN)), parts(new Date(-1)), parts(new Date(8.64e15)));
out.push(parts(new MyDate(0)).split(':').length, new MyDate(5).getHours(), new MyDate(5).getTime());
try { parts({ __proto__: Date.prototype }); out.push('no throw'); } catch (e) { out.push(e.constructor.name); }
try { Date.prototype.getHours.call(Object.create(Date.prototype)); } catch (e) { out.push(e.constructor.name); }
out.push(str(-0), str(NaN), str(1e21), str(123456789012345680000), str(0.1 + 0.2), str(-1.5e-7));
out.join(' | ')
";
    let mut engine = Engine::new();
    engine.set_compiling(false);
    let expected = engine
        .eval_to_string(source)
        .expect("the source runs")
        .trim_matches(['"', '\''])
        .to_string();
    assert!(
        expected.contains("TypeError | TypeError"),
        "the interpreter's answer: {expected}"
    );
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn async_functions_that_never_await_settle_as_the_engine() {
    let source = r"
var log = [];
async function num(x) { return x * 2; }
async function undef() {}
async function bool(x) { return x > 1; }
async function str(x) { return 's' + x; }
async function obj(x) { return { v: x }; }
async function thenable(x) { return { then(ok) { log.length < 2 && log.push('then'); ok(x + 1); } }; }
async function thrower(x) { if (x > -1) throw new Error('E' + x); }
async function nested(x) { return num(x); }
(async () => {
  let out;
  for (let i = 0; i < 3000; i++) {
    out = [];
    const p = num(i); out.push(p instanceof Promise, Object.getPrototypeOf(p) === Promise.prototype);
    out.push(await num(3), await undef(), await bool(i % 3), await str(i % 2), (await obj(4)).v, await thenable(5), await nested(6));
    try { await thrower(1); } catch (e) { out.push(e.message); }
    const order = []; num(1).then(() => order.push('a')); Promise.resolve().then(() => order.push('b')); undef().then(() => order.push('c'));
    await null; await null; out.push(order.join(''));
  }
  log.push(out.join(','));
  let reads = 0;
  Object.defineProperty(Promise.prototype, 'constructor', { get() { reads++; return Promise; }, configurable: true });
  for (let i = 0; i < 300; i++) await num(i);
  log.push('reads>0:' + (reads > 0));
})().then(() => { globalThis.answer = log.join(' | '); }, e => { globalThis.answer = 'threw ' + e; });
";
    let expected = "then | then | true,true,6,,true,s1,4,6,12,E1,abc | reads>0:true";
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn sign_boolean_and_number_of_answer_as_the_natives() {
    let source = r#"
function sg(x) { return Math.sign(x); }
function b(x) { return Boolean(x); }
function n(x) { return Number(x); }
let s = 0;
const vals = [0, 1, -0, NaN, "", "a", null, undefined, {}, [], 2.5];
for (let i = -3000; i < 3000; i++) {
  for (const v of vals) s += b(v) ? 1 : 0;
  s += n(i) + n(i * 0.5) + sg(i) + sg(i * 0.5) + (Object.is(sg(-0), -0) ? 1 : 0);
}
[s, Object.is(n(-0), -0), b(0n), b(1n), n(7), String(n(NaN)), b(Symbol()), sg("3"), sg(null), String(sg(NaN))].join(',')
"#;
    let expected = "31498,true,false,true,7,NaN,true,1,0,NaN";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn locale_compare_compiled_answers_as_the_native() {
    let source = concat!(
        include_str!("data/locale-compare.js"),
        "\nlocaleComparesResult"
    );
    let expected = "0 152391 ,😀,a b,ab,apple,eclair,éclair,foo1,Foo1,foo10,foo2,resume,résumé,ss,ß,Zebra,zqqqqqqqqqqqqqqqqqqqq";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn starts_and_ends_with_answer_in_place_and_otherwise() {
    let source = concat!(include_str!("data/string-is-at.js"), "\nstringIsAtResult");
    assert_eq!(run(source), "is-at ok");
    assert_eq!(run_under_stress(source), "is-at ok");
    assert_eq!(run_while_deoptimizing(source), "is-at ok");
}

#[test]
fn string_pieces_and_joins_are_made_in_place_and_otherwise() {
    let source = concat!(include_str!("data/string-cells.js"), "\nstringCellsResult");
    assert_eq!(run(source), "cells ok");
    assert_eq!(run_under_stress(source), "cells ok");
    assert_eq!(run_while_deoptimizing(source), "cells ok");
}

#[test]
fn bigint_answers_without_a_long_division_agree_with_v8() {
    let source = concat!(include_str!("data/bigint-paths.js"), "\nbigintPathsResult");
    assert_eq!(run(source), "bigint ok");
    assert_eq!(run_under_stress(source), "bigint ok");
    assert_eq!(run_while_deoptimizing(source), "bigint ok");
}

#[test]
fn a_forwarded_apply_answers_as_the_object_and_apply_would() {
    let source = concat!(
        include_str!("data/apply-forward.js"),
        "\napplyForwardResult"
    );
    assert_eq!(run(source), "forward ok");
    assert_eq!(run_under_stress(source), "forward ok");
    assert_eq!(run_while_deoptimizing(source), "forward ok");
}

#[test]
fn a_list_applied_or_spread_is_the_calls_arguments_and_whatever_is_no_such_array_answers_as_before()
{
    let source = concat!(
        include_str!("data/apply-list-fast.js"),
        "\napplyListFastResult"
    );
    assert_eq!(run(source), "apply list ok");
    assert_eq!(run_under_stress(source), "apply list ok");
    assert_eq!(run_while_deoptimizing(source), "apply list ok");
}

#[test]
fn an_arrow_reads_its_function_s_bindings_as_captured_ones() {
    let source = concat!(
        include_str!("data/arrow-bindings.js"),
        "\narrowBindingsResult"
    );
    assert_eq!(run(source), "arrows ok");
    assert_eq!(run_under_stress(source), "arrows ok");
    assert_eq!(run_while_deoptimizing(source), "arrows ok");
}

#[test]
fn a_forwarded_rest_parameter_answers_as_the_array_would() {
    let source = concat!(include_str!("data/rest-forward.js"), "\nrestForwardResult");
    assert_eq!(run(source), "rest ok");
    assert_eq!(run_under_stress(source), "rest ok");
    assert_eq!(run_while_deoptimizing(source), "rest ok");
}

#[test]
fn accessors_called_in_the_chain_answer_as_nested_calls_would() {
    let source = concat!(
        include_str!("data/accessor-calls.js"),
        "\naccessorCallsResult"
    );
    let mut engine = Engine::new();
    let plain = match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    };
    assert_eq!(plain, "accessor calls ok");
    assert_eq!(run(source), "accessor calls ok");
    assert_eq!(run_under_stress(source), "accessor calls ok");
    assert_eq!(run_while_deoptimizing(source), "accessor calls ok");
}

#[test]
fn arguments_read_as_the_callers_words_answer_as_the_object_would() {
    let source = concat!(
        include_str!("data/arguments-reads.js"),
        "\nargumentsReadsResult"
    );
    assert_eq!(run(source), "reads ok");
    assert_eq!(run_under_stress(source), "reads ok");
    assert_eq!(run_while_deoptimizing(source), "reads ok");
}

#[test]
fn compiled_matches_and_literals_answer_as_the_methods_would() {
    let source = concat!(include_str!("data/regexp-calls.js"), "\nregexpCallsResult");
    assert_eq!(run(source), "regexp calls ok");
    assert_eq!(run_under_stress(source), "regexp calls ok");
    assert_eq!(run_while_deoptimizing(source), "regexp calls ok");
}

#[test]
fn a_compiled_object_rest_takes_what_the_interpreter_takes() {
    // Plain sources, a getter read once, symbols kept and non-enumerables left, a computed key
    // taken, a proxy's traps in order, a null source late and a getter that throws.
    let source = concat!(
        include_str!("data/object-rest-compiled.js"),
        "\nobjectRestCompiledResult"
    );
    let expected = "12527500 1|5|||9| 3000 get a;keys;desc b;get b TypeError b";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_compiled_object_spread_copies_as_the_interpreter_does() {
    let source = concat!(
        include_str!("data/object-spread.js"),
        "\nobjectSpreadResult"
    );
    assert_eq!(run(source), "spread ok");
    assert_eq!(run_under_stress(source), "spread ok");
    assert_eq!(run_while_deoptimizing(source), "spread ok");
}

#[test]
fn a_literal_given_a_prototype_is_compiled_and_seen_with_it() {
    let source = concat!(
        include_str!("data/proto-literal.js"),
        "\nprotoLiteralResult"
    );
    // node's answer.
    every_mode_compiles_to(source, "409143487 6 __proto__ true");
}

#[test]
fn a_private_brand_check_is_compiled_and_answers_as_the_interpreter() {
    let source = concat!(include_str!("data/private-in.js"), "\nprivateInResult");
    // node's answer.
    let expected = "108253654 0 \
        TypeError: Cannot use 'in' operator to search for '#x' in 1 / \
        TypeError: Cannot use 'in' operator to search for '#x' in null / \
        TypeError: Cannot use 'in' operator to search for '#x' in text / \
        TypeError: Cannot use 'in' operator to search for '#x' in true / \
        TypeError: Cannot use 'in' operator to search for '#x' in undefined";
    every_mode_compiles_to(source, expected);
}

#[test]
fn an_uncurried_method_is_called_as_itself() {
    let source = concat!(
        include_str!("data/uncurried-calls.js"),
        "\nuncurriedCallsResult"
    );
    // node's answer.
    every_mode_compiles_to(source, "8771753 6015");
}

#[test]
fn a_unit_searched_in_place_answers_as_the_call() {
    let source = concat!(include_str!("data/unit-search.js"), "\nunitSearchResult");
    // node's answer.
    every_mode_compiles_to(source, "290673266 -1,-1,-1,-1,-1,-1,40,-1,2,4,");
}

#[test]
fn a_class_made_in_compiled_code_is_made_as_the_interpreter_makes_it() {
    let source = concat!(
        include_str!("data/class-made-compiled.js"),
        "\nclassMadeCompiledResult"
    );
    // node's answer.
    every_mode_compiles_to(
        source,
        "1484400 A A Named D a,dyn constructor,m,g,dyn true TypeError key static function false",
    );
}

/// `source` answers `expected` compiled, deoptimized and under collector stress, none refused.
///
/// Deoptimizing refuses a body that defines a class, so there only the answer is checked.
fn every_mode_compiles_to(source: &str, expected: &str) {
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        let text = match engine.eval_to_string(source) {
            Ok(text) => text.trim_matches(['"', '\'']).to_string(),
            Err(error) => format!("!! {error}"),
        };
        assert_eq!(text, expected, "mode {mode}");
        if mode != 1 {
            assert_eq!(
                engine.jit_counters().refused,
                0,
                "mode {mode}: a body was refused"
            );
        }
    }
}

#[test]
fn an_invalid_generator_body_answers_its_call_and_its_resumes() {
    let source = concat!(
        include_str!("data/generator-invalid.js"),
        "\ngeneratorInvalidResult"
    );
    assert_eq!(run(source), "generators ok");
    assert_eq!(run_under_stress(source), "generators ok");
    assert_eq!(run_while_deoptimizing(source), "generators ok");
}

#[test]
fn constant_array_literals_are_made_in_place_as_the_interpreter_makes_them() {
    let source = concat!(
        include_str!("data/array-constants.js"),
        "\narrayConstantsResult"
    );
    assert_eq!(run(source), "array constants ok");
    assert_eq!(run_under_stress(source), "array constants ok");
    assert_eq!(run_while_deoptimizing(source), "array constants ok");
}

#[test]
fn async_generator_steps_answered_by_the_jobs_thunk_keep_their_order() {
    let source = include_str!("data/asyncgen-yields.js");
    let expected = "t0 | t1 | t2 | t3 | t4 | t5 | t6 | t7 | fin a | a0,a1,a2,a3,a4,a5, | total 9000 | p p0 | p p1 | then read | p adopted | p p3 | p p4 | fin p | fin q | q q0 q1 q2 R | fin r | r0!r1!r2!r3! | fin b | h h0 | fin h | caught boom | h after true | y pv | y 2";
    for mode in 0..4 {
        let mut engine = Engine::new();
        match mode {
            0 => engine.stress_jit(7),
            1 => engine.stress_jit(1),
            2 => {
                engine.stress_jit(7);
                engine.stress_gc(1);
            }
            _ => engine.set_compiling(false),
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine.eval_to_string("asyncgenYieldsResult").unwrap();
        assert_eq!(answer.trim_matches(['"', '\'']), expected, "mode {mode}");
    }
}

#[test]
fn an_async_generator_resumed_by_the_jobs_thunk_awaits_until_answered() {
    let source = include_str!("data/asyncgen-busy.js");
    let expected = "0,100,,,,/20,40,60,80,120,140,d,d,d,d,d,d,d,d,d,d | 0,100,,,,/20,40,60,80,120,140,160,d,d,d,d,d,d,d,d,d,d | 0,100,,,,/20,40,60,80,120,140,160,d,d,d,d,d,d,d,d,d,d,d | 0,100,,,,/20,40,60,80,120,140,160,180,d,d,d,d,d,d,d,d,d,d,d | 0,100,,,,/20,40,60,80,120,140,160,180,d,d,d,d,d,d,d,d,d,d,d,d";
    for mode in 0..4 {
        let mut engine = Engine::new();
        match mode {
            0 => engine.stress_jit(7),
            1 => engine.stress_jit(1),
            2 => {
                engine.stress_jit(7);
                engine.stress_gc(1);
            }
            _ => engine.set_compiling(false),
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine.eval_to_string("asyncgenBusyResult").unwrap();
        assert_eq!(answer.trim_matches(['"', '\'']), expected, "mode {mode}");
    }
}

#[test]
fn an_async_function_that_never_awaits_answers_its_promise_from_compiled_code() {
    let source = include_str!("data/async-plain.js");
    let mut answers = Vec::new();
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        answers.push(
            engine
                .eval_to_string("asyncPlainResult")
                .unwrap()
                .trim_matches(['"', '\''])
                .to_string(),
        );
    }
    assert_eq!(
        answers[0], "async plain 30304000",
        "compiled after seven calls"
    );
    assert_eq!(answers[1], answers[0], "compiled at the first call");
    assert_eq!(answers[2], answers[0], "under collections");
}

#[test]
fn a_then_written_in_place_queues_its_reaction_where_the_engine_would() {
    let source = include_str!("data/then-chains.js");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine
            .eval_to_string("thenChainsResult")
            .unwrap()
            .trim_matches(['"', '\''])
            .to_string();
        assert_eq!(answer, "then chains 24000 -1260231852", "mode {mode}");
    }
}

#[test]
fn a_resolve_of_a_thenless_object_fulfils_in_line_until_a_then_appears() {
    let source = include_str!("data/thenless-resolve.js");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine
            .eval_to_string("thenlessReport()")
            .unwrap()
            .trim_matches(['"', '\''])
            .to_string();
        assert_eq!(
            answer,
            "thenless 22000 -1370940680 proto then,plain again true,getter read 1 true,own then,swapped then,array 2,adopted 7,own adopted 9,swapped adopted 11",
            "mode {mode}"
        );
    }
}

#[test]
fn a_catch_written_in_place_reads_then_where_the_language_does() {
    let source = include_str!("data/catch-in-place.js");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine
            .eval_to_string("catchReport()")
            .unwrap()
            .trim_matches(['"', '\''])
            .to_string();
        assert_eq!(
            answer,
            "catch 1406926730 then called undefined function,then called function undefined,subclass true,fake then undefined,fake answers fake,caught 1,caught again 2,mine 3",
            "mode {mode}"
        );
    }
}

#[test]
fn a_compiled_catch_calls_a_then_replaced_after_promises_were_found_plain_again() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine
        .eval_to_string(
            r"
            var calls = 0, identity = (v) => v, catchCall = (p, f) => p.catch(f);
            for (var i = 0; i < 50; i++) catchCall(Promise.resolve(i), identity);
            var saved = Promise.prototype.then;
            Promise.prototype.then = function (f, g) { calls++; return saved.call(this, f, g); };
            for (var i = 0; i < 5; i++) catchCall(Promise.resolve(i), identity);
            Promise.prototype.then = saved;
            calls
            ",
        )
        .unwrap();
    assert_eq!(answer, "5");
}

#[test]
fn a_trace_thrown_in_an_async_generator_the_jobs_thunk_resumed_goes_on_to_its_askers() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine
        .eval(
            r"
            var trace = '';
            async function* inner() { await null; yield 1; await null; throw new Error('deep'); }
            async function* middle() { for await (const x of inner()) yield x; }
            async function outer() { for await (const x of middle()); }
            outer().catch((e) => { trace = e.stack.split('\n').slice(1, 4).map((l) => l.trim().split(' (')[0]).join(','); });
            ",
        )
        .unwrap();
    engine.run_jobs();
    assert_eq!(
        engine
            .eval_to_string("trace")
            .unwrap()
            .trim_matches(['"', '\'']),
        "at inner,at async middle,at async outer"
    );
}

#[test]
fn a_pending_promise_answered_by_a_handler_is_adopted_where_the_engine_would() {
    let source = include_str!("data/adopt-pending.js");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine
            .eval_to_string("adoptReport()")
            .unwrap()
            .trim_matches(['"', '\''])
            .to_string();
        assert_eq!(
            answer, "adopt -1425387588 rejected 7,a 5,b 5",
            "mode {mode}"
        );
    }
}

#[test]
fn a_first_spill_made_in_line_holds_what_the_engine_would() {
    let source = concat!(include_str!("data/first-spill.js"), "\nspillReport");
    let expected = r#"spill 900054445 5973000 {"a":100,"b":2,"c":3,"d":4,"e":200} x,y,z,f,g,h,open,closed,parent"#;
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_body_with_entries_at_two_loops_counts_what_the_interpreter_would() {
    let source = concat!(include_str!("data/two-loop-entries.js"), "\ntwoLoopsReport");
    let expected = "two loops 1102930534 446654 92848";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn an_own_iterator_stepped_by_compiled_code_answers_as_the_engine_would() {
    let source = include_str!("data/own-iterators.js");
    let expected = "sum 1176000 | done1 value1 done2 value2 done3 value3 done4 | throws Error | number TypeError | none TypeError | returns 300 | return at 6 | asked 300 | 307";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        let answer = engine
            .eval_to_string("ownIteratorsReport")
            .unwrap()
            .trim_matches(['"', '\''])
            .to_string();
        assert_eq!(answer, expected, "mode {mode}");
    }
}

#[test]
fn a_bitwise_operator_left_unchanged_by_its_constant_still_cuts_a_double_compared_after() {
    // Each function learns integers, then is given doubles. `x >> 0` and its kin are `ToInt32(x)`,
    // which a comparison of `x` itself answers differently for -1.5 or -4294967296.
    let source = "
function shr(c) { let x = c; for (let j = 0; j < 3; j++) { x -= (x | 0); } return (-1 <= (x >> 0)); }
function or(c) { let x = c; for (let j = 0; j < 3; j++) { x -= (x | 0); } return (-1 <= (x | 0)); }
function xor(c) { let x = c; for (let j = 0; j < 3; j++) { x -= (x | 0); } return ((x ^ 0) < 0); }
function shl(c) { let x = c; for (let j = 0; j < 3; j++) { x -= (x | 0); } return ((x << 0) === 0); }
function and(c) { let x = c; for (let j = 0; j < 3; j++) { x -= (x | 0); } return (-1 <= (x & -1)); }
function ushr(c) { let x = c - 1.5; return (x >>> 0) < 5; }
const kinds = [[1, 2, 3, -4, 7, 100, 0, 31], [1.5, -0, NaN, 2 ** 31, -(2 ** 31) - 1, 1e300, 0.1, -1.5]];
const out = [];
for (const values of kinds) {
  for (let k = 0; k < 400; k++) {
    const c = values[(k * 5) & 7];
    out.push(k + ':' + [shr(c), or(c), xor(c), shl(c), and(c), ushr(c)].join('') + ' ' + [values[k & 7], c].join('/'));
  }
}
let h = 0;
for (const line of out) for (let i = 0; i < line.length; i++) h = (Math.imul(h, 31) + line.charCodeAt(i)) | 0;
h + ' ' + out[400] + ' ' + out[404]";
    let (interpreted, _, _) = both_ways(source);
    let expected = interpreted.trim_matches(['"', '\'']).to_string();
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_bitwise_operator_cuts_a_sum_of_constants_that_overflows() {
    // The sum learned as integers is the double 4294967295, which `^ undefined` cuts to -1.
    let source = "
function f(a, b, c, arr, obj) {
  let y = 0, i = 0;
  y = (((i += (0x7fffffff - -0x80000000)) > obj.p) ? -1 : c);
  y = ((!(i && c) >>> (1e21 - obj.p)) * (i | -0));
  return (i ^= undefined);
}
function g(c) { const s = (0x7fffffff + 1) + c * 0; return (s | 0) + ',' + (s >> 0); }
const out = [];
for (const values of [[1, 2, 3, -4, 7, 100, 0, 31], [1.5, -0, NaN, 2 ** 31, -(2 ** 31) - 1, 1e300, 0.1, Infinity]]) {
  const obj = { p: 1, q: 2.5, r: 'r' };
  for (let k = 0; k < 400; k++) out.push(f(values[k & 7], 0, values[(k * 5) & 7], [], obj), g(k & 3));
}
[...new Set(out)].join()";
    let (interpreted, _, _) = both_ways(source);
    let expected = interpreted.trim_matches(['"', '\'']).to_string();
    assert_eq!(expected, "-1,-2147483648,-2147483648");
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_comparison_of_a_value_carried_as_a_double_is_not_settled_by_its_integer_bets() {
    // `x` learns integers at `x < -0x80000000`, which the ranges then answer false for any integer,
    // but it is carried as a double, past -2^31 by the fourth turn.
    let source = "
function f(a, b, c, arr, obj) {
  let x = 0, y = 0, i = 0;
  x = 0.5;
  for (let j = 0; j < 4; j++) {
    i = j;
    arr[+(0x7fffffff ? -0 : c) & 7] = (Math.imul((0.5 / '7'), (0x7fffffff | 0)) ? Math.floor(-0x80000000) : (('7' <= 2) | 0));
    arr[(-1 ? (x < -0x80000000) : (0.5 > '')) & 7] = (i ^= ((b | 0) ?? (0.5 ? null : x)));
    arr[(y -= arr[0x7fffffff & 7]) & 7] = Math.floor(((x *= -0x80000000) == ('7' + -0x80000000)));
  }
  return 1;
}
const states = [];
for (const values of [[1, 2, 3, -4, 7, 100, 0, 31], [1.5, -0, NaN, 2 ** 31, -(2 ** 31) - 1, 1e300, 0.1, Infinity]]) {
  const arr = [1, 2, 3, 4, 5, 6, 7, 8], obj = { p: 1, q: 2.5, r: 'r' };
  for (let k = 0; k < 400; k++) {
    try { f(values[k & 7], values[(k >> 3) & 7], values[(k * 5) & 7], arr, obj); } catch (e) {}
    states.push(arr.join());
  }
}
let h = 0;
for (const s of states) for (let i = 0; i < s.length; i++) h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0;
h + ' ' + states[16]";
    let (interpreted, _, _) = both_ways(source);
    let expected = interpreted.trim_matches(['"', '\'']).to_string();
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_call_inlined_for_several_bodies_keeps_them_so_a_new_body_never_takes_their_number() {
    // A body inlined behind a compare of the callee's body number, whose nodes all folded away, was
    // freed while the compiled site lived, and a function made later took its number.
    let source = concat!(
        include_str!("data/inline-dispatch-reuse.js"),
        "\ninlineDispatchReuseResult"
    );
    let (interpreted, _, _) = both_ways(source);
    let expected = interpreted.trim_matches(['"', '\'']).to_string();
    assert_eq!(expected.split('|').count(), 49);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run(source), expected);
    // The body goes at a collection between the site's compile and a later function's making.
    for every in [500, 20_000] {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine.stress_gc(every);
        let answer = engine.eval_to_string(source).expect("the source runs");
        assert_eq!(answer.trim_matches(['"', '\'']), expected, "every {every}");
    }
}

#[test]
fn a_negative_zero_product_keeps_its_sign_through_a_difference() {
    // `0 * -4` is `-0`, and `-0 - (-0 >> c)` is `-0` as well, so the product's zero test must stay
    // though its reader keeps only the low word of it.
    let source = "
function f(a, b, c) { let i = 0; i *= a; return (i -= (i >>= c)); }
function g(a) { let i = 0; i *= a; return (i * 5) - 0; }
const seen = new Set();
for (let k = 0; k < 4000; k++) {
  const a = [1, 2, 3, -4, 7, 100, 0, 31][k & 7], c = [1, 2, 3, -4, 7, 100, 0, 31][(k * 5) & 7];
  const r = f(a, 0, c), s = g(a);
  seen.add((Object.is(r, -0) ? '-0' : String(r)) + '/' + (Object.is(s, -0) ? '-0' : String(s)));
}
[...seen].sort().join()";
    let expected = "-0/-0,0/0";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn an_overflowing_sum_of_constants_joined_with_an_integer_is_truthy() {
    // `0 - -0x80000000` overflows to the double 2^31, whose low word is zero. Boxed as the double
    // into a phi typed an integer, the phi's truth was asked of the low word.
    let source = "
function f(a, b, c, arr, obj) {
  let i = 0;
  if ((((a && true) ? arr[undefined & 7] : (i -= -0x80000000)) || b)) { return 't'; }
  return 'f';
}
const seen = new Set();
for (const values of [[1, 2, 3, -4, 7, 100, 0, 31], [1.5, -0, NaN, 2 ** 31, -(2 ** 31) - 1, 1e300, 0.1, Infinity]]) {
  const arr = [1, 2, 3, 4, 5, 6, 7, 8], obj = { p: 1 };
  for (let k = 0; k < 2000; k++) seen.add(f(values[k & 7], values[(k >> 3) & 7], values[(k * 5) & 7], arr, obj));
}
[...seen].join()";
    let expected = "t";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn an_ordering_of_a_nan_bet_an_integer_answers_false() {
    // `-1 <= v` learned on integers is `!(v < -1)`, which `v` a NaN answers true once the comparison
    // is carried in doubles.
    let source = "
function f(a, b, c, arr, obj) {
  let x = 0, y = 0;
  x = Math.imul(typeof Math.abs((null + null)), -0x80000000);
  y = -1 <= ((x + 1) ? (undefined / true) : (2 ** y));
  return y;
}
function g(v) { const w = v ? (undefined / true) : 2 ** v; return [w >= -1, -1 <= w, w <= 1, 1 >= w].join(''); }
const seen = new Set();
for (const values of [[1, 2, 3, -4, 7, 100, 0, 31], [1.5, -0, NaN, 2 ** 31, -(2 ** 31) - 1, 1e300, 0.1, Infinity]]) {
  const arr = [1, 2, 3, 4, 5, 6, 7, 8], obj = { p: 1, q: 2.5, r: 'r' };
  for (let k = 0; k < 2000; k++) {
    seen.add(String(f(values[k & 7], values[(k >> 3) & 7], values[(k * 5) & 7], arr, obj)));
    seen.add(g(k & 3));
  }
}
[...seen].join()";
    let expected = "false,truetruetruetrue,falsefalsefalsefalse";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_counter_doubled_past_the_integers_is_compared_as_the_number_it_is() {
    // `i` is an integer for sure, `i * 2` is one only while its check holds, so `i * 2 > 0x7fffffff`
    // is no comparison the ranges may settle.
    let source = "
function above(start) { let hit = 0; for (let i = start | 0; i < (start | 0) + 8; i++) { if (i * 2 > 0x7fffffff) hit++; } return hit; }
function below(start) { let hit = 0; for (let i = start | 0; i < (start | 0) + 8; i++) { if (i * 3 < -0x80000000) hit++; } return hit; }
function summed(start) { let hit = 0; for (let i = start | 0; i < (start | 0) + 8; i++) { if (i + i > 0x7fffffff) hit++; } return hit; }
for (let k = 0; k < 2000; k++) { above(k & 1023); below(k & 1023); summed(k & 1023); }
[above(0), above(1 << 30), above((1 << 30) - 4), below(-(1 << 30)), summed((1 << 30) - 2)].join()";
    let expected = "0,8,4,8,6";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_comparison_past_the_integers_answers_where_the_sum_or_product_overflows() {
    // The ranges know a checked sum or product stays within thirty-two bits, as it leaves
    // otherwise, so the comparison folds. The arithmetic, read by nothing then, must still run.
    let source = "
function product(c) { return ((c | 0) * 2) > 0x7fffffff; }
function twice(c) { return (c * 2) > 0x7fffffff; }
function sum(c) { return (c + c) > 0x7fffffff; }
function below(c) { return (c * 3) < -0x80000000; }
function negated(c) { return -c > 0x7fffffff; }
const out = [];
for (let i = 0; i < 3000; i++) { const c = i & 1023; out.push(product(c), twice(c), sum(c), below(c), negated(c)); }
const big = 1 << 30;
[product(big), twice(big), sum(big), below(-big), product(0x7fffffff), negated(-0x80000000)].join()";
    let expected = "true,true,true,true,true,true";
    let (interpreted, _, _) = both_ways(source);
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn bitwise_operators_cut_doubles_where_they_stand() {
    let source = concat!(
        include_str!("data/bitwise-truncate.js"),
        "\nbitwiseTruncateResult"
    );
    let expected = "bitwise 1603045469 -1125110199";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

/// Runs a program and gives back its last expression, compiling bodies after seven calls.
fn run(source: &str) -> String {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn a_loop_at_an_evals_top_level_runs_in_compiled_code() {
    // An indirect eval's own code is entered at its loop's header, its completion value, its `var`
    // on the global object and a strict one kept to itself as the interpreter has them.
    let source = "const sum = (0, eval)('let s = 0; for (let i = 0; i < 50000; i++) s += i % 7; s');\n\
        (0, eval)('var fromEval = 0; for (let i = 0; i < 50000; i++) fromEval += 2;');\n\
        const strict = (0, eval)('\"use strict\"; var kept = 0; for (let i = 0; i < 50000; i++) kept++; kept');\n\
        [sum, globalThis.fromEval, strict, typeof globalThis.kept].join()";
    let expected = "149997,100000,50000,undefined";
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine.eval_to_string(source).expect("the source runs");
    assert_eq!(answer.trim_matches(['"', '\'']), expected);
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the eval's loop was entered compiled"
    );
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    let interpreted = engine.eval_to_string(source).expect("the source runs");
    assert_eq!(interpreted.trim_matches(['"', '\'']), expected);
}

#[test]
fn a_deleted_global_takes_down_only_the_code_that_held_it() {
    let source = "delete globalThis.SharedArrayBuffer;\n\
        globalThis.A = 5; globalThis.U = undefined; globalThis.B = 7; globalThis.C = 13;\n\
        function readA() { return A; } function readU() { return U; }\n\
        function readB() { return B; } function readC() { return C; }\n\
        function readMath() { return Math.max(1, 2); }\n\
        function warm() { for (var i = 0; i < 300; i++) { readB(); readC(); readMath(); } }\n\
        var out = [];\n\
        for (var i = 0; i < 300; i++) { readA(); readU(); }\n\
        warm();\n\
        function thrown(read) { try { read(); return 'none'; } catch (e) { return e.constructor.name; } }\n\
        delete globalThis.A; delete globalThis.U;\n\
        out.push(thrown(readA), thrown(readU), readB(), readMath());\n\
        Object.setPrototypeOf(globalThis, Object.create(Object.getPrototypeOf(globalThis)));\n\
        out.push(readB(), readC(), readMath());\n\
        warm();\n\
        delete globalThis.B;\n\
        out.push(thrown(readB), readC(), readMath());\n\
        globalThis.A = 11; C = 17;\n\
        out.push(readA(), readC());\n\
        out.join(',')";
    let expected = "ReferenceError,ReferenceError,7,2,7,13,2,ReferenceError,13,2,11,17";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

/// Whether `ROCKJUMPER_GC_STRESS` collects every few allocations in every engine of this run.
///
/// Such collections free layouts and bodies a test may count on.
fn collections_stressed() -> bool {
    std::env::var("ROCKJUMPER_GC_STRESS")
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
        .is_some_and(|every| every != 0)
}

/// The same, with a collection at every point the engine allows one.
fn run_under_stress(source: &str) -> String {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.stress_gc(1);
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

/// Enough calls to be compiled, and then the question.
fn hot(body: &str, ask: &str) -> String {
    let source = format!("{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
    let answer = run(&source);
    // The same program with every body compiled at its first call, so its bets lose and the deopt
    // paths run.
    assert_eq!(
        run_while_deoptimizing(&source),
        answer,
        "the deopt path answers differently"
    );
    answer
}

/// The same, every body compiled at its first call, every loop at its first look.
fn run_while_deoptimizing(source: &str) -> String {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn a_body_given_a_collected_bodys_id_inherits_none_of_its_refusals() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let made =
        "var fs = []; for (var i = 0; i < 40; i++) fs.push(new Function('x', 'return x + ' + i));";
    engine.eval(made).expect("made");
    for at in 0..40 {
        let function = engine.eval(&format!("fs[{at}]")).expect("a function");
        assert!(engine.never_optimize_function(function));
    }
    engine.eval("fs = null;").expect("dropped");
    engine.collect_major();
    let again =
        "var gs = []; for (var i = 0; i < 40; i++) gs.push(new Function('x', 'return x * ' + i));";
    engine.eval(again).expect("made again");
    for at in 0..40 {
        let function = engine.eval(&format!("gs[{at}]")).expect("a function");
        assert_eq!(
            engine.optimization_status(function) & 2,
            0,
            "gs[{at}] was born refused"
        );
    }
}

#[test]
fn a_constructor_written_out_in_place_hands_back_a_construct_frame() {
    // An inlined constructor loses a bet after adding fields, so the interpreter resumes a
    // construct frame.
    let body = r"
function Point(x, y) { this.x = x; this.y = x * y; if (y === 7) return {replaced: x}; if (y === 8) return 5; this.t = new.target === Point; }
class Field { #a = 1; b = 2; constructor(v) { this.c = v * 2 + this.#a; } get a() { return this.#a; } }
class Method { #m() { return 3; } constructor(v) { this.v = v + this.#m(); } }
class Base { constructor(v) { this.base = v * 3; } }
class Derived extends Base { constructor(v) { super(v); this.own = v + 1; } }
function Thrower(v) { this.v = v; if (v === 'boom') throw new Error('boom ' + this.v); this.w = v * 2; }
function make(x, y) { var p = new Point(x, y); return p.x + ':' + p.y + ':' + p.t + ':' + p.replaced; }
function field(v) { var f = new Field(v); return f.a + ':' + f.b + ':' + f.c; }
function method(v) { return new Method(v).v; }
function derived(v) { var d = new Derived(v); return d.base + ':' + d.own; }
function thrower(v) { try { var t = new Thrower(v); return t.v + ':' + t.w; } catch (e) { return e.message; } }
function warm() { make(i, 2); field(i); method(i); derived(i); thrower(i); }
";
    let ask = "[make(3, 4), make('a', 4), make(2, 7), make(2, 8), field(5), field('z'), method(1), method('q'), derived(2), derived('x'), thrower(4), thrower('boom'), thrower('k')].join(' | ')";
    assert_eq!(
        hot(body, ask),
        "3:12:true:undefined | a:NaN:true:undefined | undefined:undefined:undefined:2 | 2:16:undefined:undefined | 1:2:11 | 1:2:NaN | 4 | q3 | 6:3 | NaN:x1 | 4:8 | boom boom | k:NaN"
    );
    let source = format!("{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
    assert_eq!(run_under_stress(&source), hot(body, ask));
}

#[test]
fn an_object_the_code_never_made_is_built_by_the_hand_back() {
    // Objects whose escaping arm never ran are not made, so the deoptimizer materializes them.
    let body = r"
function P(x, y) { this.x = x; this.y = y; }
function describe(p) { return Object.keys(p).join() + '=' + p.x + ',' + p.y + ':' + (p instanceof P) + ':' + (p.constructor === P); }
function cold(v) { var p = new P(v, v + 1); var s = p.x * p.y; if (v === -1) return describe(p) + ':' + s; return s; }
function twice(v) { var p = new P(v, 2); var q = p; var s = p.x + q.y; if (v === -1) { q.z = 9; return (p === q) + ':' + p.z + ':' + describe(q) + ':' + s; } return s; }
function nested(v) { var inner = new P(v, 1); var outer = new P(inner, 3); var s = outer.x.x + outer.y; if (v === -1) return describe(outer.x) + '|' + (outer.x === inner) + ':' + s; return s; }
function Half(x, y) { this.x = x; this.y = x * y; this.z = 1; }
function half(x, y) { var h = new Half(x, y); return h.x + ':' + h.y + ':' + h.z + ':' + Object.keys(h).join(); }
function looped(n) { var t = 0; for (var i = 0; i < n; i++) { var p = new P(i, i * 2); t += p.x + p.y; if (i === 150 && n === 151) return describe(p) + ':' + t; } return t; }
function literal(v) { var o = {a: v, b: v * 2}; var s = o.a + o.b; if (v === -1) return JSON.stringify(o) + ':' + s; return s; }
function warm() { cold(i); twice(i); nested(i); half(i, 2); looped(20); literal(i); }
";
    let ask = "[cold(-1), twice(-1), nested(-1), half('a', 3), half(2, 'b'), looped(151), literal(-1), cold(5), twice(5)].join(' | ')";
    let expected = "x,y=-1,0:true:true:0 | true:9:x,y,z=-1,2:true:true:1 | x,y=-1,1:true:true|true:2 | a:NaN:1:x,y,z | 2:NaN:1:x,y,z | x,y=150,300:true:true:33975 | {\"a\":-1,\"b\":-2}:-3 | 30 | 7";
    assert_eq!(hot(body, ask), expected);
    let source = format!("{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
    assert_eq!(run_under_stress(&source), expected);
}

#[test]
fn an_async_function_that_never_awaits_answers_a_promise_from_compiled_callers() {
    // An async function without `await` keeps its table entry the engine's, since callers are owed
    // a promise.
    let source = r"
var log = [];
async function a(x) { return x * 2; }
async function t() { return { then(ok) { log.push('then'); ok(7); } }; }
async function th(x) { throw new Error('no ' + x); }
async function def(x = (() => { throw new Error('param'); })()) { return x; }
var o = { v: 5, async m() { return this.v; } };
var arrow = (function () { return async () => this.w; }).call({ w: 9 });
async function args() { return arguments.length; }
async function aw(x) { return await x; }
async function many(n) { var s = 0; for (var i = 0; i < n; i++) s += await a(i); return s; }
var out = '';
function drive() {
  for (var i = 0; i < 300; i++) { a(i); o.m(); arrow(); args(1, 2); }
  var ps = [a(21), t(), th('x').catch(e => e.message), def().catch(e => e.message), o.m(), arrow(), args(1, 2, 3), aw(a(4)), many(2000)];
  log.push('sync');
  Promise.resolve().then(() => log.push('tick1'));
  Promise.all(ps).then(v => { out = v.join(',') + ' | ' + log.join(','); });
}
drive();
";
    let expected = "42,7,no x,param,5,9,3,8,3998000 | sync,then,tick1";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn every_kind_of_stop_compiles_and_resumes_through_its_dispatcher() {
    let source = r"
var log = [];
function* counter(n) { for (let i = 0; i < n; i++) yield i; return 'end'; }
function* delegate(n) { const r = yield* counter(n); log.length < 3 && log.push(r); yield 100; }
function* thrower(n) { for (let i = 0; i < n; i++) { if (i === 3) throw new Error('at ' + i); yield i; } }
function* closer() { try { yield 1; yield 2; } finally { log.length < 6 && log.push('closed'); } }
function* self() { try { gen.next(); } catch (e) { yield e.constructor.name; } }
var gen;
async function awaiting(x) { const a = await x; const b = await (a + 1); return a + b; }
var sum = 0, settled = 0;
for (var k = 0; k < 60; k++) {
  for (const v of counter(8)) sum += v;
  for (const v of delegate(4)) sum += v;
  try { for (const v of thrower(6)) sum += v; } catch (e) { sum += e.message.length; }
  for (const v of closer()) { sum += v; break; }
  gen = self(); for (const v of gen) sum += v.length;
  awaiting(k).then(v => { settled += v; });
}
var out = () => sum + ' ' + settled + ' ' + log.join(',');
";
    // The expected answer.
    let expected = "9060 3600 end,closed,end,closed,closed,closed";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out()")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_literal_with_accessors_compiles() {
    let source = r"
var log = [];
function make(i) {
  const k = 'k' + (i & 1);
  return {
    base: i,
    get double() { return this.base * 2; },
    set double(v) { this.base = v / 2; },
    get [k]() { return 'computed ' + k; },
    set [k](v) { log.length < 2 && log.push(k + '=' + v); },
  };
}
var sum = 0, text = '';
for (var i = 0; i < 3000; i++) {
  const o = make(i);
  sum += o.double;
  o.double = 10;
  sum += o.base;
  text = o['k' + (i & 1)];
  o['k' + (i & 1)] = i;
}
var d = Object.getOwnPropertyDescriptor(make(0), 'double');
var out = () => [sum, text, log.join(','), typeof d.get, typeof d.set, d.enumerable, d.configurable, Object.keys(make(1)).join('|')].join(' ');
";
    let expected = "9012000 computed k1 k0=0,k1=1 function function true true base|double|k1";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("out()")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_throw_into_the_bodys_own_catch_is_caught_in_place() {
    let source = r#"
class Ret { constructor(v) { this.value = v; } }
function thrower(x) { if (x % 3 == 0) throw new Ret(x); if (x % 7 == 0) throw "str" + x; return x * 2; }
function run(x) { try { return thrower(x); } catch (e) { if (e instanceof Ret) return -e.value; return e.length; } }
function looped(x) { var s = 0, last = 0; for (var i = 0; i < 5; i++) { last = i; try { s += thrower(x + i); } catch (e) { s += (e instanceof Ret ? 1 : 2) + last; } } return s; }
function fin(x) { var log = 0; try { try { thrower(x); } finally { log++; } } catch (e) { log += 10; } return log; }
function rethrow(x) { try { thrower(x); return 0; } catch (e) { if (e instanceof Ret) throw e; return 5; } }
function outer(x) { try { return rethrow(x); } catch (e) { return 100 + e.value; } }
var total = 0, parts = [0, 0, 0, 0];
for (var k = 0; k < 20000; k++) { parts[0] += run(k); parts[1] += looped(k); parts[2] += fin(k); parts[3] += outer(k); }
var result = parts.join(",");
"#;
    let expected = "161899417,1143160938,105720,67339558";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("result")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_throw_from_callees_written_out_lands_in_the_right_catch() {
    let source = r"
class E { constructor(v) { this.v = v; } }
function deep(x) { if (x % 4 == 0) throw new E(x); return x; }
function call(f, x) { return f(x); }
function mid(x) { return deep(x) + 1; }
function own(x) { try { return deep(x); } catch (e) { return -1000; } }
function through(x) { return call(deep, x) * 2; }
function top(x) { try { return mid(x) + own(x + 1) + through(x + 2); } catch (e) { return e.v * 10; } }
var s = 0; for (var k = 0; k < 30000; k++) s += top(k);
var result = String(s);
";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("result")
                .unwrap()
                .trim_matches(['"', '\'']),
            "3030075000",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_throw_written_out_in_an_unrolled_loop_lands_in_its_catch() {
    let source = r"
function thrower(x) { if (x % 3 == 0) throw x; return x * 2; }
function looped(x) { var s = 0; for (var i = 0; i < 5; i++) { try { s += thrower(x + i); } catch (e) { s += 1; } } return s; }
var t = 0; for (var k = 0; k < 20000; k++) t += looped(k);
var result = String(t);
";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("result")
                .unwrap()
                .trim_matches(['"', '\'']),
            "1333580003",
            "mode {mode}"
        );
    }
}

#[test]
fn a_spread_of_a_packed_array_is_copied_in_place_while_iteration_is_the_realms() {
    let source = r#"
function count() { return arguments.length; }
function sum() { var s = 0; for (var i = 0; i < arguments.length; i++) s += (typeof arguments[i] === "number" ? arguments[i] : 1); return s; }
function call(f, a, rest) { return f(a, ...rest) + f(...rest, a); }
function list(a, rest) { return [a, ...rest, a].length; }
var inputs = [[], [1], [1, 2, 3], ["x", {}, null], [1.5, 2.5], [1, , 3], new Array(20).fill(7), "abc", new Set([4, 5])];
var own = [9, 8]; own[Symbol.iterator] = function* () { yield 100; };
var out = [], total = 0;
for (var k = 0; k < 3000; k++) {
  var rest = inputs[k % inputs.length];
  total += call(sum, k & 7, rest) + call(count, 0, rest) + list(k, rest);
}
out.push(total, call(count, 1, own), list(1, own));
Array.prototype[Symbol.iterator] = function* () { yield 42; };
out.push(call(sum, 1, [1, 2, 3]), list(0, [5, 6, 7]));
var result = out.join(",");
"#;
    let expected = "183875,4,3,86,3";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("result")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_field_of_objects_is_true_where_it_holds_one() {
    let source = r#"
function Node(next) { this.next = next; this.tag = { id: 1 }; }
function length(node) { var count = 0; while (node) { count++; node = node.next; } return count; }
function tagged(node) { return node.tag ? 1 : 0; }
var chain = null;
for (var i = 0; i < 20; i++) chain = new Node(chain);
var sum = 0;
for (var k = 0; k < 3000; k++) sum += length(chain) + tagged(chain);
var tail = chain; while (tail.next) tail = tail.next;
var seen = [];
for (var value of [undefined, 0, "", "x", 1, false, true]) {
  tail.next = value;
  var n = 0;
  for (var k = 0; k < 200; k++) n = length(chain);
  seen.push(n);
}
chain.tag = 0;
var out = () => [sum, seen.join(","), tagged(chain)].join(" ");
"#;
    let expected = "63000 20,20,20,21,21,20,21 0";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("out()")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn appends_that_grow_their_run_compile() {
    let source = r"
function build(n, x) {
  var out = [], tail = [];
  for (var i = 0; i < n; i++) {
    out.push(i, x);
    tail[tail.length] = [i, x, i * 2];
  }
  return out.length + tail.length + tail[n - 1][2];
}
var sum = 0;
for (var k = 0; k < 400; k++) sum += build(k % 50 + 1, k);
var sparse = []; sparse[5000] = 1; sparse.push(2);
var out = () => [sum, sparse.length, sparse[5001]].join(' ');
";
    let expected = "50200 5002 2";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("out()")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_generators_next_is_resumed_in_the_code_and_answers_its_result_in_place() {
    let source = r"
var log = [];
function* echo() { let got = 0; for (;;) { got = yield got * 2; if (got === 99) return 'bye'; } }
function* inner() { const r = yield 'i1'; yield 'i2:' + r; return 'inner-done'; }
function* outer() { const r = yield* inner(); yield 'after ' + r; }
function* thrower() { yield 1; throw new Error('boom'); }
function* self() { const g = yield 0; try { g.next(); } catch (e) { yield e.constructor.name; } }
var other = { next(v) { return { value: 'other ' + v, done: false }; } };
function step(g, v) { const r = g.next(v); return typeof r.value + ':' + r.value + ':' + r.done; }
var sum = 0;
for (var k = 0; k < 40; k++) {
  const e = echo(); e.next(); for (let i = 1; i < 6; i++) sum += e.next(i).value; log.length < 2 && log.push(JSON.stringify(e.next(99)), JSON.stringify(e.next(5)));
  const o = outer(); const parts = [];
  for (let r = o.next(); !r.done; r = o.next('s' + parts.length)) parts.push(r.value);
  log.length < 3 && log.push(parts.join('|'));
  const t = thrower(); t.next(); try { t.next(); } catch (x) { sum += x.message.length; } log.length < 4 && log.push(JSON.stringify(t.next()));
  const s = self(); s.next(); log.length < 5 && log.push(step(s, s));
  sum += step(other, k).length;
}
var out = () => sum + ' / ' + log.join(' ; ');
";
    // The expected answer.
    let expected = r#"2190 / {"value":"bye","done":true} ; {"done":true} ; i1|i2:s1|after inner-done ; {"done":true} ; string:TypeError:false"#;
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        assert_eq!(
            engine
                .eval_to_string("out()")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn string_of_a_value_no_type_says_in_compiled_code_answers_as_the_constructor() {
    let body = r#"
var calls = 0;
var vals = [1, 'a', true, null, undefined, 2.5, -0, { toString: function () { calls++; return 'obj'; } }, [1, 2], 12345678901234];
function str(v) { return String(v); }
function warm() { var o = []; for (var i = 0; i < vals.length; i++) o.push(str(vals[i])); return o.join(","); }
"#;
    let ask = r#"var out = [warm(), calls > 0, str(Symbol("d"))]; try { str(Object(Symbol("e"))); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
try { str({ toString: function () { throw new Error("thrown"); } }); } catch (e) { out.push(e.message); }
out.push(str({ valueOf: function () { return 7; }, toString: null }));
out.join(" | ")"#;
    let expected = "1,a,true,null,undefined,2.5,0,obj,1,2,12345678901234 | true | Symbol(d) | true | thrown | 7";
    assert_eq!(hot(body, ask), expected);
}

#[test]
fn substr_in_compiled_code_answers_as_the_method() {
    let body = r#"
function cut(s, a, n) { return s.substr(a, n) + "/" + s.substr(a); }
function warm() { var o = []; var s = "abcdefghij"; for (var a = -14; a < 14; a += 3) for (var n = -2; n < 13; n += 4) o.push(cut(s, a, n)); o.push(cut("", 0, 1), cut("x\u20acy", 1, 1)); return o.join(" "); }
"#;
    let ask = r#"var out = [warm(), cut("abcdef", 1.5, 2), cut("abcdef", 2, undefined), cut("abcdef", "1", "2"), cut("abcdef", -Infinity, 2), cut("abcdef", 2, Infinity)];
out.join(" | ")"#;
    let expected = "/abcdefghij ab/abcdefghij abcdef/abcdefghij abcdefghij/abcdefghij /abcdefghij ab/abcdefghij abcdef/abcdefghij abcdefghij/abcdefghij /cdefghij cd/cdefghij cdefgh/cdefghij cdefghij/cdefghij /fghij fg/fghij fghij/fghij fghij/fghij /ij ij/ij ij/ij ij/ij /bcdefghij bc/bcdefghij bcdefg/bcdefghij bcdefghij/bcdefghij /efghij ef/efghij efghij/efghij efghij/efghij /hij hi/hij hij/hij hij/hij / / / / / / / / / €/€y | bc/bcdef | cdef/cdef | bc/bcdef | ab/abcdef | cdef/cdef";
    assert_eq!(hot(body, ask), expected);
}

#[test]
fn string_searches_from_a_position_in_compiled_code_answer_as_the_methods() {
    let body = r#"
function find(s, t, p) { return [s.indexOf(t, p), s.includes(t, p), s.startsWith(t, p)].join(","); }
function warm() { var o = []; for (var p = -2; p < 12; p++) o.push(find("abcabcab", "ab", p)); o.push(find("abc", "", 5), find("abc", "", 3), find("abc", "c", 2), find("", "", 0), find("aaa", "aa", 1)); return o.join(" "); }
"#;
    let ask = r#"var out = [warm()];
try { "abc".includes(/a/, 0); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
out.push(find("abc", "b", 1.5), find("abc", "b", undefined), find("abc", "b", "1"), find("ab\u00ffc\u20ac", "\u20ac", 2));
out.join(" | ")"#;
    let expected = "0,true,true 0,true,true 0,true,true 3,true,false 3,true,false 3,true,true 6,true,false 6,true,false 6,true,true -1,false,false -1,false,false -1,false,false -1,false,false -1,false,false 3,true,true 3,true,true 2,true,true 0,true,true 1,true,true | true | 1,true,true | 1,true,false | 1,true,true | 4,true,false";
    assert_eq!(hot(body, ask), expected);
}

#[test]
fn an_array_iterator_made_and_stepped_by_calls_in_compiled_code_answers_as_the_built_ins() {
    let body = r#"
function walk(a) { var it = a[Symbol.iterator](), s, out = []; while (!(s = it.next()).done) { out.push(s.value); if (out.length === 2 && a.length < 6 && a.grow) a.push(9); } var after = it.next(); out.push(after.done, after.value === undefined, it.next().done); return out.join(","); }
function values(a) { var it = a.values(), first = it.next(); return first.value + ":" + first.done; }
function warm() { return walk([1, 2, 3]) + "|" + values([4, 5]); }
"#;
    let ask = r#"var grown = [1, 2, 3]; grown.grow = true;
var holey = [1, , 3]; Array.prototype[1] = "p";
var out = [warm(), walk(grown), walk(holey), walk([]), values(["x"])];
delete Array.prototype[1];
var k = [7, 8].keys(); out.push(k.next().value, [7, 8].entries().next().value.join("-"));
out.push(walk(Object.assign([1, 2], { extra: 1 })));
Array.prototype[Symbol.iterator] = function* () { yield "own"; };
out.push(walk([1, 2]));
out.join(" ")"#;
    let expected = "1,2,3,true,true,true|4:false 1,2,3,9,true,true,true 1,p,3,true,true,true true,true,true x:false 0 0-7 1,2,true,true,true own,true,true,true";
    assert_eq!(hot(body, ask), expected);
}

#[test]
fn weak_collections_made_and_added_to_in_compiled_code_answer_as_the_built_ins() {
    let body = r"
var nodes = []; for (var j = 0; j < 8; j++) nodes.push({ j: j });
function visit(list) { var seen = new WeakSet(), marks = new WeakMap(), n = 0; for (var i = 0; i < list.length; i++) { var node = list[i]; if (seen.has(node)) continue; if (seen.add(node) !== seen) return -1; marks.set(node, i); n += marks.get(node) + 1; } return n; }
function warm() { return visit(nodes.concat(nodes)); }
function make(C) { return new C(); }
";
    let ask = r#"var out = [warm()];
var seen = new WeakSet(); out.push(seen instanceof WeakSet, new WeakMap() instanceof WeakMap, seen.has(1));
try { visit([nodes[0], 5]); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError ? e.message : "other"); }
try { var m = new WeakMap(); m.set("k", 1); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
out.push(make(WeakSet) instanceof WeakSet, make(Set) instanceof Set, make(Map) instanceof Map);
out.join(" ")"#;
    let expected = "36 true true false Invalid value used in weak set true true true true";
    assert_eq!(hot(body, ask), expected);
}

#[test]
fn an_integer_read_from_objects_of_several_layouts_follows_a_field_widened_later() {
    let body = r"
function A(n) { this.n = n; }
function B(n) { this.kind = 0; this.n = n; }
function C(n) { this.a = 0; this.b = 0; this.n = n; }
var objs = [];
for (var j = 0; j < 30; j++) objs.push(j % 3 == 0 ? new A(j) : j % 3 == 1 ? new B(j) : new C(j));
function total(list) { var s = 0; for (var i = 0; i < list.length; i++) s = s + list[i].n * 2; return s; }
function warm() { return total(objs); }
";
    let ask = r#"var out = [warm()];
objs[4].n = 0.25; out.push(total(objs));
objs[5].n = 'x'; out.push(total(objs));
objs.push(new A(1)); out.push(total(objs));
out.join(" ")"#;
    let expected = "870 862.5 NaN NaN";
    assert_eq!(hot(body, ask), expected);
    assert_eq!(
        run_under_stress(&format!(
            "{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}"
        )),
        expected
    );
}

#[test]
fn an_object_read_from_objects_of_several_layouts_follows_a_field_widened_later() {
    let body = r"
function P(p) { this.p = p; }
function A(j) { this.n = j; this.at = new P(j); }
function B(j) { this.kind = 0; this.n = j; this.at = new P(j); }
function C(j) { this.a = 0; this.b = 0; this.n = j; this.at = new P(j); }
var objs = [];
for (var j = 0; j < 30; j++) objs.push(j % 3 == 0 ? new A(j) : j % 3 == 1 ? new B(j) : new C(j));
function total(list) { var s = 0; for (var i = 0; i < list.length; i++) { var at = list[i].at; s = s + (at ? at.p : 100); } return s; }
function warm() { return total(objs); }
";
    let ask = r#"var out = [warm()];
objs[7].at = { q: 5, p: 70 }; out.push(total(objs));
objs[8].at = null; out.push(total(objs));
objs[9].at = 'x'; out.push(total(objs));
out.join(" ")"#;
    let expected = "435 498 590 NaN";
    assert_eq!(hot(body, ask), expected);
    assert_eq!(
        run_under_stress(&format!(
            "{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}"
        )),
        expected
    );
}

#[test]
fn a_value_checked_to_be_a_number_on_one_way_widens_the_field_from_the_other() {
    let body = r"
function Box(v) { this.x = v; this.y = v + 0.5; }
var boxes = [new Box(1), new Box(2)], spent = 0;
function put(box, v, check) { if (check) spent += v % 3; box.x = v; return box.x; }
function putY(box, v, check) { if (check) spent += v * 0.25; box.y = v; return box.y; }
function twice(box) { return box.x * 2 + box.y * 2; }
function warm() { var s = 0; for (var j = 0; j < 40; j++) s += put(boxes[j & 1], j, j & 1) + putY(boxes[j & 1], j + 0.5, j & 1) + twice(boxes[j & 1]); return s; }
";
    let ask = r#"var out = [warm(), put(boxes[0], 'str', 0), boxes[0].x, twice(boxes[0]), put(boxes[1], 7, 1)];
var other = new Box(3); out.push(put(other, 'more', 0) + other.x, twice(other));
var third = new Box(4); out.push(putY(third, 'why', 0), twice(third), putY(boxes[1], 2.5, 1), warm());
out.join(" ")"#;
    let expected = "4740 str str NaN 7 moremore NaN why NaN 2.5 4740";
    assert_eq!(hot(body, ask), expected);
    assert_eq!(
        run_under_stress(&format!(
            "{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}"
        )),
        expected
    );
}

#[test]
fn a_join_compiled_code_remembered_before_a_collection_is_made_again_after_it() {
    use rockjumper::host::Config;
    for mode in ["normal", "sync"] {
        // Compiled in line either way, a compile the pool had not finished when the loop did left
        // nothing compiled to remember the join, under a loaded test run.
        let mut engine = Engine::with_config(Config {
            compile_in_line: true,
            ..Config::default()
        });
        if mode == "sync" {
            engine.stress_jit(1);
        }
        engine.eval_to_string(r#"
            var alphabet = ["a", "b", "c", "d", "e", "f", "g", "h"];
            function pair(x, y) { return x + y; }
            function joins() {
                var units = 0;
                for (var i = 0; i < 64; i++) units += pair(alphabet[i & 7], alphabet[i >> 3]).charCodeAt(1);
                return units;
            }
            for (var k = 0; k < 400; k++) joins();
        "#).unwrap();
        assert!(engine.jit_counters().entered > 0, "mode {mode}: compiled");
        engine.collect();
        let answer = engine.eval_to_string(r#"
            var others = [];
            for (var k = 0; k < 4096; k++) others.push(String.fromCharCode(65 + k % 26, 48 + k % 10));
            var wrong = 0;
            for (var i = 0; i < 64; i++) if (pair(alphabet[i & 7], alphabet[i >> 3]) !== String.fromCharCode(97 + (i & 7), 97 + (i >> 3))) wrong++;
            wrong + ":" + others.length
        "#).unwrap();
        assert_eq!(answer.trim_matches(['"', '\'']), "0:4096", "mode {mode}");
    }
}

#[test]
fn a_check_lifted_out_of_a_loop_that_ran_no_turn_stays_in_it_from_then_on() {
    use rockjumper::host::Config;
    // A stream's buffer is none until its first write, so the copy loop of `ensure` runs no turn
    // then, and a check of the buffer lifted to before it meets nothing to check.
    let source = r"
        function Stream(bytes) { this.bytes = bytes; this.buffer = null; this.length = 0; }
        Stream.prototype.ensure = function (wanted) {
            var buffer = this.buffer;
            var current = buffer ? buffer.byteLength : 0;
            if (wanted < current) return buffer;
            var size = 64;
            while (size < wanted) size <<= 1;
            var grown = new Uint8Array(size);
            for (var i = 0; i < current; ++i) grown[i] = buffer[i];
            return (this.buffer = grown);
        };
        Stream.prototype.fill = function () {
            var bytes = this.bytes, buffer = this.buffer, limit = buffer ? buffer.length : 0;
            var at = this.length;
            for (var k = 0; k < bytes.length; k++) {
                if (at + 1 >= limit) { buffer = this.ensure(at + 1); limit = buffer.length; }
                buffer[at++] = bytes[k] ^ 0x55;
            }
            this.length = at;
            return at;
        };
        var input = new Uint8Array(300);
        for (var i = 0; i < 300; i++) input[i] = i;
        var sum = 0;
        for (var r = 0; r < 4000; r++) {
            var stream = new Stream(input);
            sum = (sum + stream.fill() + stream.buffer[r % 300]) | 0;
        }
        sum
    ";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let answer = engine.eval_to_string(source).expect("it runs");
    assert_eq!(answer, "1682752");
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts <= 8,
        "a lifted check lost at every stream's first write: {deopts} deopts"
    );
    assert_eq!(run_under_stress(source), "1682752");
}

#[test]
fn a_check_lifted_out_of_a_written_out_callee_stays_in_place_once_it_failed() {
    use rockjumper::host::Config;
    // `copy` handed nothing runs no turn, so its hoisted check fails, in its own body and where it
    // is inlined. Both keep the check in the loop from then on.
    let source = r"
        function copy(from, count) { let s = 0; for (let i = 0; i < count; i++) s = (s + from[i]) | 0; return s; }
        function drive(n) {
            const view = new Int32Array(16);
            for (let i = 0; i < 16; i++) view[i] = i;
            let t = 0;
            for (let r = 0; r < n; r++) t = (t + copy(r % 64 === 63 ? null : view, r % 64 === 63 ? 0 : 16)) | 0;
            return t;
        }
        let total = 0;
        for (let k = 0; k < 40; k++) total = (total + drive(5000)) | 0;
        total
    ";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let answer = engine.eval_to_string(source).expect("it runs");
    assert_eq!(answer, "23625600");
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts <= 3,
        "the written-out check lifted again at every compile: {deopts} deopts"
    );
    assert_eq!(run_under_stress(source), "23625600");
}

#[test]
fn an_addition_that_reads_a_property_joins_on_after_the_read_meets_a_new_layout() {
    use rockjumper::host::Config;
    let source = r#"
        function pr(list, w) { let s = [], u = w + ""; for (let k = 0; k < list.length; k++) { let l = list[k]; s.push(u + l.value); } return s; }
        const one = [], two = [], three = [];
        for (let i = 0; i < 16; i++) {
            one.push({ value: "a".repeat(i & 3), length: i & 3 });
            two.push(i & 1 ? { value: "b", length: 1, root: null } : { value: "c", length: 1 });
            three.push(i & 1 ? { value: i, length: 1 } : { value: "d", length: 1 });
        }
        let h = 0;
        function hash(s) { for (const t of s) for (let j = 0; j < t.length; j++) h = (h * 31 + t.charCodeAt(j)) | 0; }
        for (let r = 0; r < 3000; r++) hash(pr(one, "\n"));
        for (let r = 0; r < 3000; r++) hash(pr(two, "-"));
        for (let r = 0; r < 3000; r++) hash(pr(three, "+"));
        [h, pr(three, "+").slice(0, 4).join("|"), pr(two, { toString() { return "o"; } }).slice(0, 2).join("|")].join(";")
    "#;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let answer = engine.eval_to_string(source).expect("it runs");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "-1227538496;+d|+1|+d|+3;oc|ob"
    );
    // Five of them `pr`'s. The others the script's own, which is entered at its first loop, at that
    // loop's fiftieth turn, before the later ones have run.
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts <= 8,
        "a check of a string lost at every compile: {deopts} deopts"
    );
    assert_eq!(run_under_stress(source), "-1227538496;+d|+1|+d|+3;oc|ob");
}

#[test]
fn conditions_of_bigints_and_of_compares_joined_with_a_call_answer_as_d8_does() {
    let source = r#"
        const vals = [0n, 1n, -1n, 2n ** 70n, -(2n ** 70n), 0, 1, "", "a", null, undefined, {}, NaN, -0, 0.5, Symbol("s"), true, false];
        function t(v) { return v ? 1 : 0; }
        function u(v, w) { return !v || !w; }
        let h = 0;
        for (let r = 0; r < 3000; r++) for (let i = 0; i < vals.length; i++) h = (h * 3 + t(vals[i]) + (u(vals[i], vals[(i + r) % vals.length]) ? 7 : 0)) | 0;
        let flips = 0;
        function odd(ch) { flips++; return ch === 0x2118 || (ch & 1) === 1; }
        function part(ch) { return ch >= 65 && ch <= 90 || ch >= 97 && ch <= 122 || ch === 36 || ch > 127 && odd(ch); }
        const text = "ab$℘Z_éèx9 ".repeat(40);
        let names = 0;
        for (let r = 0; r < 300; r++) for (let i = 0; i < text.length; i++) if (part(text.charCodeAt(i))) names++;
        [h, vals.map(t).join(""), names, flips].join(";")
    "#;
    let expected = "1214000178;011110101001001110;84000;36000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn captured_variables_read_through_shared_scope_walks_answer_as_d8_does() {
    let source = r"
        function outer(k) {
            let a = k, b = 0;
            const fs = [];
            function bump(n) { b += n; return a + b; }
            function read() { return a * 3 + b; }
            for (let i = 0; i < 4; i++) {
                let j = i * k;
                fs.push(() => j + a + bump(i));
                if (i & 1) a += read(); else b -= bump(1);
            }
            let t = 0;
            for (const f of fs) t = (t * 31 + f() + read()) | 0;
            return t;
        }
        // A variable of the scope around first read in one arm only, and again after the arms join.
        function mk(k) { let y = k; return function late(flag) { let s = 0; if (flag) s += y * 2; s += y; return s; }; }
        const lates = [mk(3), mk(5), mk(7)];
        let h = 0;
        for (let r = 0; r < 4000; r++) h = (h * 7 + outer(r & 15) + lates[r % 3](r & 1)) | 0;
        String(h)
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "-1166590182",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_fixed_function_written_out_in_place_reads_the_scope_its_binding_is_in() {
    let source = r"
        function outerMost(k) {
            let base = k;
            function add(x) { return x + base; }
            function middle(m) {
                let mid = m;
                return function run(n) { let s = 0; for (let i = 0; i < n; i++) s += add(i) + mid; base++; mid += 2; return s; };
            }
            return middle;
        }
        const runs = [outerMost(1)(7), outerMost(100)(9), outerMost(10000)(11), outerMost(-5)(13)];
        let h = 0;
        for (let r = 0; r < 4000; r++) h = (h * 31 + runs[r % 4](20)) | 0;
        String(h)
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "-404817344",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_fixed_function_read_as_a_value_is_its_own_scopes_closure() {
    let source = r"
        function makeModule(tag) {
            function Entry(key) { this.key = key; this.tag = tag; }
            function Other(key) { this.key = -key; this.tag = -tag; }
            function Box() { this.count = 0; this.last = null; }
            Box.prototype.create = function (k) { return new Entry(k); };
            Box.prototype.add = function (k) { const e = this.create(k); this.count++; this.last = e; return e; };
            Box.prototype.owns = function (o) { return o instanceof Entry; };
            Box.prototype.kind = function () { return Entry; };
            Box.prototype.other = function (k) { return new Other(k); };
            return Box;
        }
        const A = makeModule(1), B = makeModule(2);
        const a = new A(), b = new B();
        let h = 0;
        for (let r = 0; r < 8000; r++) {
            const e = a.add(r);
            h = (h * 31 + e.key + e.tag + (a.owns(e) ? 1 : 0) + (b.owns(e) ? 10 : 0) + (e instanceof a.kind() ? 100 : 0) + a.other(r).tag) | 0;
        }
        for (let r = 0; r < 8000; r++) {
            const e = b.add(r);
            h = (h * 31 + e.key + e.tag + (b.owns(e) ? 1 : 0) + (a.owns(e) ? 10 : 0) + (e instanceof b.kind() ? 100 : 0) + b.other(r).tag) | 0;
        }
        for (let r = 0; r < 8000; r++) {
            const box = r & 1 ? a : b;
            const e = box.add(r);
            h = (h * 31 + e.key + e.tag + (a.owns(e) ? 1 : 0) + (b.owns(e) ? 10 : 0) + (box.kind() === a.kind() ? 100 : 0)) | 0;
        }
        String(h)
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "813706528",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_store_site_built_before_it_ran_appends_in_place_after_its_lost_bet() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "function fill(n, from) { const a = []; for (let j = from; j < n; j++) a[j] = j; return a.length; }
                  let s = 0; for (let i = 0; i < 60; i++) s += fill(10, 0); s";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "600"
    );
    let settled = engine.jit_counters().deopts;
    assert_eq!(
        engine
            .eval_to_string("s = 0; for (let i = 0; i < 60; i++) s += fill(10, 0); s")
            .unwrap()
            .trim_matches(['"', '\'']),
        "600"
    );
    assert_eq!(
        engine.jit_counters().deopts,
        settled,
        "filled in order, nothing leaves"
    );
    assert_eq!(
        engine
            .eval_to_string("fill(10, 3)")
            .unwrap()
            .trim_matches(['"', '\'']),
        "10"
    );
    assert!(
        engine.jit_counters().deopts > settled,
        "the gap is the append's way out: the body appended in place"
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
}

#[test]
fn a_slot_left_free_for_a_prototype_default_reads_as_the_prototype_says() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "function P(key) { this.key = key; this.right = key + 1; }
                  P.prototype.left = null; P.prototype.right = null;
                  function left(p) { return p.left; }
                  function both(p) { return p.left === null ? p.right : p.left + p.right; }
                  function link(p, v) { p.left = v; return p.left; }
                  const plain = [], linked = [];
                  for (let i = 0; i < 40; i++) { plain.push(new P(i)); const q = new P(i); q.left = i * 2; linked.push(q); }
                  let t = 0, nulls = 0;
                  for (let round = 0; round < 200; round++) for (let i = 0; i < 40; i++) {
                    if (left(plain[i]) === null) nulls++;
                    t += left(linked[i]) + both(plain[i]) + both(linked[i]);
                  }
                  const fresh = new P(7); const set = []; for (let i = 0; i < 300; i++) set.push(link(i & 1 ? fresh : new P(i), i));
                  [t, nulls, set.length, set[299], fresh.left, Object.keys(fresh).join(), JSON.stringify(new P(1)), 'left' in new P(1), new P(1).hasOwnProperty('left')].join(' ')";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        r#"952000 8000 300 299 299 key,right,left {"key":1,"right":2} true false"#
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
}

#[test]
fn a_read_by_base_does_not_take_a_free_slot_for_the_bases_property() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "function P(key) { this.key = key; this.right = key + 1; }
                  P.prototype.left = null; P.prototype.right = null;
                  function left(p) { return p.left; }
                  const kinds = [];
                  for (let i = 0; i < 30; i++) {
                    const a = new P(i); a.left = i; const b = new P(i); b.left = i; b.x = 1;
                    const c = new P(i); c.left = i; c.y = 2; const d = new P(i); d.left = i; d.x = 1; d.y = 2;
                    kinds.push(a, b, c, d);
                  }
                  let t = 0;
                  for (let round = 0; round < 300; round++) for (let i = 0; i < kinds.length; i++) t += left(kinds[i]);
                  const bare = new P(5), other = new P(6); other.x = 1;
                  const seen = [];
                  for (let i = 0; i < 300; i++) { seen.push(left(bare)); seen.push(left(other)); }
                  [t, seen.every(v => v === null), String(seen[0]), String(seen[1])].join(' ')";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "522000 true null null"
    );
}

#[test]
fn an_element_stored_past_the_end_with_a_gap_grows_the_run() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "const out = [];
        const a = []; a[3] = 'x'; a[10] = 'y'; out.push([a.length, 0 in a, 3 in a, a[3], a[10], Object.keys(a).join(), JSON.stringify(a)].join(' '));
        const b = [1]; Object.preventExtensions(b); b[5] = 2; out.push([b.length, b[5], 5 in b].join(' '));
        const c = [1]; Object.defineProperty(c, 'length', { writable: false }); c[5] = 2; out.push([c.length, c[5]].join(' '));
        let hit = 0; Object.defineProperty(Array.prototype, '7', { set(v) { hit = v; }, configurable: true }); const d = []; d[7] = 9; out.push([hit, d.length, d.hasOwnProperty(7)].join(' ')); delete Array.prototype[7];
        const e = []; e[5000000] = 1; out.push([e.length, e[5000000], 4999999 in e].join(' '));
        const f = [1.5, 2.5]; f[4] = 3.5; out.push([f.length, f.join(), f[3]].join(' '));
        const g = [1, 2]; g.extra = 'named'; g[5] = 6; out.push([g.length, g.extra, g.join()].join(' '));
        function fill(n, step) { const t = []; for (let i = 0; i < n; i++) t[i * step] = i; return t; }
        let sum = 0; for (let r = 0; r < 300; r++) { const t = fill(200, 3); sum += t.length + t[597] + (t[1] === undefined ? 1 : 0); } out.push(String(sum));
        const h = []; h[2] = 'a'; h.length = 1; h[4] = 'b'; out.push([h.length, JSON.stringify(h)].join(' '));
        out.join('|')";
    let expected = r#"11 false true x y 3,10 [null,null,null,"x",null,null,null,null,null,null,"y"]|1  false|1 |9 0 false|5000001 1 false|5 1.5,2.5,,,3.5 |6 named 1,2,,,,6|239400|5 [null,null,null,null,"b"]"#;
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
}

#[test]
fn an_append_past_a_full_run_at_a_site_that_met_holes_grows_the_run() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "function distance(a, b, memo) {
          if (!memo) { memo = []; for (let i = 0; i <= a.length; i++) memo[i] = []; }
          if (!memo[a.length][b.length]) {
            if (a.length === 0 || b.length === 0) memo[a.length][b.length] = Math.max(a.length, b.length);
            else memo[a.length][b.length] = Math.min(distance(a.slice(0, -1), b, memo) + 1,
              distance(a, b.slice(0, -1), memo) + 1,
              distance(a.slice(0, -1), b.slice(0, -1), memo) + (a.slice(-1) === b.slice(-1) ? 0 : 1));
          }
          return memo[a.length][b.length];
        }
        let d = 0; for (let r = 0; r < 60; r++) d += distance('kitten', 'sitting') + distance('lenght', 'length') + distance('', 'abc');
        function put(t, i, v) { t[i] = v; }
        for (let r = 0; r < 200; r++) { const t = []; put(t, 3, r); put(t, 1, r); put(t, 4, r); put(t, 5, r); }
        const out = [String(d)];
        const a = []; for (let i = 0; i < 40; i++) put(a, i, i); out.push([a.length, a[0], a[39], a.every((v, i) => v === i)].join(' '));
        const b = [1, 2]; Object.preventExtensions(b); put(b, 2, 3); out.push([b.length, 2 in b].join(' '));
        let hit = 0; Object.defineProperty(Array.prototype, '1', { set(v) { hit = v; }, configurable: true }); const c = [5]; put(c, 1, 9); out.push([hit, c.length, c.hasOwnProperty(1)].join(' ')); delete Array.prototype[1];
        const e = [1, 2, 3, 4]; put(e, 4, 0.5); put(e, 5, 6); out.push([e.length, e.join()].join(' '));
        const f = [1]; f.named = 'n'; put(f, 1, 2); out.push([f.length, f.named, f.join()].join(' '));
        const g = []; g.length = 3; put(g, 3, 'v'); out.push([g.length, 0 in g, JSON.stringify(g)].join(' '));
        out.join('|')";
    let expected = r#"480|40 0 39 true|2 false|9 1 false|6 1,2,3,4,0.5,6|2 n 1,2|4 false [null,null,null,"v"]"#;
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
}

#[test]
fn unary_plus_of_a_string_is_its_number() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "const cases = ['12', '345', '0', '007', ' 42 ', '1e3', '0x1f', '-5', '+7', '', ' ', 'abc', '1.5', '9007199254740993', 'Infinity', '-Infinity', '12px', '1_000', '\\u00a012\\ufeff', '0b101', '.5', '5.', '-0'];
        function pos(s) { return +s; }
        function numeric(s) { let n = s; n++; return n; }
        const out = [];
        for (let r = 0; r < 200; r++) for (const c of cases) { const v = pos(c); const w = numeric(c); if (r === 199) out.push(Object.is(v, -0) ? '-0' : String(v), String(w)); }
        out.join(' ')";
    let expected = "12 13 345 346 0 1 7 8 42 43 1000 1001 31 32 -5 -4 7 8 0 1 0 1 NaN NaN 1.5 2.5 9007199254740992 9007199254740992 Infinity Infinity -Infinity -Infinity NaN NaN NaN NaN 12 13 5 6 0.5 1.5 5 6 -0 1";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_double_made_an_int32_is_to_int32_of_it_whatever_its_size() {
    let values = "[0.5, -0.5, 1e10, -1e10, 2 ** 31, 2 ** 32, 2 ** 32 + 5.7, -(2 ** 32) - 5.7, 2 ** 53, 2 ** 63, -(2 ** 63), \
                   2 ** 64 + 2 ** 33 * 3, 2 ** 63 + 2 ** 12 * 5, -(2 ** 63) - 2 ** 12 * 7, 2 ** 84 * 1.5, 2 ** 95, 1e300, -1e300, NaN, \
                   Infinity, -Infinity, 4294967295.9, -2147483648.9, 2 ** 62, -(2 ** 62) - 1024, 9007199254740993, -0]";
    let source = format!(
        "const values = {values};
         function trunc(x) {{ return x | 0; }}
         function back(i) {{ return (i + 0.5) | 0; }}
         function all() {{ const out = []; for (let k = 0; k < values.length; k++) out.push(trunc(values[k] + 0.0)); for (const i of [0, 7, -7, 2147483646, -2147483648]) out.push(back(i)); return out.join(); }}"
    );
    let mut interpreted = Engine::new();
    interpreted.set_compiling(false);
    interpreted.eval(&source).expect("it parses");
    let expected = interpreted.eval_to_string("all()").unwrap();
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine.eval(&source).expect("it parses");
    let mut last = String::new();
    for _ in 0..200 {
        last = engine.eval_to_string("all()").unwrap();
    }
    assert_eq!(last, expected);
    assert!(
        expected.contains("1410065408,-1410065408,-2147483648,0,5,-5,0,0,0,0,20480,-28672"),
        "{expected}"
    );
}

#[test]
fn char_at_reads_a_unit_past_latin1_without_leaving_again() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let source = "const plain = 'x'.repeat(64), wide = 'x'.repeat(9) + '\\u2014' + 'x'.repeat(54);
                  function count(s) { let n = 0; for (let i = 0; i < s.length; i++) if (s.charAt(i) === 'x') n++; return n; }
                  function dash(s) { return s.charAt(9); }
                  let t = 0; for (let i = 0; i < 60; i++) t += count(plain); t";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "3840"
    );
    assert_eq!(
        engine
            .eval_to_string("t = 0; for (let i = 0; i < 60; i++) t += count(wide); t")
            .unwrap()
            .trim_matches(['"', '\'']),
        "3780"
    );
    let settled = engine.jit_counters().deopts;
    assert_eq!(
        engine
            .eval_to_string(
                "t = 0; for (let i = 0; i < 200; i++) t += count(wide) + count(plain); t"
            )
            .unwrap()
            .trim_matches(['"', '\'']),
        "25400"
    );
    assert_eq!(
        engine.jit_counters().deopts,
        settled,
        "a unit past Latin-1 left again"
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
    assert_eq!(engine.eval_to_string("for (let i = 0; i < 60; i++) dash(plain); let d = ''; for (let i = 0; i < 60; i++) d = dash(wide); d.charCodeAt(0) + ' ' + d.length + ' ' + count('')").unwrap().trim_matches(['"', '\'']), "8212 1 0");
}

#[test]
fn a_site_that_never_ran_bets_nothing_of_a_constant_view() {
    let loops: String = (0..60).map(|_| "for (i = 0; (i | 0) < (n | 0); i = i + 1 | 0) { s = s + (c[p + (i << 2) >> 2] | 0) | 0; }\n").collect();
    let source = format!(
        r"
        function Module(buffer) {{
            var a = new Int8Array(buffer), c = new Int32Array(buffer);
            function sum(p, n, late, z) {{
                p = p | 0; n = n | 0; late = late | 0; z = z | 0;
                var i = 0, s = 0;
                {loops}
                if (late) {{
                    a[p + 1 | 0] = 7;
                    s = s + (a[p + 1 | 0] | 0) | 0;
                    s = s + (-z | 0) | 0;
                }}
                return s | 0;
            }}
            return sum;
        }}
        const buffer = new ArrayBuffer(4096), sum = Module(buffer), words = new Int32Array(buffer);
        for (let i = 0; i < 64; i++) words[i] = i * 3;
        let h = 0;
        for (let r = 0; r < 400; r++) h = (h + sum(0, 64, 0, 0)) | 0;
        const before = h;
        for (let r = 0; r < 400; r++) h = (h + sum(0, 64, 1, r & 1)) | 0;
        String(before) + ' ' + String(h)
    "
    );
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(&source)
            .unwrap()
            .trim_matches(['"', '\'']),
        "145152000 333207080"
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
    assert_eq!(
        engine.jit_counters().deopts,
        0,
        "a site that had not run lost a bet"
    );
}

#[test]
fn an_index_into_the_arguments_of_a_callee_written_out_picks_an_argument() {
    let source = r"
function Pair(car, cdr) { this.car = car; this.cdr = cdr; }
function list() { var res = null; var a = arguments; for (var i = a.length - 1; i >= 0; i--) res = new Pair(a[i], res); return res; }
function last() { return arguments.length === 0 ? -1 : arguments[arguments.length - 1]; }
function sum() { var a = arguments; var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s + a.length; }
function third() { var a = arguments; var i = 2; return a[i]; }
function walk(l) { var s = 0; while (l !== null) { s = (s * 31 + l.car) | 0; l = l.cdr; } return s; }
var h = 0;
for (var r = 0; r < 6000; r++) {
    h = (h + walk(list()) + walk(list(r)) + walk(list(r, r + 1)) + walk(list(r, 2, 3, r)) + walk(list(1, 2, 3, 4, r, 6))) | 0;
    h = (h + last() + last(r) + last(1, r) + last(1, 2, 3, 4, 5, r)) | 0;
    h = (h + sum() + sum(r) + sum(r, 1) + sum(1, 2, r)) | 0;
}
// A number that is no integer, then a string, the sum inside the callee written out leaves, and the
// interpreter goes on with an `arguments` made of the same arguments.
var text = '';
for (var r = 0; r < 300; r++) {
    h = (h + (sum(r, 0.5) * 2 | 0)) | 0;
    text = sum(r, 'x');
    if (r % 100 === 0) h = (h + (third(1, 2) === undefined ? 7 : 0) + third(1, 2, r)) | 0;
}
String(h) + ' ' + text
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "-699354207 299x2",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_primitive_is_no_instance_until_the_constructor_says_otherwise() {
    let source = r"
        function P(a) { this.a = a; }
        function isP(x) { return x instanceof P; }
        var n = 0;
        for (var i = 0; i < 4000; i++) n += isP(new P(i)) ? 1 : 0;
        for (var i = 0; i < 4000; i++) n += isP(i & 1 ? 'text' : (i & 2 ? null : 7)) ? 100 : 0;
        Object.defineProperty(P, Symbol.hasInstance, { value: function (x) { return typeof x === 'string'; } });
        for (var i = 0; i < 4000; i++) n += isP(i & 1 ? 'text' : new P(i)) ? 10000 : 0;
        String(n)
    ";
    for stress in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "20004000",
            "stress {stress}"
        );
    }
}

#[test]
fn a_read_of_proxies_and_objects_at_one_site_calls_the_trap_and_reads_the_objects() {
    let source = r"
        const log = [];
        const handler = { get(t, p, r) { if (p === 'tag') log.push(r === r0 ? 'r0' : 'r?'); return p in t ? t[p] * 10 : -1; } };
        const plainA = { tag: 1 }, plainB = { other: 0, tag: 2 };
        const t0 = { tag: 3 }, r0 = new Proxy(t0, handler);
        const r1 = new Proxy({ tag: 4 }, handler);
        function read(o) { return o.tag; }
        let h = 0;
        const mix = [plainA, r0, plainB, r1];
        for (let i = 0; i < 20000; i++) h = (h * 31 + read(mix[i & 3])) | 0;
        // The trap replaced, its body is another.
        handler.get = function (t, p) { return 7; };
        for (let i = 0; i < 2000; i++) h = (h * 31 + read(mix[i & 3])) | 0;
        // A proxy of another handler at the site.
        const other = new Proxy({ tag: 5 }, { get() { return 11; } });
        for (let i = 0; i < 2000; i++) h = (h * 31 + read(i & 1 ? other : mix[i & 3])) | 0;
        // A revoked one.
        const { proxy: gone, revoke } = Proxy.revocable({ tag: 6 }, handler);
        revoke();
        let threw = 'no';
        try { read(gone); } catch (e) { threw = e.constructor.name; }
        const out = [h, log.length, log.filter(x => x !== 'r0').length, threw, t0.tag].join(';');
        out
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "452133680;10000;5000;TypeError;3",
            "mode {mode}"
        );
        assert_eq!(
            engine.jit_counters().refused,
            0,
            "mode {mode}: a body was refused"
        );
    }
}

#[test]
fn a_programs_own_iterator_results_are_read_by_their_layout_and_every_other_result_by_get() {
    let source = r#"
        function run(make, n) {
            const it = { [Symbol.iterator]() { let i = 0; return { next() { return make(i++, n); } }; } };
            let sum = 0, steps = 0;
            try { for (const v of it) { sum += typeof v === "number" ? v : 1000; steps++; } } catch (e) { return e.constructor.name + ":" + steps; }
            return sum + ":" + steps;
        }
        const proto = { value: 7 };
        const out = [];
        for (let round = 0; round < 2; round++) {
            out.push(run((i, n) => ({ done: i >= n, value: i }), 3000));
            out.push(run((i, n) => i < 1500 ? { done: false, value: i } : { value: i, done: i >= n, extra: 1 }, 3000));
            out.push(run((i, n) => { const r = Object.create(proto); r.done = i >= n; return r; }, 3000));
            out.push(run((i, n) => ({ get done() { return i >= n; }, value: i }), 3000));
            out.push(run((i, n) => i < n ? { value: i } : { done: 1 }, 3000));
            out.push(run((i, n) => i < 2000 ? { done: false, value: i } : 5, 3000));
        }
        out.join(" ")
    "#;
    let once = "4498500:3000 4498500:3000 21000:3000 4498500:3000 4498500:3000 TypeError:2000";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            format!("{once} {once}"),
            "mode {mode}"
        );
    }
}

#[test]
fn objects_converted_by_a_walked_to_string_see_every_change_to_the_chain() {
    let source = r#"
        class Ty { constructor(n) { this.name = n; } toString() { return this.name; } }
        const a = new Ty("a"), b = new Ty("b");
        const own = { toString() { return "own"; } };
        const out = [];
        function both() { return "<" + a + "," + [a, b, own].join("|") + "," + own + ">"; }
        for (let i = 0; i < 300; i++) both();
        out.push(both());
        Ty.prototype.toString = function () { return "T" + this.name; };
        out.push(both());
        Ty.prototype.valueOf = function () { return 42; };
        out.push(both());
        delete Ty.prototype.valueOf;
        Ty.prototype[Symbol.toPrimitive] = function (hint) { return hint; };
        out.push(both());
        delete Ty.prototype[Symbol.toPrimitive];
        Object.defineProperty(Ty.prototype, "toString", { get() { return () => "got"; }, configurable: true });
        out.push(both());
        Object.defineProperty(Ty.prototype, "toString", { value() { return {}; }, configurable: true, writable: true });
        try { out.push(both()); } catch (e) { out.push(e.constructor.name); }
        const bare = Object.create(null); bare.toString = () => "bare";
        out.push("" + bare);
        out.join(" / ")
    "#;
    let expected = "<a,a|b|own,own> / <Ta,Ta|Tb|own,own> / <42,Ta|Tb|own,own> / <default,string|string|own,own> / <got,got|got|own,own> / TypeError / bare";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_string_joined_with_an_object_calls_its_to_string_once_from_compiled_code() {
    let source = r#"
        let calls = 0;
        class Ty { constructor(n) { this.name = n; } toString() { calls++; return this.name; } }
        const cases = [new Ty("a"), new Ty(5), new Ty(Symbol("s")), new Ty({}), 7, null, undefined, "s", new Ty("z")];
        cases[8].valueOf = function () { return "own"; };
        const thrower = { toString() { throw new RangeError("from toString"); } };
        function left(x) { return "<" + x; }
        function right(x) { return x + ">"; }
        let h = 0, out = [];
        for (let r = 0; r < 2000; r++) {
          for (const x of cases) {
            for (const f of [left, right]) {
              let v;
              try { v = f(x); } catch (e) { v = e.constructor.name; }
              if (r === 0) out.push(v);
              for (let i = 0; i < v.length; i++) h = (h * 31 + v.charCodeAt(i)) | 0;
            }
          }
          try { left(thrower); } catch (e) { if (r === 0) out.push(e.constructor.name + ":" + e.message); }
        }
        [h, calls, out.join(",")].join(";")
    "#;
    let expected = "-125687808;16000;<a,a>,<5,5>,TypeError,TypeError,TypeError,TypeError,<7,7>,<null,null>,<undefined,undefined>,<s,s>,<own,own>,RangeError:from toString";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn an_array_of_objects_joins_through_their_to_string_in_order() {
    let source = r##"
        let log = [];
        class Ty { constructor(n) { this.name = n; } toString() { log.push(this.name); return this.name; } }
        function check() {
          const out = [];
          const a = [new Ty("a"), null, new Ty("b"), undefined, 3, "s", new Ty("c")];
          out.push(a.join(), a.join("-"), a.join(""), "<" + a + ">", String(a), a.toString());
          const sep = { toString() { log.push("sep"); return "+"; } };
          out.push(a.join(sep));
          const b = [new Ty("x"), { toString() { b[2] = "changed"; b.length = 3; b.push("late"); return "y"; } }, new Ty("z"), new Ty("w")];
          out.push(b.join("|"));
          const t = [new Ty("p"), { toString() { throw new RangeError("stop"); } }, new Ty("q")];
          try { out.push(t.join()); } catch (e) { out.push(e.constructor.name + ":" + e.message); }
          const c = [new Ty("m")]; c.push(c);
          out.push(c.join("/"));
          const long = []; for (let i = 0; i < 300; i++) long.push(i % 100 === 0 ? new Ty("L" + i) : i);
          out.push(long.join("").length);
          const own = [new Ty("o")]; own.join = function () { return "own"; };
          out.push("" + own);
          const holey = [new Ty("h"), , new Ty("i")];
          out.push(holey.join("_"));
          return out.join(";");
        }
        const first = check(); const calls = log.join(",");
        let same = true;
        for (let r = 0; r < 200; r++) { log = []; if (check() !== first) same = false; }
        const saved = Array.prototype.join;
        Array.prototype.join = function () { return "replaced:" + this.length; };
        const replaced = "" + [new Ty("r")] + "," + [1, 2].toString();
        Array.prototype.join = saved;
        [first, calls, same, replaced, "" + [new Ty("back")]].join("#")
    "##;
    let expected = "a,,b,,3,s,c;a--b--3-s-c;ab3sc;<a,,b,,3,s,c>;a,,b,,3,s,c;a,,b,,3,s,c;a++b++3+s+c;x|y|changed|late;RangeError:stop;m/;793;own;h__i\
        #a,b,c,a,b,c,a,b,c,a,b,c,a,b,c,a,b,c,sep,a,b,c,x,p,m,L0,L100,L200,h,i#true#replaced:1,replaced:2#back";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_visitor_dispatches_by_joined_names_through_call_and_in() {
    // A visitor's three ways out of compiled code, then each meeting what it did not learn.
    let body = r#"
class Node { visit(visitor) { let f = visitor["visit" + this.constructor.name]; if (!f) return "none:" + this.constructor.name; let r = f.call(visitor, this); if ("returnValue" in visitor) r = visitor.returnValue; return r; } }
class A extends Node { constructor(k) { super(); this.k = k; } }
class B extends Node { constructor(k) { super(); this.k = k; } }
class C extends Node { constructor(k) { super(); this.k = k; } }
class Z extends Node {}
class V { visitA(n) { return n.k + 1; } visitB(n) { return n.k * 2; } visitC(n) { return n.k - 3; } }
class W extends V { constructor() { super(); this.returnValue = 7; } }
var nodes = [new A(1), new B(2), new C(3), new A(4)];
var v = new V(), w = new W();
function warm() { var s = 0; for (var j = 0; j < nodes.length; j++) s += nodes[j].visit((j & 1) ? v : w); return s; }
"#;
    let ask = r#"var out = [warm(), new Z().visit(v)];
V.prototype.returnValue = 11; out.push(warm());
delete V.prototype.returnValue; out.push(warm());
var odd = new V(); odd.visitB = 5; try { new B(1).visit(odd); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
var saved = Function.prototype.call; Function.prototype.call = function (t, n) { return "patched"; }; out.push(new A(1).visit(v)); Function.prototype.call = saved;
var proxied = new Proxy(v, { has(t, k) { return k === "returnValue"; }, get(t, k) { return k === "returnValue" ? 99 : t[k]; } });
out.push(new A(1).visit(proxied));
out.join(" ")"#;
    let expected = "23 none:Z 36 23 true patched 99";
    assert_eq!(hot(body, ask), expected);
    let source = format!("{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
    assert_eq!(run_under_stress(&source), expected);
}

#[test]
fn a_derived_class_is_constructed_in_place_through_its_supers() {
    // `new` of a derived class inlined with its `super()`s, over every edge a derived constructor
    // has.
    for (fixture, expected) in [
        (
            include_str!("data/derived-construct.js"),
            "31551390 / a=3,f=7,g=4,kind=Dot,name=n,origin=4|Dot / kind=Leaf2,origin=4|Leaf2 / kind=WithField,origin=1,z=5|WithField / fx=4,own=3|FromFn / a=3,f=7,g=4,kind=Dot,name=n,origin=NaN|Dot / a=a,f=7,g=a1,kind=Dot,name=n,origin=4|Dot / ReferenceError / replaced=true|Object / TypeError / ReferenceError / ReferenceError / get=fn,kind=Arrow,origin=8|Arrow / 8 / kind=Priv,origin=1,q=3|Priv / caught=true,kind=Tried,origin=99|Tried / Error / kind=Sup,origin=3,t=N3|Sup / fx=11,own=10|Leaf",
        ),
        (
            include_str!("data/derived-deopt.js"),
            "m=20,nt=D2,v=18,w=19,y=2|D2 / m=23,nt=L2,v=21,w=22,y=2|L2 / 24 / m=NaN,nt=D2,v=NaN,w=NaN,y=2|D2 / m=6.5,nt=L2,v=4.5,w=5.5,y=2|L2 / NaN / valueOf / m=17,nt=D2,v=15,w=16,y=2|D2",
        ),
    ] {
        let source = format!("{fixture}\nderivedResult");
        assert_eq!(run(&source), expected);
        assert_eq!(run_under_stress(&source), expected);
        assert_eq!(run_while_deoptimizing(&source), expected);
    }
}

#[test]
fn a_known_layout_takes_its_own_case_at_a_polymorphic_store() {
    // A base constructor inlined per subclass stores to a known layout, guarded by the prototypes'
    // generation.
    let source = r#"
var log = [];
class Base { constructor(o) { this.origin = o; this.k = 1; } }
class A extends Base {} class B extends Base {} class C extends Base {} class D extends Base { constructor(o) { super(o); this.d = 2; } }
function mk(i) { var a = new A(i), b = new B(i), c = new C(i), d = new D(i); return a.origin + b.origin + c.origin + d.origin + d.d + a.k; }
var s = 0; for (var i = 0; i < 3000; i++) s += mk(i);
log.push(s);
Object.defineProperty(Base.prototype, "origin", { set(v) { log.push("set " + v); this._o = v; }, get() { return this._o * 10; }, configurable: true });
log.push(mk(3));
delete Base.prototype.origin;
log.push(mk(4));
Object.defineProperty(A.prototype, "k", { set(v) { log.push("k " + v); }, configurable: true });
log.push(mk(5));
log.join(" ")
"#;
    let expected = "18003000 set 3 set 3 set 3 set 3 123 19 k 1 NaN";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_keyed_read_that_met_every_kind_reads_each_by_its_own() {
    // `o[i]` at one site over every kind of receiver, the engine taking every non-element case.
    let source = r#"
function read(o, i) { return o[i]; }
var kinds = [new Int8Array([-5, 7]), new Uint8Array([250, 3]), new Uint8ClampedArray([255, 9]), new Int16Array([-30000, 12]),
  new Uint16Array([65000, 4]), new Int32Array([-2000000000, 5]), new Uint32Array([4000000000, 6]), new Float32Array([1.5, -0.25]),
  new Float64Array([NaN, -0]), [1, 2], [3.5, , 7], { 0: "a", 1: "b" }, "xy", new Proxy([8, 9], {})];
Array.prototype[1] = "inherited";
var out = [];
for (var r = 0; r < 200; r++) for (var k = 0; k < kinds.length; k++) {
  var v0 = read(kinds[k], 0), v1 = read(kinds[k], 1), v5 = read(kinds[k], 5), vm = read(kinds[k], -1), vs = read(kinds[k], "length");
  if (r === 199) out.push([v0, v1, v5, vm, vs].map(x => Object.is(x, -0) ? "-0" : String(x)).join(","));
}
var sub = new Uint32Array(8).subarray(2, 4); sub[0] = 4294967295;
out.push(read(sub, 0), read(sub, 1), read(sub, 2));
delete Array.prototype[1];
out.join(" | ")
"#;
    let expected = "-5,7,undefined,undefined,2 | 250,3,undefined,undefined,2 | 255,9,undefined,undefined,2 | \
-30000,12,undefined,undefined,2 | 65000,4,undefined,undefined,2 | -2000000000,5,undefined,undefined,2 | \
4000000000,6,undefined,undefined,2 | 1.5,-0.25,undefined,undefined,2 | NaN,-0,undefined,undefined,2 | \
1,2,undefined,undefined,2 | 3.5,inherited,undefined,undefined,3 | a,b,undefined,undefined,undefined | \
x,y,undefined,undefined,2 | 8,9,undefined,undefined,2 | 4294967295 | 0 | ";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_keyed_write_that_met_every_kind_writes_each_by_its_own() {
    // `o[i] = v` at one site over every kind of receiver, in-place writes for present elements.
    let source = r#"
function write(o, i, v) { o[i] = v; }
function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i] | 0; return s; }
var calls = 0, last;
var guarded = Object.create(Array.prototype, { 1: { set(v) { calls++; last = v; }, get() { return "proto"; } } });
var holey = [0, , 0]; Object.setPrototypeOf(holey, guarded);
var kinds = [new Int8Array(3), new Uint8Array(3), new Uint8ClampedArray(3), new Int16Array(3), new Uint16Array(3), new Int32Array(3),
  new Uint32Array(3), new Float32Array(3), new Float64Array(3), [0, 0, 0], holey, { 0: 0, 1: 0, 2: 0 }, Object.freeze([0, 0, 0]),
  new Proxy([0, 0, 0], { set(t, k, v) { t[k] = v === 1e10 ? "big" : v; return true; } }),
  new Uint8Array(new ArrayBuffer(4).transferToImmutable()), "str"];
var values = [300, -129, 1e10, -1.5, 2.5, 70000.75, NaN, -0, "7", 4294967295, 1.5e-45, 255.5, -3.5];
var out = [];
for (var r = 0; r < 60; r++) for (var k = 0; k < kinds.length; k++) {
  var v = values[(r + k) % values.length];
  write(kinds[k], 0, v); write(kinds[k], 1, values[(r * 3 + k) % values.length]); write(kinds[k], 2, r); write(kinds[k], 3, v);
  write(kinds[k], -1, v); write(kinds[k], "x", r);
  if (r >= 58) {
    var row = "";
    for (var i = 0; i < 4; i++) { var x = kinds[k][i]; row += (Object.is(x, -0) ? "-0" : String(x)) + ","; }
    out.push(row + String(kinds[k][-1]) + "," + String(kinds[k].x));
  }
}
out.push("setter " + calls + " " + last);
var ints = [1, 2, 3, 4];
for (var j = 0; j < 3000; j++) { write(ints, j & 3, j & 7); sum(ints); }
write(ints, 2, 0.5); out.push(sum(ints) + " " + ints.join(","));
var sub = new Float64Array(8).subarray(3, 5); write(sub, 1, 9.25); write(sub, 2, 1); out.push(sub.join(","));
out.join(" | ")
"#;
    let expected = "0,112,58,undefined,undefined,58 | 0,0,58,undefined,undefined,58 | \
7,0,58,undefined,undefined,58 | -1,7,58,undefined,undefined,58 | \
0,65535,58,undefined,undefined,58 | 255,0,58,undefined,undefined,58 | \
4294967293,255,58,undefined,undefined,58 | 300,-3.5,58,undefined,undefined,58 | \
-129,300,58,undefined,undefined,58 | 10000000000,-129,58,10000000000,10000000000,58 | \
-1.5,proto,58,-1.5,-1.5,58 | 2.5,-1.5,58,2.5,2.5,58 | \
0,0,0,undefined,undefined,undefined | NaN,70000.75,58,NaN,NaN,58 | 0,0,0,0,undefined,58 | \
s,t,r,undefined,undefined,undefined | 0,7,59,undefined,undefined,59 | \
7,255,59,undefined,undefined,59 | 255,0,59,undefined,undefined,59 | \
0,255,59,undefined,undefined,59 | 255,65533,59,undefined,undefined,59 | \
-3,300,59,undefined,undefined,59 | 300,4294967167,59,undefined,undefined,59 | \
-129,10000000000,59,undefined,undefined,59 | 10000000000,-1.5,59,undefined,undefined,59 | \
-1.5,2.5,59,-1.5,-1.5,59 | 2.5,proto,59,2.5,2.5,59 | \
70000.75,NaN,59,70000.75,70000.75,59 | 0,0,0,undefined,undefined,undefined | \
-0,7,59,-0,0,59 | 0,0,0,0,undefined,59 | s,t,r,undefined,undefined,undefined | \
setter 60 70000.75 | 16 4,5,0.5,7 | 0,9.25";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_typed_write_leaves_an_immutable_buffer_alone() {
    // A site that learned a writable `Uint8Array` meets one over an immutable buffer.
    let source = r#"
var fixed = new Uint8Array(new ArrayBuffer(8).transferToImmutable()), open = new Uint8Array(8);
function w(a, i, v) { a[i] = v; }
for (var k = 0; k < 20000; k++) w(open, 0, 5);
w(fixed, 0, 7);
for (var k = 0; k < 20000; k++) { w(open, 1, k & 255); w(fixed, 1, 9); }
fixed[0] + " " + fixed[1] + " " + open[1]
"#;
    let expected = "0 0 31";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn generic_bodies_keep_the_layouts_they_make() {
    let source = r#"
function* lines(items) {
  for (let round = 0; ; round++) {
    let text = "";
    for (const item of items) text += item.kind === "n" ? item.value : "-";
    yield { kind: "output", string: text + round };
  }
}
var it = lines([{ kind: "n", value: 1 }, { kind: "s" }, { kind: "n", value: 2 }]);
var seen = 0, last;
for (var i = 0; i < 3000; i++) { var got = it.next().value; if (got && got.kind === "output") { seen++; last = got.string; } }
seen + " " + last
"#;
    for (gc, calls) in [(false, 7), (true, 7), (true, 1)] {
        let mut engine = Engine::new();
        engine.stress_jit(calls);
        engine.stress_generic();
        if gc {
            engine.stress_gc(1);
        }
        let answer = engine.eval_to_string(source).expect("the generator runs");
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "3000 1-22999",
            "collections {gc}, compiled after {calls}"
        );
    }
}

#[test]
fn an_object_a_generator_yields_is_made() {
    // The object `yield` hands out, named only by the stop's frame, must still be made.
    let source = r#"
function* lines(items) {
  for (let round = 0; ; round++) {
    let text = "";
    for (const item of items) text += item.kind === "n" ? item.value : "-";
    yield { kind: "output", string: text + round };
  }
}
var it = lines([{ kind: "n", value: 1 }, { kind: "s" }, { kind: "n", value: 2 }]);
var seen = 0, last;
for (var i = 0; i < 5000; i++) { var got = it.next().value; if (got && got.kind === "output") { seen++; last = got.string; } }
seen + " " + last
"#;
    let expected = "5000 1-24999";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_getter_each_class_defines_is_written_out_for_each_layout() {
    // Per-layout inlined getters behind layout tests, then a new class, a throw and a redefinition.
    let source = r#"
var log = [];
class Sphere { #m; #r; constructor(m, r) { this.#m = m; this.#r = r; } get material() { return this.#m; } get radius() { return this.#r * 2; } }
class Plane { #m; constructor(m) { this.#m = m; this.d = 1; } get material() { return this.#m + "!"; } get radius() { return this.d > 5 ? this.d : -this.d; } }
class Box { get material() { if (this.boom) throw new Error("boom " + this.boom); return 7; } get radius() { return 0.5; } }
function mat(s) { return s.material; }
function rad(s) { var r = s.radius; return r; }
function sum(s) { return s.radius + 1; }
var shapes = [new Sphere("a", 1), new Plane("b"), new Sphere(3, 2.5), new Plane(4)];
var acc = 0, text = "";
for (var i = 0; i < 20000; i++) { var s = shapes[i & 3]; var m = mat(s); if (typeof m === "number") acc += m; else text = m; acc += rad(s) + sum(s); }
log.push(acc, text);
// a third layout
var box = new Box(); log.push(mat(box), rad(box), sum(box));
for (var i = 0; i < 5000; i++) { acc += rad(shapes[i & 3]) + rad(box); }
log.push(acc);
// a getter that throws, caught by the caller
box.boom = "x"; try { mat(box); } catch (e) { log.push(e.message); }
// the getter redefined on the prototype
Object.defineProperty(Sphere.prototype, "material", { get() { return "new"; }, configurable: true });
log.push(mat(shapes[0]), mat(shapes[1]));
// a getter whose answer changes kind (deopt inside the inlined body)
shapes[1].d = 1e300; log.push(rad(shapes[1]), sum(shapes[1]));
shapes[3].d = "s"; log.push(rad(shapes[3]), sum(shapes[3]));
for (var i = 0; i < 3000; i++) acc += typeof rad(shapes[i & 3]) === "number" ? 1 : 2;
log.push(acc);
log.join(" | ")
"#;
    let expected = "85000 | 4! | 7 | 0.5 | 1.5 | 93750 | boom x | new | b! | 1e+300 | 1e+300 | NaN | NaN | 96750";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_body_built_for_its_one_function_leaves_when_another_enters() {
    // A class factory run twice enters code built for the first class, which must leave.
    let source = r#"
var log = [];
function makeVec(scale) {
  const unit = scale * 2;
  return class Vec {
    #x; #y;
    constructor(x, y) { this.#x = x; this.#y = y; }
    add(o) { return new Vec(this.#x + o.#x, this.#y + o.#y); }
    len() { return this.#x * unit + this.#y; }
    static of(v) { return new Vec(v, v); }
    brand(o) { try { return o.#x; } catch (e) { return e.constructor.name; } }
  };
}
var A = makeVec(1);
var a = new A(1, 2), s = 0;
for (var i = 0; i < 20000; i++) { a = a.add(A.of(1)); s += a.len() % 7; }
log.push(s, a.len());
// a second evaluation, the same bodies, other closures and other private names
var B = makeVec(10);
var b = new B(3, 4);
log.push(b.len(), b.add(B.of(2)).len(), a.brand(b), b.brand(a), a.brand(a));
for (var i = 0; i < 20000; i++) { b = b.add(B.of(1)); a = a.add(A.of(1)); s += b.len() % 5 + a.len() % 3; }
log.push(s, a.len(), b.len());
// the same method body called with a receiver of the other class
try { A.prototype.add.call(b, a); } catch (e) { log.push(e.constructor.name); }
log.join(" | ")
"#;
    let expected = "59997 | 60004 | 64 | 106 | TypeError | TypeError | 20001 | 119997 | 120004 | 420064 | TypeError";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_class_whose_constructor_is_supplied_is_not_run_by_a_call() {
    // `Derived()` without `new` from compiled code must throw before running the parent.
    let source = r#"
var calls = 0;
class Base { constructor() { calls++; } }
class Derived extends Base {}
new Derived();
function f() { Derived(); }
var out = [];
for (var i = 0; i < 3; i++) { try { f(); out.push("none"); } catch (e) { out.push(e.constructor.name); } }
out.push(calls);
out.join(" ")
"#;
    let expected = "TypeError TypeError TypeError 1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_for_of_over_an_array_is_stepped_in_the_code() {
    // An intact array iterator stepped in compiled code, then everything that is not that.
    let source = r#"
var log = [];
function sum(a) { var s = 0; for (const x of a) s += x; return s; }
function firstOver(a, n) { for (const x of a) { if (x > n) return x; } return -1; }
function mutate(a) { var out = []; for (const x of a) { out.push(x); if (x === 2) a.push(9); if (x === 9) a.length = 0; } return out.join(","); }
function strs(s) { var n = ""; for (const c of s) n += c + "."; return n; }
function thrower(a) { var n = 0; try { for (const x of a) { n += x; if (x === 3) throw new Error("t" + n); } } catch (e) { return e.message; } return n; }
var big = []; for (var i = 0; i < 100; i++) big.push(i);
var t = 0;
for (var r = 0; r < 3000; r++) { t += sum(big); t += firstOver(big, r % 100); }
log.push(t, mutate([1, 2, 3]), strs("abc"), thrower([1, 2, 3, 4]));
log.push(sum([1, , 3]), sum(new Int32Array([4, 5])), sum(new Map([[1, 1]]).keys()));
Array.prototype[1] = 100; log.push(sum([1, , 3])); delete Array.prototype[1];
function* gen() { yield 1; yield 2; } log.push(sum(gen()));
log.push(sum({ [Symbol.iterator]() { var i = 0; return { next() { return i < 3 ? { value: i++, done: false } : { done: true }; } }; } }));
var doubles = [0.5, 1.5, 2.5]; log.push(sum(doubles));
var saved = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 42; }; log.push(sum([1, 2, 3])); Array.prototype[Symbol.iterator] = saved;
var proto = Object.getPrototypeOf([][Symbol.iterator]()); var savedNext = proto.next;
proto.next = function () { var r = savedNext.call(this); if (!r.done) r.value *= 10; return r; }; log.push(sum([1, 2, 3])); proto.next = savedNext;
log.push(sum(big), firstOver(big, 50));
var sparse = []; sparse[5] = 1; log.push(sum(sparse.fill(2, 0, 5)));
log.join(" | ")
"#;
    let expected = "14998470 | 1,2,3,9 | a.b.c. | t6 | NaN | 9 | 1 | 104 | 3 | 3 | 4.5 | 42 | 60 | 4950 | 51 | 11";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_collections_lookups_and_writes_are_done_in_the_code() {
    // Compiled map and set operations, and everything that must take them off that way.
    let source = r#"
var log = [];
class Counted extends Map {}
function hot(m, s, n) {
  var acc = 0;
  for (var i = 0; i < n; i++) {
    var k = i & 15;
    m.set(k, (m.get(k) | 0) + 1);
    if (!s.has(k)) s.add(k);
    if (m.has(k + 100)) acc -= 1000;
    acc += m.size + s.size;
    if ((i & 63) === 0) m.delete(k);
  }
  return acc;
}
var total = 0;
for (var r = 0; r < 300; r++) total += hot(new Map(), new Set(), 100 + r % 7);
log.push(total, hot(new Counted([[1, 2]]), new Set([1]), 50));
var threw = 0;
try { hot(new Set(), new Set(), 3); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
try { hot(new Map(), new Map(), 3); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
try { hot(Object.create(Map.prototype), new Set(), 3); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
log.push(threw);
var saved = Map.prototype.get;
Map.prototype.get = function () { return 5; };
log.push(hot(new Map(), new Set(), 40));
Map.prototype.get = saved;
var size = Object.getOwnPropertyDescriptor(Set.prototype, "size");
Object.defineProperty(Set.prototype, "size", { get() { return 1000; }, configurable: true });
log.push(hot(new Map(), new Set(), 40));
Object.defineProperty(Set.prototype, "size", size);
log.push(hot(new Map(), new Set(), 40), new Map().set(-0, 1).set(NaN, 2).get(0), new Set().add(1).add(1).size);
log.join(" | ")
"#;
    let expected = "907704 | 1347 | 3 | 1025 | 40505 | 1025 | 1 | 1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn reads_under_layouts_that_share_a_slot_check_once_and_leave_for_any_other() {
    // Two layouts sharing slots are checked once, and every other shape takes the other way.
    let source = r#"
function P(extra) { this.pos = 0; this.input = "ab cd ef"; this.end = 0; if (extra) this.extra = 1; }
function step(p) {
  var n = 0;
  while (p.pos < p.input.length) {
    if (p.input.charCodeAt(p.pos) === 32) n += 10;
    p.end = p.pos;
    p.pos++;
    n += p.end;
  }
  return n;
}
function grow(p) { p.late = 1; return 0; }
function mixed(p) { var a = p.pos + p.end; grow(p); p.end = 3; return a + p.pos + p.end + (p.late | 0); }
var total = 0;
for (var r = 0; r < 300; r++) { total += step(new P(r & 1)); total += mixed(new P(r & 2)); }
var q = new P(0); q.other = 5; total += step(q);
var odd = { input: "x y", end: 0, pos: 0 }; total += step(odd);
var gone = new P(1); delete gone.extra; total += step(gone) + mixed(gone);
[total, q.end, odd.end, gone.late].join(" ")
"#;
    let expected = "15736 7 2 1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_literal_string_compared_is_told_apart_by_its_bits_and_only_a_built_string_by_its_units() {
    // `x === "Identifier"` against every kind of `x`, canonical strings compared by identity.
    let source = r#"
function kind(x) {
  if (x === "Identifier") return 1;
  if (x !== "Literal") return typeof x === "string" ? 2 : 3;
  return 4;
}
var parts = ["Ident", "ifier"], values = [];
for (var i = 0; i < 400; i++) {
  var joined = parts[0] + parts[i & 1 ? 1 : 1];
  values.push(kind("Identifier") + kind("Literal") * 10 + kind(joined) * 100 + kind("Lit" + "eral".slice(i & 1)) * 1000);
}
var others = [kind(1), kind(null), kind(undefined), kind({}), kind(new String("Identifier")), kind("Identifie"), kind(["Identifier"] + ""), kind(Symbol.iterator)];
[values[0], values[1], values[399], others.join(",")].join(" ")
"#;
    let expected = "4141 2141 2141 3,3,3,3,3,2,1,3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_body_whose_constants_are_written_under_its_own_call_leaves_right_after_that_call() {
    // Constants written by a call under the body make its frame leave right after that call.
    // Answers are the interpreter's.
    let source = r#"
function f(x) { return x + 1; }
function g(x) { return x * 2; }
function swap() { f = g; return 0; }
function loop(n, when) {
  var s = 0;
  for (var i = 0; i < n; i++) {
    s += f(i);
    if (i === when) s += swap();
    s += f(i);
  }
  return s;
}
function inner(i, when) { var a = f(i); if (i === when) swap(); return a + f(i); }
function outer(n, when) { var s = 0; for (var i = 0; i < n; i++) s += inner(i, when) + f(i); return s; }
var Point = function (x) { this.x = x; };
Point.prototype.get = function () { return this.x; };
function viaProto(ps, when) {
  var s = 0;
  for (var i = 0; i < ps.length; i++) {
    s += ps[i].get();
    if (i === when) Point.prototype.get = function () { return -this.x; };
    s += ps[i].get();
  }
  return s;
}
var warm = 0;
for (var r = 0; r < 300; r++) warm += loop(100, -1) + outer(20, -1);
var ps = []; for (var k = 0; k < 50; k++) ps.push(new Point(k));
for (var r = 0; r < 300; r++) warm += viaProto(ps, -1);
var hit = [loop(100, 50), outer(20, 10), loop(10, -1), viaProto(ps, 25), viaProto(ps, -1)];
f = function (x) { return x - 1; };
hit.push(loop(10, -1), outer(5, -1));
warm + " " + hit.join(",")
"#;
    let expected = "3954000 17401,1140,180,-1200,-2450,70,15";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_typed_array_held_as_a_constant_is_read_where_its_window_was_until_the_window_moves() {
    // Views held as constants seeing their buffer transferred, resized and replaced.
    let source = r#"
var heap = new Int32Array(64);
var u8 = new Uint8Array(heap.buffer);
function sum(n) { var s = 0; for (var i = 0; i < n; i++) s = (s + heap[i & 63] + u8[i & 255]) | 0; return s; }
function put(n) { for (var i = 0; i < n; i++) heap[i & 63] = (heap[i & 63] + i) | 0; return heap.length; }
for (var i = 0; i < 64; i++) heap[i] = i * 3;
var total = 0;
for (var r = 0; r < 300; r++) total = (total + sum(200) + put(70)) | 0;
var moved = heap.buffer.transfer(512);
var after = [sum(10), put(3), heap.length, u8.length].join(",");
heap = new Int32Array(new ArrayBuffer(256)); u8 = new Uint8Array(heap.buffer);
for (var i = 0; i < 64; i++) heap[i] = 1;
var again = sum(100) + put(5);
var rab = new ArrayBuffer(16, { maxByteLength: 64 }), rv = new Int32Array(rab);
function rsum() { var s = 0; for (var i = 0; i < rv.length; i++) s += rv[i]; return s * 100 + rv.length; }
for (var i = 0; i < 300; i++) rsum();
rv[0] = 5; var r1 = rsum(); rab.resize(32); rv[7] = 2; var r2 = rsum(); rab.resize(8); var r3 = rsum();
[total, after, again, r1, r2, r3, moved.byteLength].join(" ")
"#;
    let expected = "351744930 0,0,0,0 189 504 708 502 512";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_data_views_reads_and_writes_are_done_in_the_code_in_either_byte_order() {
    // Every `DataView` kind read and written, with bad offsets, receivers and detached buffers.
    let source = r#"
var buf = new ArrayBuffer(64), dv = new DataView(buf, 8, 40);
var kinds = ["Int8", "Uint8", "Int16", "Uint16", "Int32", "Uint32", "Float32", "Float64"];
function roundTrip(i, flag) {
  var s = 0;
  dv.setInt8(i & 31, -3 - i); s += dv.getInt8(i & 31);
  dv.setUint8(1, 250 + i); s += dv.getUint8(1);
  dv.setInt16(2, -1234 - i, flag); s += dv.getInt16(2, flag) + dv.getInt16(2);
  dv.setUint16(4, 60000 + i, true); s += dv.getUint16(4, true) + dv.getUint16(4, false);
  dv.setInt32(6, -123456789 + i); s += dv.getInt32(6) + dv.getInt32(6, true);
  dv.setUint32(10, 4000000000 + i, flag); s += dv.getUint32(10, flag);
  dv.setFloat32(14, 1.5 + i, flag); s += dv.getFloat32(14, flag);
  dv.setFloat64(18, Math.PI * i, !flag); s += dv.getFloat64(18, !flag) + dv.byteLength;
  return s;
}
var total = 0;
for (var i = 0; i < 400; i++) total += roundTrip(i, (i & 3) === 0);
var bytes = Array.from(new Uint8Array(buf)).join(",");
function tryIt(f) { try { return String(f()); } catch (e) { return e.constructor.name; } }
function read(v, at, little) { return v.getFloat64(at, little); }
function write(v, at, x) { v.setInt16(at, x, 1); return v.getInt16(at, "yes"); }
for (var i = 0; i < 300; i++) { read(dv, i & 15, i & 1); write(dv, i & 7, i); }
var log = [];
var obj = { valueOf() { log.push("valueOf"); return 7; } };
var odd = [
  tryIt(() => read(dv, -1)), tryIt(() => read(dv, 33)), tryIt(() => read(dv, 32)), tryIt(() => read(dv, 1.5, true)),
  tryIt(() => read(dv, NaN)), tryIt(() => read(dv, 2 ** 40)), tryIt(() => read({}, 0)), tryIt(() => read(new Uint8Array(8), 0)),
  tryIt(() => write(dv, 3, obj)), tryIt(() => write(dv, 39, 5)), tryIt(() => write(dv, 38, 5)), tryIt(() => write(dv, 0, "12")),
  log.join("+")
];
var rab = new ArrayBuffer(16, { maxByteLength: 64 }), track = new DataView(rab);
function sizes() { return track.byteLength + track.getUint8(track.byteLength - 1); }
for (var i = 0; i < 300; i++) sizes();
track.setUint8(15, 9); var r1 = sizes(); rab.resize(40); track.setUint8(39, 4); var r2 = sizes();
var moved = buf.transfer(128);
var dead = [tryIt(() => read(dv, 0)), tryIt(() => write(dv, 0, 1)), tryIt(() => dv.byteLength), tryIt(() => sizes())];
[total, bytes, odd.join("|"), r1, r2, dead.join("|"), moved.byteLength].join(" ")
"#;
    let expected = "1671872275839.0942 0,0,0,0,0,0,0,0,125,137,249,159,239,235,248,164,52,122,238,107,41,143,67,200,64,0,36,33,43,92,251,149,147,64,131,130,129,128,127,126,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0 RangeError|RangeError|0|4.219554981726856e-303|3.1933296201662047e-115|RangeError|TypeError|TypeError|7|RangeError|5|12|valueOf 25 44 TypeError|TypeError|0|44 128";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_yield_star_reads_its_inner_answers_as_the_specification_does() {
    let source = concat!(
        include_str!("data/yield-star-results.js"),
        "\nyieldStarResult"
    );
    let want =
        r#"0 1 2 =g3 | 1 2 =3 | =7 | 5 =6 | 11 =12 | {"value":42,"done":true} | {"done":true} | x"#;
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        want,
        "interpreter"
    );
}

#[test]
fn a_yield_star_and_a_for_await_run_in_the_code_with_every_way_out() {
    // `yield*` over generators and arrays, and `for await` over every kind of source.
    let source = r#"
var log = [];
function* leaf(n, tag) { try { for (let i = 0; i < n; i++) { let got = yield i; if (got !== undefined) log.push(tag + ":" + got); } return tag + "-done"; } finally { log.push(tag + "-fin"); } }
function* mid(n) { const a = yield* leaf(n, "a"); log.push(a); const b = yield* [10, 20]; log.push(String(b)); return yield* leaf(n, "b"); }
function sumOf(gen) { let s = 0; for (const x of gen) s += x; return s; }
let total = 0;
for (let r = 0; r < 300; r++) total += sumOf(mid(3));
const g = mid(2); g.next(); g.next("x"); const early = g.return(99); const thrown = (() => { const h = mid(2); h.next(); try { h.throw(new Error("boom")); } catch (e) { return e.message; } })();
const sent = (() => { const h = mid(1); h.next(); return [h.next("s1").value, h.next("s2").value, h.next("s3").value].join(","); })();
async function* agen(n) { try { for (let i = 0; i < n; i++) yield i; } finally { log.push("agen-fin"); } }
const plain = { [Symbol.asyncIterator]() { let i = 0; return { next() { return Promise.resolve({ value: i, done: i++ >= 3 }); } }; } };
const noReturn = { [Symbol.asyncIterator]() { return { next() { return { value: 1, done: false }; } }; } };
async function consume(n) {
  let s = 0;
  for await (const x of agen(n)) { s += x; if (x === 5) break; }
  for await (const x of plain) s += x * 10;
  for await (const x of [1, Promise.resolve(2), 3]) s += x * 100;
  for await (const x of noReturn) { s += 1000; break; }
  try { for await (const x of agen(3)) { if (x === 1) throw new Error("inside"); } } catch (e) { s += e.message.length; }
  return s;
}
(async () => {
  let t = 0;
  for (let r = 0; r < 200; r++) t += await consume(r % 9);
  log.push("async:" + t);
})().then(() => {
  const counts = {};
  for (const entry of log) counts[entry] = (counts[entry] || 0) + 1;
  globalThis.answer = [total, JSON.stringify(early), thrown, sent, JSON.stringify(counts)].join(" | ");
});
"#;
    let expected = r#"10800 | {"value":99,"done":true} | boom | 10,20,0 | {"a-fin":303,"a-done":301,"undefined":301,"b-fin":300,"a:x":1,"a:s1":1,"agen-fin":400,"async:328630":1}"#;
    for (after, collect) in [(7, false), (7, true), (1, false)] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        if collect {
            engine.stress_gc(1);
        }
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        let answer = engine.eval_to_string("answer").map_or_else(
            |error| format!("!! {error}"),
            |text| text.trim_matches(['"', '\'']).to_string(),
        );
        assert_eq!(
            answer, expected,
            "compiled after {after} calls, collecting {collect}"
        );
    }
}

#[test]
fn a_spread_opens_its_array_once_and_a_finished_loop_closes_nothing() {
    // Spreads and destructuring open their arrays in compiled code, honoring a replaced iterator.
    let source = r#"
function f(a, b, c) { return a * 100 + b * 10 + (c | 0); }
function spread(arr) { return f(...arr) + [...arr, 7].length; }
function destr(arr) { var [p, q = 5, ...rest] = arr; return p + q + rest.length; }
function early(arr) { for (const x of arr) { if (x > 1) break; } return arr.length; }
var s = 0;
for (var i = 0; i < 5000; i++) { s += spread([1, 2, i & 3]) + destr([i, , 3, 4]) + early([0, 1, 2, 3]); }
var saved = Array.prototype[Symbol.iterator];
var calls = 0; Array.prototype[Symbol.iterator] = function () { calls++; return saved.call(this); };
s += spread([1, 2, 3]) + destr([1, 2]); Array.prototype[Symbol.iterator] = saved;
var proto = Object.getPrototypeOf([][Symbol.iterator]()); proto.return = function () { calls += 100; return {}; };
s += early([0, 1, 2, 3]); delete proto.return;
[s, calls].join(" ")
"#;
    let expected = "13180134 103";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_callback_a_built_in_calls_is_entered_directly_where_compiled() {
    // Callbacks entered from Rust straight into compiled code, with receivers, throws and nesting.
    let source = r#"
var out = [];
function sloppy() { return typeof this + ":" + (this === globalThis); }
function strict() { "use strict"; return typeof this; }
function thrower(x) { if (x === 3) throw new Error("at " + x); return x; }
function depth(n) { return n === 0 ? 0 : 1 + [n - 1].map(depth)[0]; }
var s = 0;
for (var i = 0; i < 3000; i++) {
  s += [3, 1, 2].sort((a, b) => a - b)[0];
  s += "a1b2".replace(/[0-9]/g, (m) => String(m * 2)).length;
  [1, 2].forEach(function (x) { s += x; });
  s += [1].map(sloppy).length + [1].map(strict).length;
}
out.push(s, [1].map(sloppy)[0], [1].map(sloppy, 5)[0], [1].map(strict, 5)[0], [1].map(strict)[0]);
try { [1, 2, 3, 4].forEach(thrower); } catch (e) { out.push(e.message); }
out.push(depth(50));
out.join(" | ")
"#;
    let expected = "30000 | object:true | object:false | number | undefined | at 3 | 50";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_class_without_a_constructor_is_passed_through_to_one_that_does_something() {
    // Supplied constructors followed through base and derived classes, and after a prototype
    // change.
    let source = r#"
var log = [];
class Node {}                              // a supplied base constructor
class Value extends Node {}                // a supplied derived one
class Type extends Value { constructor(n) { super(); this.n = n; } }
class Named extends Type {}
class WithPriv extends Node { #p = 1; get p() { return this.#p; } }
class Base2 { #m() { return 2; } get m() { return this.#m(); } }
class Sub2 extends Base2 {}
function mk(i) { var a = new Node(), b = new Value(), c = new Type(i), d = new Named(i), e = new WithPriv(), f = new Sub2();
  return (a instanceof Node) + (b instanceof Value) + c.n + d.n + e.p + f.m + (Object.getPrototypeOf(d) === Named.prototype); }
var s = 0; for (var i = 0; i < 3000; i++) s += mk(i);
log.push(s);
Object.setPrototypeOf(Value, class Other { constructor() { this.other = true; } });
log.push(JSON.stringify(new Type(1)), JSON.stringify(new Named(2)), JSON.stringify(new Value()));
log.push(mk(4));
log.join(" ")
"#;
    let expected = "9015000 {\"other\":true,\"n\":1} {\"other\":true,\"n\":2} {\"other\":true} 14";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_compiled_body_gives_the_answers_the_interpreter_gives() {
    // Arithmetic, and the two numbers that are easy to get wrong.
    assert_eq!(
        hot("function warm() { return 1 / 3 }", "warm()"),
        "0.3333333333333333"
    );
    assert_eq!(hot("function warm() { return 0 / 0 }", "warm()"), "NaN");
    assert_eq!(
        hot("function warm() { return -0 }", "1 / warm()"),
        "-Infinity"
    );
    assert_eq!(
        hot("function warm() { return 1 / 0 }", "warm()"),
        "Infinity"
    );
    // A body with no `return` gives `undefined`, not the bits of one read as a double.
    assert_eq!(hot("function warm() {}", "String(warm())"), "undefined");
    assert_eq!(hot("function warm() {}", "warm() === undefined"), "true");
    // A whole number comes back in the form the interpreter would have made, so that a caller
    // indexing an array with it takes the same path.
    assert_eq!(hot("function warm() { return 2 }", "[0,1,9][warm()]"), "9");
}

#[test]
fn an_argument_that_is_not_a_number_is_given_back_to_the_interpreter() {
    let body = "function warm(a) { return a + 1 }";
    assert_eq!(hot(body, "warm('x')"), "x1");
    assert_eq!(hot(body, "String(warm())"), "NaN");
    assert_eq!(hot(body, "warm(true)"), "2");
    assert_eq!(
        hot(body, "warm({valueOf: function () { return 41 }})"),
        "42"
    );
}

#[test]
fn a_property_of_the_receiver_is_read_and_written_through() {
    let body = "function V(x, y) { this.x = x; this.y = y }
        V.prototype.warm = function () { return this.x + this.y };
        V.prototype.bump = function (k) { this.x = this.x + k; return this.x };
        var v = new V(1, 2);
        function warm() { return v.warm() }";
    assert_eq!(hot(body, "v.warm()"), "3");
    // The write reaches the object, which it does not if the compiled body keeps it in a register.
    assert_eq!(
        hot(body, "for (var j = 0; j < 200; j++) v.bump(1); v.x"),
        "201"
    );
    assert_eq!(
        hot(body, "for (var j = 0; j < 200; j++) v.bump(1); v.warm()"),
        "203"
    );
    // A receiver of another layout is the interpreter's to run.
    assert_eq!(
        hot(
            body,
            "var w = {x: 10, y: 20, z: 30}; V.prototype.warm.call(w)"
        ),
        "30"
    );
    // And one whose properties are not numbers.
    assert_eq!(hot(body, "V.prototype.warm.call({x: 'a', y: 'b'})"), "ab");
}

#[test]
fn private_slots_preserve_brands_on_frozen_growing_and_exotic_objects() {
    let source = r"
        function check(value) { if (!value) throw new Error('private data check'); }
        function typeError(f) {
            try { f(); } catch (e) { check(e instanceof TypeError); return; }
            throw new Error('missing private brand error');
        }
        class Base { constructor(object) { return object; } }
        class Stamp extends Base {
            #a = 1; #b = 2; #c = 3; #d = 4; #value = 5;
            #method() { return 7; }
            static read(object) { return object.#a + object.#value; }
            static write(object, value) { return object.#value = value; }
            static method(object) { return object.#method(); }
            static replaceMethod(object) { object.#method = 0; }
        }
        var revoked = Proxy.revocable({}, {});
        var proxy = new Proxy({}, {
            get() { throw new Error('get trap'); },
            set() { throw new Error('set trap'); },
            defineProperty() { throw new Error('define trap'); }
        });
        var objects = [{}, [], function() {}, new Uint8Array(2), new Number(3), proxy, revoked.proxy];
        for (var object of objects) new Stamp(object);
        revoked.revoke();
        for (var i = 0; i < 300; i++) {
            var object = objects[i % objects.length];
            check(Stamp.write(object, i) === i);
            check(Stamp.read(object) === i + 1);
            check(Stamp.method(object) === 7);
        }
        var growing = objects[0];
        for (var i = 0; i < 90; i++) growing['p' + i] = i;
        for (var i = 0; i < 40; i++) delete growing['p' + i];
        Object.setPrototypeOf(growing, null);
        Object.freeze(growing);
        check(Stamp.write(growing, 41) === 41 && Stamp.read(growing) === 42);
        for (var bad of [undefined, null, 1, 's', {}, Object.create(objects[1]), new Proxy(objects[1], {})]) {
            typeError(() => Stamp.read(bad));
            typeError(() => Stamp.write(bad, 9));
        }
        typeError(() => Stamp.replaceMethod(growing));
        check(Stamp.method(growing) === 7);
        function fresh() {
            return class {
                #value = 1;
                static read(object) { return object.#value; }
                static write(object, value) { return object.#value = value; }
            };
        }
        var A = fresh(), B = fresh(), a = new A(), b = new B();
        for (var i = 0; i < 300; i++) {
            A.write(a, i); B.write(b, i + 1);
            check(A.read(a) === i && B.read(b) === i + 1);
        }
        typeError(() => A.read(b)); typeError(() => B.write(a, 0));
        class Static {
            static #value = 3;
            static read() { return this.#value; }
            static write(value) { return this.#value = value; }
        }
        class Derived extends Static {}
        for (var i = 0; i < 300; i++) { Static.write(i); check(Static.read() === i); }
        typeError(() => Derived.read()); typeError(() => Derived.write(0));
        'private data ok'
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        if mode == 1 {
            engine.stress_gc(1);
        }
        if mode == 2 {
            engine.stress_jit(1);
        }
        let answer = engine
            .eval_to_string(source)
            .expect("private access preserves own brands and attributes");
        assert_eq!(answer.trim_matches(['"', '\'']), "private data ok");
        assert!(
            engine.jit_counters().entered + engine.jit_counters().deopts > 0,
            "must enter generated code"
        );
    }
}

#[test]
fn private_accessors_keep_operands_and_refresh_state_across_callbacks() {
    let setup = r"
        class Box {
            #value = null;
            get #member() { return this.getter(this.#value); }
            set #member(value) { this.setter(value); this.#value = value; }
            get #readOnly() { return 1; }
            set #writeOnly(value) { this.#value = value; }
            read() { return this.#member; }
            write(value) { return this.#member = value; }
            badRead() { return this.#writeOnly; }
            badWrite() { this.#readOnly = 2; }
        }
        var box = new Box(), array = [1, 2, 3], marker = {id: 99};
        box.getter = value => value;
        box.setter = value => value;
        function around(box, array, value) {
            var before = array[0];
            var written = box.write(value);
            return [before, array[0], written === value, box.read() === value].join('|');
        }
        function recover(box, value) {
            var held = {value: value};
            try { box.write(value); return 'missing throw'; }
            catch (error) { return error === marker && held.value === value; }
        }
        for (var i = 0; i < 300; i++) { around(box, array, {id: i}); recover(box, i); }
    ";
    let observe = r"
        box.setter = value => {
            array.length = 0;
            for (var i = 0; i < 80; i++) array.push({id: i});
            array[0] = 'changed';
        };
        box.getter = value => { var garbage = Array.from({length: 80}, () => ({})); return value; };
        var result = around(box, array, {id: 42});
        box.setter = value => { var garbage = Array.from({length: 80}, () => ({})); throw marker; };
        var caught = recover(box, {id: 43});
        var errors = 0;
        try { box.badRead(); } catch (e) { if (e instanceof TypeError) errors++; }
        try { box.badWrite(); } catch (e) { if (e instanceof TypeError) errors++; }
        [result, caught, errors].join('|')
    ";
    for every in [1, 17] {
        for handback in [false, true] {
            let mut engine = Engine::new();
            engine.stress_jit(7);
            engine.eval(setup).expect("warm private accessor calls");
            assert!(engine.jit_counters().entered > 0);
            engine.stress_gc(every);
            if handback {
                engine.stress_jit(1);
            }
            let before = (
                engine.jit_counters().entered,
                engine.jit_counters().deopts,
                engine.collections(),
            );
            let answer = engine
                .eval_to_string(observe)
                .expect("private callbacks preserve rooted operands and errors");
            assert_eq!(
                answer.trim_matches(['"', '\'']),
                "1|changed|true|true|true|2"
            );
            assert!(
                engine.jit_counters().entered + engine.jit_counters().deopts > before.0 + before.1
            );
            assert!(engine.collections() > before.2);
        }
    }
}

#[test]
fn primitive_field_initializers_preserve_order_and_instance_identity() {
    let source = r"
        (function(undefined) {
        function check(value) { if (!value) throw new Error('field initialization check'); }
        var order = [], keyCalls = 0, key = {toString() { keyCalls++; return 'computed'; }};
        class Base {
            set zero(value) { throw new Error('inherited setter'); }
            constructor() { order.push('base'); }
            get inherited() { return 12; }
        }
        class Values extends Base {
            observeBefore = (order.push('before:' + Object.hasOwn(this, 'zero')), 1);
            zero = 0;
            fraction = 1.25;
            text = 'hello';
            yes = true;
            no = false;
            nil = null;
            empty;
            shadowed = undefined;
            big = 12345678901234567890n;
            negativeZero = -0;
            [key] = 7;
            #zero = 0;
            #empty;
            #big = 12345678901234567890n;
            #method() { return 11; }
            after = (order.push('after:' + this.zero + ':' + this.#zero), this.#method());
            freshObject = {};
            freshArray = [];
            arrow = () => this;
            named = function() {};
            fromSuper = super.inherited;
            fromEval = eval('this.zero + 3');
            static first = (order.push('static'), 17);
            static plain = 19;
            static { order.push('block:' + this.plain); }
            constructor() { super(); order.push('body'); }
            read() { return [this.#zero, this.#empty, this.#big]; }
        }
        check(order.join('|') === 'static|block:19');
        for (var i = 0; i < 220; i++) {
            order.length = 0;
            var a = new Values(), b = new Values();
            check(order.join('|') === 'base|before:false|after:0:0|body|base|before:false|after:0:0|body');
            check(a.zero === 0 && a.fraction === 1.25 && a.text === 'hello' && a.yes && !a.no && a.nil === null);
            check(a.empty === void 0 && a.read()[1] === void 0 && a.shadowed === 99 && 1 / a.negativeZero === -Infinity);
            check(a.big === 12345678901234567890n && a.read()[2] === a.big);
            check(a.after === 11 && a.computed === 7 && a.fromSuper === 12 && a.fromEval === 3);
            check(a.freshObject !== b.freshObject && a.freshArray !== b.freshArray && a.arrow !== b.arrow);
            check(a.arrow() === a && b.arrow() === b && a.named.name === 'named');
            a.big += 1n; check(b.big === 12345678901234567890n);
            var d = Object.getOwnPropertyDescriptor(a, 'zero');
            check(d.writable && d.enumerable && d.configurable);
        }
        check(keyCalls === 1);
        var effects = 0;
        class Broken { first = (effects++, 1); value = 0; stop = (() => {throw 23})(); last = effects++; }
        try { new Broken(); } catch (e) { check(e === 23); }
        check(effects === 1);
        return 'field values ok';
        })(99)
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        if mode == 1 {
            engine.stress_gc(1);
        }
        if mode == 2 {
            engine.stress_jit(1);
        }
        let answer = engine
            .eval_to_string(source)
            .expect("literal and executable field initializers preserve ordering");
        assert_eq!(answer.trim_matches(['"', '\'']), "field values ok");
        assert!(engine.jit_counters().entered + engine.jit_counters().deopts > 0);
    }
}

#[test]
fn overflow_properties_survive_growth_getters_and_collections() {
    let source = r"
        function Box(value) {
            this.a = 1; this.b = 2; this.c = 3; this.d = 4;
            this.e = value; this.f = 6; this.g = 7; this.h = 8;
        }
        function read(box) {
            var sum = 0;
            for (var j = 0; j < 2; j++) sum += box.d + box.e + box.h;
            return sum;
        }
        function increment(box) { box.e += 1; return box.e; }
        var box = new Box(5);
        var total = 0;
        for (var i = 0; i < 400; i++) total += read(box);
        for (var i = 0; i < 80; i++) box['p' + i] = i;
        for (var i = 0; i < 400; i++) total += read(box);
        for (var i = 0; i < 200; i++) increment(box);
        Object.defineProperty(box, 'h', {
            get: function() { box.e += 1; return 8; }, configurable: true
        });
        var observed = read(box);
        [total, observed, box.d, box.e, box.p79].join(',');
    ";
    for (gc, deopt) in [(false, false), (true, false), (false, true)] {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        if gc {
            engine.stress_gc(1);
        }
        if deopt {
            engine.stress_jit(1);
        }
        let answer = engine
            .eval_to_string(source)
            .expect("overflow properties remain valid");
        assert_eq!(answer.trim_matches(['"', '\'']), "27200,435,4,207,79");
        if !gc {
            assert!(
                engine.jit_counters().entered + engine.jit_counters().deopts > 0,
                "the test must enter generated code (deopt={deopt})"
            );
        }
        if deopt {
            assert!(
                engine.jit_counters().deopts > 0,
                "the compiled loop must hand back its state"
            );
        }
    }
}

#[test]
fn a_global_is_read_and_written_through() {
    let body = "var scale = 3; var total = 0;
        function warm() { total = total + scale; return total }";
    assert_eq!(hot(body, "total > 0"), "true");
    // The value is read afresh on every call, so changing it changes what the body computes.
    assert_eq!(
        hot(
            body,
            "var before = total; scale = 10; warm(); total - before"
        ),
        "10"
    );
    // And the write reaches the global object.
    assert_eq!(hot(body, "warm(); total === warm() - scale"), "true");
}

#[test]
fn a_loop_in_a_compiled_body_can_still_be_stopped() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.set_step_budget(5_000_000);
    let source = "function warm(n) { var i = 0; while (i < n) i = i + 1; return i }
         for (var k = 0; k < 200; k++) warm(1);
         warm(1e18)";
    let error = engine
        .eval(source)
        .expect_err("a loop that long is not one to wait for");
    let _ = error;
    assert!(engine.is_out_of_steps());
}

#[test]
fn a_construction_is_not_a_call() {
    // `new f()` runs the body against an object made for it and its answer is that object, not what
    // the body returned, which for an empty one is `undefined`.
    let body = "function warm() {}";
    assert_eq!(hot(body, "typeof new warm()"), "object");
    assert_eq!(hot(body, "new warm() instanceof warm"), "true");
    let body = "function warm() { return 1 }";
    assert_eq!(hot(body, "typeof new warm()"), "object");
}

#[test]
fn nothing_changes_when_a_collection_runs_between_every_step() {
    let source = "function V(x) { this.x = x }
         V.prototype.warm = function (k) { this.x = this.x * k; return this.x };
         var v = new V(1);
         var out = 0;
         for (var i = 0; i < 200; i++) out = v.warm(1);
         out + ',' + v.x";
    assert_eq!(run(source), "1,1");
    assert_eq!(run_under_stress(source), "1,1");
}

#[test]
fn a_body_that_keeps_giving_up_stops_being_offered() {
    // Alternating receivers, the body is compiled for one layout and meets another on every other
    // call. It has to stop trying, and, the part that matters, go on giving right answers.
    let source = "function A(x) { this.x = x }
         function B(x) { this.p = 0; this.x = x }
         A.prototype.get = function () { return this.x + 1 };
         var a = new A(1), b = new B(2);
         B.prototype.get = A.prototype.get;
         var sum = 0;
         for (var i = 0; i < 4000; i++) sum += (i % 2 ? a : b).get();
         sum";
    assert_eq!(run(source), "10000");
}

#[test]
fn a_slot_nothing_wrote_is_undefined_and_not_zero() {
    // An unguarded slot starts at zero, so a body reading one before writing it must be refused.
    assert_eq!(
        hot(
            "function warm(a) { var x; if (a > 0) { x = a + 1 } return x }",
            "String(warm(-1)) + ',' + warm(2)"
        ),
        "undefined,3"
    );
    // Declared after the loop that made the body hot, and never written at all.
    assert_eq!(
        hot(
            "function warm(a) { var s = 0; for (var k = 0; k < 3; k++) { s += a } var t; return t }",
            "String(warm(2))"
        ),
        "undefined"
    );
    // Written on both arms, which is a body the tier may still take.
    assert_eq!(
        hot(
            "function warm(a) { var x; if (a > 0) { x = 1 } else { x = 2 } return x }",
            "warm(-1) + ',' + warm(1)"
        ),
        "2,1"
    );
    // A `while` body reached only by the back edge needs a fixpoint analysis to be accepted.
    assert_eq!(
        hot(
            "function warm(n) { var s = 0, i = 0; while (i < n) { s = s + i; i = i + 1 } return s }",
            "warm(5)"
        ),
        "10"
    );
}

#[test]
fn an_array_is_read_and_written_through() {
    // `this.xs` and a parameter's array, hoisted once and reached directly from then on.
    let body = "function Box(xs) { this.xs = xs }
        Box.prototype.warm = function (other, n) {
          var mine = this.xs, theirs = other.xs, total = 0;
          for (var k = 0; k < n; k++) { total = total + mine[k]; theirs[k] = mine[k] * 2 }
          return total
        };
        var a = new Box([1,2,3,4,5]), b = new Box([0,0,0,0,0]);
        function warm() { return a.warm(b, 5) }";
    assert_eq!(hot(body, "warm()"), "15");
    assert_eq!(hot(body, "b.xs.join(',')"), "2,4,6,8,10");
    // An index past the end, a hole, and an element that is not a number all hand the body back to
    // the interpreter rather than being answered wrongly.
    assert_eq!(hot(body, "a.warm(b, 6)"), "NaN");
    let holed = "function Box(xs) { this.xs = xs }
        Box.prototype.warm = function (n) {
          var mine = this.xs, total = 0;
          for (var k = 0; k < n; k++) { total = total + mine[k] }
          return total
        };
        var a = new Box([1,,3]);
        function warm() { return a.warm(3) }";
    assert_eq!(hot(holed, "warm()"), "NaN");
    let texts = "function Box(xs) { this.xs = xs }
        Box.prototype.warm = function (n) {
          var mine = this.xs, total = 0;
          for (var k = 0; k < n; k++) { total = total + mine[k] }
          return total
        };
        var a = new Box([1, 'x', 3]);
        function warm() { return a.warm(3) }";
    assert_eq!(hot(texts, "warm()"), "1x3");
}

#[test]
fn the_bitwise_operators_agree_with_the_interpreter() {
    let body = "function warm(x, y) { return ((x & 0x3fff) | (y << 3)) ^ (x >> 2) }";
    assert_eq!(hot(body, "warm(123456, 7)"), "23272");
    assert_eq!(hot(body, "warm(-5, -9)"), "5");
    // `>>>` is the one whose answer does not fit in a signed word.
    assert_eq!(
        hot("function warm(x) { return x >>> 0 }", "warm(-1)"),
        "4294967295"
    );
    // And what `ToInt32` wraps, the interpreter is handed back to do.
    assert_eq!(
        hot("function warm(x) { return x | 0 }", "warm(4294967296.5)"),
        "0"
    );
    assert_eq!(hot("function warm(x) { return x | 0 }", "warm(NaN)"), "0");
    assert_eq!(hot("function warm(x) { return x & 1 }", "warm(2.5)"), "0");
}

/// `g` warmed on `warm`, words with the top bit set, then asked `ask`.
fn warmed(g: &str, warm: &str, ask: &str) -> String {
    hot(
        &format!("function g(x, y) {{ {g} }}\nfunction warm() {{ return {warm} }}"),
        ask,
    )
}

#[test]
fn an_unsigned_remainder_by_a_constant_agrees_with_the_interpreter() {
    // A remainder of a word read unsigned, the top bit set, and one whose answer has it too.
    assert_eq!(warmed("return (x >>> 0) % 65521", "g(-9)", "g(-7)"), "218");
    let wide = "return (x >>> 0) % 4294967295";
    assert_eq!(warmed(wide, "g(-9)", "g(-4)"), "4294967292");
    // No divisor that is not a whole word's, such as none, `2^32` or a fraction.
    assert_eq!(warmed("return (x >>> 0) % 0", "g(-9)", "g(-7)"), "NaN");
    let above = "return (x >>> 0) % 4294967296";
    assert_eq!(warmed(above, "g(-9)", "g(-1)"), "4294967295");
    assert_eq!(warmed("return (x >>> 0) % 2.5", "g(-9)", "g(7)"), "2");
    // Below the divisor, so only the largest remainder is not below the one under it, in a loop
    // hot enough for the tier that decides comparisons by what values can be.
    let below = "function g(x) { return (x >>> 0) % 65521 < 65520 ? 1 : 2 }
        function f(n, x) { var s = 0; for (var i = 0; i < n; i++) s += g(x); return s }
        function warm() { return f(1000, -9) }";
    assert_eq!(hot(below, "[f(1, 65519), f(1, 65520)].join()"), "1,2");
    // Not below the sign where the divisor is above it.
    let signed = "return ((x >>> 0) % 4294967295 | 0) < 0 ? 1 : 2";
    assert_eq!(warmed(signed, "g(-9)", "[g(-4), g(4)].join()"), "1,2");
    // Sums carried round a loop beside the remainders they are cut back to, as adler32 keeps them.
    let sums = "function f(x, n) {
          var a = 1, b = 0;
          for (var k = 0; k < n; k++) {
            var t = 40;
            while (t--) { a = a + ((x + k * 31 + t) & 255) | 0; b = b + a | 0 }
            a = (a >>> 0) % 65521 >>> 0;
            b = (b >>> 0) % 65521 >>> 0;
          }
          return b * 65536 + a
        }
        function warm() { return f(-1000, 30) }";
    assert_eq!(hot(sums, "f(-123456, 200)"), "2599790818");
}

#[test]
fn an_unsigned_word_against_a_whole_double_or_a_word_never_negative_agrees_with_the_interpreter() {
    let limit = "return (x >>> 0) > 5551";
    let asked = "[g(-1), g(5551), g(5552)].join()";
    assert_eq!(warmed(limit, "g(-9)", asked), "true,false,true");
    // A double above every word.
    assert_eq!(
        warmed("return (x >>> 0) < 4294967296", "g(-9)", "g(-1)"),
        "true"
    );
    let masked = "return (x >>> 0) < (y & 255)";
    let asked = "[g(-1, 300), g(3, 300)].join()";
    assert_eq!(warmed(masked, "g(-9, 300)", asked), "false,true");
    // Not against a word that may be negative.
    let signed = "return (x >>> 0) < (y | 0)";
    let asked = "[g(3, -1), g(3, 5)].join()";
    assert_eq!(warmed(signed, "g(-9, 300)", asked), "false,true");
}

#[test]
fn a_word_against_zero_or_minus_one_answers_by_its_sign_as_the_interpreter() {
    // The extremes, and a word whose bit under the sign is set.
    let asked = "[-2147483648, -1, 0, 1, 1073741824, 2147483647].map(x => g(x)).join()";
    let below = "if ((x | 0) < 0) return 1; return 2";
    assert_eq!(warmed(below, "g(5) + g(-5)", asked), "1,1,2,2,2,2");
    let above = "if ((x | 0) > -1) return 1; return 2";
    assert_eq!(warmed(above, "g(5) + g(-5)", asked), "2,2,1,1,1,1");
    // Made a value, and chosen by.
    let value = "return (x | 0) < 0";
    let answer = "true,true,false,false,false,false";
    assert_eq!(warmed(value, "g(5) + g(-5)", asked), answer);
    let chosen = "return (x | 0) >= 0 ? 3 : 4";
    assert_eq!(warmed(chosen, "g(5) + g(-5)", asked), "4,4,3,3,3,3");
    // A count taken down to below zero.
    let counted = "var n = x | 0, s = 0; while (--n >= 0) s += n; return s";
    let asked = "[-3, 0, 1, 5].map(x => g(x)).join()";
    assert_eq!(warmed(counted, "g(5) + g(-5)", asked), "0,0,0,10");
}

#[test]
fn a_keyed_write_fills_a_hole_in_place_only_where_the_engine_would_fill_it() {
    // A site that met a write past the run, so a keyed one, then the holes below it.
    let fill = "function fill(a, n) { var i = n; while (--i >= 0) a[i] = i * 2; return a }
        function warm() { return fill([], 6) }";
    let filled = "var a = fill([], 5); [a.join(), Object.keys(a).length].join()";
    assert_eq!(hot(fill, filled), "0,2,4,6,8,5");
    // An array that takes no more elements keeps its holes.
    let closed = "var b = []; b[5] = 9; Object.preventExtensions(b); fill(b, 5);
        [b.length, 0 in b, 4 in b, b[5]].join()";
    assert_eq!(hot(fill, closed), "6,false,false,9");
    // A setter a prototype has for an index is called.
    let setter = "var seen = []; Object.defineProperty(Array.prototype, 3,
            { set(v) { seen.push(v) }, configurable: true });
        var c = []; c[5] = 1; fill(c, 5);
        [seen.join(), c.hasOwnProperty(3), c.hasOwnProperty(2)].join()";
    assert_eq!(hot(fill, setter), "6,false,true");
    // A prototype that is a proxy is asked.
    let trapped = "var log = []; var d = []; d[4] = 1;
        Object.setPrototypeOf(d, new Proxy([], { set(t, k) { log.push(k); return true } }));
        fill(d, 4); [log.join(), 0 in d].join()";
    assert_eq!(hot(fill, trapped), "3,2,1,0,false");
    // An array that is another's prototype, filled, is read through.
    let under = "var p = []; p[3] = 0; var q = Object.create(p);
        function read(o) { return o[1] }
        for (var k = 0; k < 200; k++) read(q);
        fill(p, 3); [read(q), q[2], 1 in q].join()";
    assert_eq!(hot(fill, under), "2,4,true");
}

#[test]
fn a_copied_array_holds_each_element_of_its_source_at_every_length() {
    // `slice(0)` of a plain array copied in compiled code, four words at a time and then one by
    // one, at every length to a few fours past, for runs of integers, doubles and strings.
    let body = "function copy(a) { return a.slice(0); }
        function make(n, kind) {
          var a = [];
          for (var i = 0; i < n; i++) a.push(kind === 0 ? i : kind === 1 ? i + 0.5 : 'v' + i);
          return a;
        }
        function warm() { var s = 0; for (var n = 0; n < 12; n++) s += copy(make(n, 0)).length; return s }";
    let ask = "var out = [];
        for (var kind = 0; kind < 3; kind++) for (var n = 0; n < 20; n++) {
          var a = make(n, kind), c = copy(a);
          out.push(c !== a && c.length === n && c.every(function (v, i) { return v === a[i]; }) ? 1 : 0);
        }
        out.join('')";
    assert_eq!(hot(body, ask), "1".repeat(60));
}

#[test]
fn a_match_compiled_after_symbol_match_was_replaced_calls_the_replacement() {
    // `s.match(re)` compiled while `RegExp.prototype[Symbol.match]` is the program's own, and again
    // after the built-in is put back and replaced once more. The program's match is called each
    // time.
    let body = "var built_in = RegExp.prototype[Symbol.match];
        RegExp.prototype[Symbol.match] = function () { return 'own'; };
        function find(s) { return String(s.match(/c/)); }
        function warm() { var seen = ''; for (var i = 0; i < 2000; i++) seen = find('abc'); return seen }";
    let ask = "var first = find('abc');
        RegExp.prototype[Symbol.match] = built_in;
        for (var i = 0; i < 3000; i++) find('abc');
        var back = find('abc');
        RegExp.prototype[Symbol.match] = function () { return 'again'; };
        for (var i = 0; i < 3000; i++) find('abc');
        first + ' ' + back + ' ' + find('abc')";
    assert_eq!(hot(body, ask), "own c again");
}

#[test]
fn a_literal_compiled_code_searches_itself_answers_as_the_engine_does() {
    // Literal patterns, cold and hot. Found and not found, global, sticky, astral, a lone trail
    // surrogate, a two-byte subject, the statics, and a global replace.
    let program = r"
        const eq = /=/, g = /ab/g, y = /a/y, astral = /\u{1F600}/u, lone = /\udc00/, wide = /一x/;
        const show = (m) => m === null ? 'null' : m.index + ':' + m[0].length + ':' + m.length;
        const run = () => {
          const out = [];
          out.push(show(eq.exec('k=v')) + ' ' + show(eq.exec('kv')) + ' ' + eq.test('a=') + eq.test('a'));
          const found = [];
          let m;
          g.lastIndex = 0;
          while ((m = g.exec('xabyabzab')) !== null) found.push(m.index + '/' + g.lastIndex);
          out.push(found.join(',') + ' ' + g.lastIndex);
          y.lastIndex = 1;
          out.push(show(y.exec('bab')) + y.lastIndex + show(y.exec('bab')) + y.lastIndex);
          out.push(show(astral.exec('a\u{1F600}b')) + ' ' + show(lone.exec('🐀')) + ' ' + show(wide.exec('丁一x')));
          eq.exec('p=q');
          out.push(RegExp.lastMatch + RegExp.leftContext + RegExp.rightContext);
          out.push('ab-ab-ab'.replace(g, 'X') + g.lastIndex + RegExp.lastMatch + RegExp.leftContext);
          out.push('k=v=w'.replace(eq, ':') + ' ' + 'kvw'.replace(eq, ':') + ' ' + show('a=b'.match(eq)));
          return out.join(' ');
        };
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "1:1:1 null truefalse 1/3,4/6,7/9 0 1:1:12null0 1:2:1 1:1:1 1:2:1 =pq X-X-X0abab-ab- k:v=w kvw 1:1:1";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_method_call_split_by_layout_below_small_callees_reads_each_receivers_own_field() {
    // Three small callees deep, the call is split on the receiver's layout, each arm knowing its
    // layout, whose field sits in another slot in each class. A fourth class leaves.
    let program = r"
        class A { constructor() { this.v = 10; } m() { return this.v + 1; } }
        class B { constructor() { this.b = 2; this.v = 20; } m() { return this.v + 2; } }
        class C { constructor() { this.c = 3; this.d = 4; this.v = 30; } m() { return this.v + 3; } }
        function c3(x) { return x.m(); }
        function c2(x) { return c3(x); }
        function c1(x) { return c2(x); }
        const xs = [new A(), new B(), new C()];
        let sum = 0;
        for (let i = 0; i < 30000; i++) sum += c1(xs[i % 3]);
        class D { constructor() { this.e = 5; this.v = 40; } m() { return this.v + 4; } }
        sum + ' ' + c1(new D()) + ' ' + c1(xs[0]) + ' ' + c1(xs[1]) + ' ' + c1(xs[2])";
    let mut engine = Engine::new();
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        "'660000 44 11 22 33'"
    );
}

#[test]
fn a_replace_compiled_to_search_in_place_writes_and_answers_as_the_built_in() {
    // `s.replace(re, x)` in a hot body. Each flag mix with `lastIndex` before and after, the
    // statics, an empty match, `$` in the replacement and a rope. Then, with no match, a
    // replacement object is converted once and a replacement function is never called.
    let body = "function swap(s, re, x) { return s.replace(re, x); }
        var g = /[qQ]/g, n = /[qQ]/, y = /[qQ]/y, gy = /[qQ]/gy, groups = /(q)(r)?/g;
        var one = /(b)/, ones = /(a)/g, empty = /x*/g, pre = /(b)(c)/, none = /(q)/g;
        function round() {
          var out = [];
          g.lastIndex = 5; out.push(swap('abc', g, 'X') + g.lastIndex);
          n.lastIndex = 5; out.push(swap('abc', n, 'X') + n.lastIndex);
          y.lastIndex = 1; out.push(swap('aqc', y, 'X') + y.lastIndex);
          y.lastIndex = 0; out.push(swap('aqc', y, 'X') + y.lastIndex);
          gy.lastIndex = 1; out.push(swap('aqc', gy, 'X') + gy.lastIndex);
          out.push(swap('aqcq', g, 'X') + swap('aqrq', groups, '<$1$2>'));
          pre.exec('abc'); swap('abc', none, 'X'); out.push(RegExp.$1 + RegExp.$2 + RegExp.lastMatch);
          g.lastIndex = 2; out.push(swap('aqcq', g, 'X') + g.lastIndex);
          out.push(swap('xbx', one, '-') + RegExp.$1 + swap('xax', ones, '-') + RegExp.$1);
          out.push(swap('abc', empty, '-'));
          var tail = 'c';
          for (var i = 0; i < 30; i++) tail = 'b' + tail;
          out.push(swap('a' + tail + 'q', g, 'X'));
          return out.join(' ');
        }
        function warm() { var last; for (var i = 0; i < 20; i++) last = round(); return last }";
    let ask = "var hot = round();
        var calls = 0, called = 0;
        var text = swap('abc', g, { toString() { calls++; return 'X'; } }) + calls;
        var made = swap('abc', g, function () { called++; return 'X'; }) + called;
        hot + ' ' + text + ' ' + made";
    let run = "b".repeat(30);
    assert_eq!(
        hot(body, ask),
        format!(
            "abc0 abc5 aXc2 aqc0 aqc0 aXcXa<qr><q> bcbc aXcX0 x-xbx-xa -a-b-c- a{run}cX abc1 abc0"
        )
    );
}

#[test]
fn a_symbol_method_replaced_on_the_prototype_is_called_by_compiled_code() {
    // `s.match(re)` and `s.replace(re, x)` compiled for the realm's own `RegExp.prototype`, which a
    // program then gives a `Symbol.match` and a `Symbol.replace` of its own.
    let body = "function find(s, re) { return s.match(re); }
        function swap(s, re) { return s.replace(re, 'X'); }
        var re = /b/;
        function warm() { var n = 0; for (var i = 0; i < 2000; i++) n += find('abc', re).length + swap('abc', re).length; return n }";
    let ask = "RegExp.prototype[Symbol.match] = function () { return 'own match'; };
        RegExp.prototype[Symbol.replace] = function () { return 'own replace'; };
        find('abc', re) + ' ' + swap('abc', re)";
    assert_eq!(hot(body, ask), "own match own replace");
}

#[test]
fn a_captured_variable_is_read_and_written_through() {
    // A closure's variables are not in its frame. The tier copies them in and back, guarded by
    // their being numbers, which is what a scope's slots hold most of the time.
    let body = "var warm = (function () {
          var total = 0, step = 3;
          return function (n) {
            for (var k = 0; k < n; k++) { total = total + step }
            return total
          }
        })();";
    // The warm-up calls `warm()` with nothing, so the loop does not run and the capture is only
    // moved by the call that asks.
    assert_eq!(hot(body, "warm(4)"), "12");
    // And an array captured the same way, hoisted once and reached directly.
    let arrays = "var warm = (function () {
          var xs = [1,2,3,4], out = 0;
          return function (n) {
            out = 0;
            for (var k = 0; k < n; k++) { out = out + xs[k]; xs[k] = xs[k] + 1 }
            return out
          }
        })();";
    assert_eq!(hot(arrays, "warm(4)"), "10");
}

#[test]
fn an_array_argument_is_reached_directly() {
    // `function f(xs) { … xs[i] … }`, which is how a numeric kernel handed its buffers is written.
    let body = "function warm(xs, ys, n) {
          var total = 0;
          for (var k = 0; k < n; k++) { ys[k] = xs[k] * 2; total = total + ys[k] }
          return total
        }";
    assert_eq!(hot(body, "warm([1,2,3], [0,0,0], 3)"), "12");
    // Reading past the end of the run hands the body back rather than answering out of memory
    // nothing put there, the interpreter then finds `undefined`, as the language says.
    assert_eq!(hot(body, "warm([1,2], [0,0,0], 3)"), "NaN");
    // And something that is not an array at all.
    assert_eq!(hot(body, "typeof warm({}, {}, 0)"), "number");
}

#[test]
fn a_comparison_is_a_boolean_and_not_a_one() {
    // The tier holds a comparison's answer as a number and lets only a jump consume it. A body
    // that returns one has to be refused, not answered with `1`.
    assert_eq!(
        hot("function warm(a, b) { return a < b }", "warm(1, 2)"),
        "true"
    );
    assert_eq!(
        hot("function warm(a, b) { return a === b }", "warm(1, 2)"),
        "false"
    );
    assert_eq!(
        hot(
            "function warm(a, b) { var c = a > b; return c }",
            "warm(3, 2)"
        ),
        "true"
    );
    // Consumed by a jump, which is the shape the tier does compile.
    let body = "function warm(a, b) { if (a < b) { return a } return b }";
    assert_eq!(hot(body, "warm(1, 2) + ',' + warm(5, 2)"), "1,2");
    // `!==` between two numbers, in a loop that ends whatever it is handed, the warm-up calls
    // `warm()` with nothing, and `undefined - 1` is a `NaN` that no countdown ever reaches zero.
    let both = "function warm(a) { var n = 0; for (var k = 0; k < 5; k++) { if (k !== a) { n = n + 1 } } return n }";
    assert_eq!(hot(both, "warm(2)"), "4");
}

#[test]
fn a_guard_that_fails_half_way_hands_back_every_operand() {
    // The guard popped its operands before giving up, so the interpreter resumed two short.
    let body = "var seed = 49734321;
        function warm() {
          seed = ((seed + 0x7ed55d16) + (seed << 12))  & 0xffffffff;
          seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffffffff;
          seed = ((seed + 0x165667b1) + (seed << 5))   & 0xffffffff;
          seed = ((seed + 0xd3a2646c) ^ (seed << 9))   & 0xffffffff;
          seed = ((seed + 0xfd7046c5) + (seed << 3))   & 0xffffffff;
          seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffffffff;
          return (seed & 0xfffffff) / 0x10000000;
        }";
    // Two hundred calls of warming, and then the expected answers for the ones after them.
    assert_eq!(hot(body, "warm()"), "0.4318329878151417");
    assert_eq!(hot(body, "warm(); warm()"), "0.7093476504087448");
    assert_eq!(
        hot(
            body,
            "var s = 0; for (var k = 0; k < 50; k++) s += warm(); s"
        ),
        "25.258573845028877"
    );
}

#[test]
fn a_captured_seed_sums_in_thirty_two_bits() {
    let source = concat!(
        include_str!("data/wrapped-captured-sum.js"),
        "\ntruncResult"
    );
    let expected = "9941.250184601871,10007.849368671188,9992.268210000126,0.025740164797753096";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        run_in_fast_tier(source),
        expected,
        "the fast tier as the top one"
    );
    let source = concat!(
        include_str!("data/wrapped-sum-of-hashes.js"),
        "\nhashResult"
    );
    let expected = "-245615120,19,18,11,21";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        run_in_fast_tier(source),
        expected,
        "the fast tier as the top one"
    );
}

#[test]
fn a_catch_reads_what_its_try_kept_alive() {
    let source = include_str!("data/try-liveness.js");
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        let answer = engine.eval_to_string("tryLivenessResult").unwrap();
        assert_eq!(
            answer.trim_matches(['"', '\'']),
            "1894895796,20235544522,-61732511",
            "mode {mode}"
        );
    }
}

#[test]
fn a_scanner_over_captured_variables_answers_as_node_does() {
    let source = concat!(include_str!("data/closure-scan.js"), "\nclosureScanResult");
    let expected = "3220778718";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_product_in_a_truncated_sum_wraps_as_the_double_would() {
    let source = concat!(include_str!("data/product-sums.js"), "\nproductSumsResult");
    let expected = "253,51,231,4000,-1752538768,1703158768,1974712407,-562717120";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        run_in_fast_tier(source),
        expected,
        "the fast tier as the top one"
    );
}

#[test]
fn a_hash_whose_product_a_frame_names_wraps_and_leaves_with_the_exact_double() {
    let source = concat!(include_str!("data/hash-frames.js"), "\nhashFramesResult");
    let expected = "1223284508,1282468129,-761417371,-23,-732865903";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        run_in_fast_tier(source),
        expected,
        "the fast tier as the top one"
    );
}

#[test]
fn shared_sums_and_wide_whole_operands_wrap_as_the_double_would() {
    let source = concat!(include_str!("data/shared-sums.js"), "\nsharedSumsResult");
    let expected = "-932129598,-1927677085,-1191359783,1713960049,-430452029";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        run_in_fast_tier(source),
        expected,
        "the fast tier as the top one"
    );
}

#[test]
fn exact_quotients_and_oddballs_cut_to_words_answer_as_node_does() {
    let source = concat!(include_str!("data/exact-shifts.js"), "\nexactShiftsResult");
    let expected = "-1852365836,32,1453774895,NaN,NaN,32,-2147483636,-2147483637,5";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn strings_ordered_in_compiled_code_order_as_the_interpreter_does() {
    let source = concat!(include_str!("data/string-order.js"), "\nstringOrderResult");
    let expected = "-69980108";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn object_tags_and_printed_numbers_answer_as_node_does() {
    let source = concat!(include_str!("data/tags-and-numbers.js"), "\ntagsResult");
    let expected = "2786:44000199:[object Number]|[object Custom]|[object Getter:object]|[object Wrapped:object]|[object Num]|[object Number]|true|true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn an_element_guard_hands_back_the_array_it_was_reaching_into() {
    // `xs[i] = v` leaves nothing on the machine stack, so a guard inside must hand back the right
    // stack.
    let body = "function put(xs, i, v) { xs[i] = v; return xs[0] }
        function warm() { return put([1,2,3], 1, 9) }";
    assert_eq!(hot(body, "put([1,2,3], 1, 9)"), "1");
    // An index the run does not have, the interpreter carries on from the assignment itself, with
    // the array, the index and the value all back where it looks for them.
    assert_eq!(
        hot(body, "var a = [1,2]; put(a, 5, 7); a.join(',')"),
        "1,2,,,,7"
    );
    assert_eq!(hot(body, "var a = [1,2]; put(a, 0.5, 7); a[0.5]"), "7");
}

#[test]
fn a_compiled_body_can_call_another_function() {
    // The callee is a value, and this tier works in doubles, so the engine mirrors it into the
    // frame and puts the call together out of what the resume point names.
    let body = "function add(a, b) { return a + b }
        function warm(n) { var total = 0; for (var k = 0; k < n; k++) { total = add(total, k) } return total }";
    assert_eq!(hot(body, "warm(10)"), "45");
    // A method on the receiver, whose call gets the receiver too.
    let method = "function Box(n) { this.n = n }
        Box.prototype.step = function (k) { return this.n + k };
        Box.prototype.warm = function (n) {
          var total = 0;
          for (var k = 0; k < n; k++) { total = total + this.step(k) }
          return total
        };
        var it = new Box(2);
        function warm() { return it.warm(4) }";
    assert_eq!(hot(method, "it.warm(4)"), "14");
    // A call whose answer nothing wants may hand back anything at all.
    let dropped = "var seen = 0;
        function note(x) { seen = seen + x; return { any: 'object' } }
        function warm(n) { for (var k = 0; k < n; k++) { note(k) } return seen }";
    assert_eq!(hot(dropped, "warm(4)"), "6");
    // And one that throws leaves through the caller, with what it threw.
    let throws = "function boom(k) { if (k === 3) { throw new RangeError('k') } return k }
        function warm(n) { var total = 0; for (var k = 0; k < n; k++) { total = total + boom(k) } return total }";
    assert_eq!(hot(throws, "warm(2)"), "1");
    assert_eq!(
        hot(throws, "try { warm(9) } catch (e) { e.constructor.name }"),
        "RangeError"
    );
}

#[test]
fn a_callee_that_changes_what_the_body_is_holding_is_seen() {
    // A mirrored value is a property of an object the callee can reach, and a run of elements is a
    // buffer the callee can grow. Both have to be asked about again once anything else has run.
    let body = "function Box() { this.n = 1; this.xs = [1, 2, 3] }
        Box.prototype.meddle = function () { this.n = 100; this.xs.push(4) };
        Box.prototype.warm = function (n) {
          var xs = this.xs, total = 0;
          for (var k = 0; k < n; k++) { total = total + this.n + xs[0]; this.meddle() }
          return total + this.n
        };
        var it = new Box();
        function warm() { var b = new Box(); return b.warm(2) }";
    assert_eq!(hot(body, "var b = new Box(); b.warm(2)"), "203");
}

#[test]
fn a_small_helper_is_written_out_where_it_was_called() {
    // The helper's arithmetic joins the caller's and there is no call left. What it must still
    // answer is what the interpreter answers, including where a guard inside it fails.
    let body = "function mix(a, b) { return (a * 3 + b) & 0xffff }
        function warm(n) { var total = 0; for (var k = 0; k < n; k++) { total = mix(k, total) } return total }";
    assert_eq!(hot(body, "warm(5)"), "30");
    // A number the bitwise operators cannot take hands the *whole call* back, and the interpreter
    // then makes it, so the answer is the wrapped one the language asks for.
    assert_eq!(hot(body, "mix(1e10, 0)"), "44032");
    // The helper being replaced is the case the check on the way in is for, a body compiled around
    // one function may not go on running when the name holds another.
    let swapped = "function twice(x) { return x * 2 }
        function warm(n) { var total = 0; for (var k = 0; k < n; k++) { total = total + twice(k) } return total }";
    assert_eq!(
        hot(
            swapped,
            "var a = warm(4); twice = function (x) { return x * 10 }; a + ',' + warm(4)"
        ),
        "12,60"
    );
}

#[test]
fn a_typed_array_is_read_and_written_through() {
    // A typed array is a window onto flat bytes, each kind widening and narrowing as the language
    // says.
    let body = "function fill(xs, n) { for (var k = 0; k < n; k++) { xs[k] = k * 3 - 5 } return xs[0] + xs[n - 1] }
        function warm() { return fill(new Int32Array(4), 4) }";
    assert_eq!(
        hot(body, "var a = new Int32Array(4); fill(a, 4); a.join(',')"),
        "-5,-2,1,4"
    );
    // Narrowing on the way in is `ToInt32` and a truncation, and widening on the way out is signed
    // or unsigned by the array's kind.
    assert_eq!(
        hot(body, "var a = new Int8Array(4); fill(a, 4); a.join(',')"),
        "-5,-2,1,4"
    );
    assert_eq!(
        hot(body, "var a = new Uint8Array(4); fill(a, 4); a.join(',')"),
        "251,254,1,4"
    );
    assert_eq!(
        hot(body, "var a = new Float64Array(4); fill(a, 4); a.join(',')"),
        "-5,-2,1,4"
    );
    // Past the end of a typed array is `undefined` and not an error, and the body hands itself back
    // rather than reading memory nothing put there.
    assert_eq!(
        hot(body, "var a = new Int32Array(2); String(fill(a, 4))"),
        "NaN"
    );
    // A `Float32Array` keeps what a float can keep.
    let thirds =
        "function fill(xs, n) { for (var k = 0; k < n; k++) { xs[k] = 1 / 3 } return xs[0] }
        function warm() { return fill(new Float32Array(2), 2) }";
    assert_eq!(
        hot(thirds, "fill(new Float32Array(2), 2)"),
        "0.3333333432674408"
    );
}

#[test]
fn a_comparison_kept_in_a_slot_is_still_a_boolean() {
    // Held as a `1` or a `0`, which is what `true` and `false` are worth in arithmetic, so a body
    // may do sums with one. What it may not do is hand the register back as the value.
    assert_eq!(
        hot(
            "function warm(a, b) { var t = a < b; return t + 1 }",
            "warm(1, 2) + ',' + warm(2, 1)"
        ),
        "2,1"
    );
    assert_eq!(
        hot(
            "function warm(a, b) { var t = a < b; return t }",
            "warm(1, 2)"
        ),
        "true"
    );
    assert_eq!(
        hot(
            "function warm(a, b) { var t = a < b; if (t) { return 'yes' } return 'no' }",
            "warm(1, 2)"
        ),
        "yes"
    );
    assert_eq!(
        hot(
            "function warm(a, b) { var t = a === b; return t & 1 }",
            "warm(2, 2)"
        ),
        "1"
    );
}

#[test]
fn a_written_out_callee_does_not_take_a_mirrored_value_s_slot() {
    // The mirrored values and an inlined callee's slots both need addresses mid-walk, without
    // overlapping.
    let body = "var offset = 7;
        function twice(x) { return x * 2 }
        function thrice(x) { return x * 3 }
        function warm(n) {
          var total = 0;
          for (var k = 0; k < n; k++) { total = total + twice(k) + thrice(k) + offset }
          return total
        }";
    assert_eq!(hot(body, "warm(4)"), "58");
}

#[test]
fn the_short_circuit_jumps_keep_what_they_jump_with() {
    // `a || b` leaves its answer where it jumps and drops it where it does not, so the two ways out
    // are not the same depth, which the walk that gives every jump target its operands has to say.
    let body = "function warm(a, b) { return (a || b) + 1 }";
    assert_eq!(hot(body, "warm(0, 5) + ',' + warm(3, 5)"), "6,4");
    let both = "function warm(a, b) { return (a && b) * 2 }";
    assert_eq!(hot(both, "warm(0, 5) + ',' + warm(3, 5)"), "0,10");
    // What survives the jump stays readable on the other side, a boolean in a register too.
    let boolean = "function warm(a, b, c) { return (a < b) || c }";
    assert_eq!(
        hot(boolean, "warm(1, 2, 9) + ',' + warm(2, 1, 9)"),
        "true,9"
    );
    let second = "function warm(a, b, c) { return (a < b) && c }";
    assert_eq!(
        hot(second, "warm(2, 1, 9) + ',' + warm(1, 2, 9)"),
        "false,9"
    );
}

#[test]
fn the_remaining_operators_agree_with_the_interpreter() {
    assert_eq!(
        hot(
            "function warm(a, b) { return a % b }",
            "warm(7, 3) + ',' + warm(-7, 3)"
        ),
        "1,-1"
    );
    assert_eq!(
        hot("function warm(a, b) { return a % b }", "String(warm(7, 0))"),
        "NaN"
    );
    assert_eq!(
        hot("function warm(a) { return ~a }", "warm(5) + ',' + warm(-1)"),
        "-6,0"
    );
    assert_eq!(
        hot("function warm(a, b) { return a - b }", "warm(5, 2)"),
        "3"
    );
}

#[test]
fn a_property_of_a_property_is_read_without_the_interpreter() {
    // `a.b.c`, the object in the middle is one the generated code holds as bits, which is the one
    // thing this tier keeps that is not a double.
    let body = "function Point(x, y) { this.x = x; this.y = y }
        function Pair(a, b) { this.a = a; this.b = b }
        function reach(p) { return p.a.x + p.b.y }
        var it = new Pair(new Point(1, 2), new Point(3, 4));
        function warm() { return reach(it) }";
    assert_eq!(hot(body, "reach(it)"), "5");
    // Through the receiver as well.
    let method = "function Point(x, y) { this.x = x; this.y = y }
        function Holder(p) { this.p = p }
        Holder.prototype.sum = function () { return this.p.x + this.p.y };
        var it = new Holder(new Point(1, 2));
        function warm() { return it.sum() }";
    assert_eq!(hot(method, "it.sum()"), "3");
    // A layout the site has not learned hands the body back rather than answering wrongly.
    assert_eq!(
        hot(body, "reach(new Pair({ x: 9, y: 9 }, new Point(3, 4)))"),
        "13"
    );
    // And a property that is not there at all is `undefined`.
    assert_eq!(
        hot(body, "String(reach(new Pair(new Point(1, 2), {})))"),
        "NaN"
    );
}

#[test]
fn a_slot_may_hold_an_object() {
    // Walking a list, the slot holds a node, the comparison asks whether it is `null`, and the
    // property read hands back the next one. None of it is a double.
    let body = "function Node(v, next) { this.value = v; this.next = next }
        var head = null;
        for (var i = 0; i < 5; i++) head = new Node(i, head);
        function walk(n) {
          var total = 0, c = n;
          while (c !== null) { total = total + c.value; c = c.next }
          return total
        }
        function warm() { return walk(head) }";
    assert_eq!(hot(body, "walk(head)"), "10");
    // A node whose layout the site has not learned hands the body back rather than reading the
    // wrong slot.
    assert_eq!(hot(body, "walk({ value: 7, next: null })"), "7");
    // And `undefined` in the chain raises the interpreter's `TypeError` after the body hands itself
    // back.
    assert_eq!(
        hot(
            body,
            "try { walk({ value: 1, next: undefined }) } catch (e) { e.constructor.name }"
        ),
        "TypeError"
    );
}

#[test]
fn a_method_on_the_prototype_is_reached_the_way_the_interpreter_reaches_it() {
    // Methods live on the prototype, so a mirrored callee is resolved through the site's own line.
    let body = "function Box(n) { this.n = n }
        Box.prototype.twice = function () { return this.n * 2 };
        Box.prototype.sum = function (k) { var t = 0; for (var i = 0; i < k; i++) { t = t + this.twice() } return t };
        var it = new Box(3);
        function warm() { return it.sum(4) }";
    assert_eq!(hot(body, "it.sum(4)"), "24");
    // And a method reassigned on the prototype is the new one.
    assert_eq!(
        hot(
            body,
            "var a = it.sum(2); Box.prototype.twice = function () { return 100 }; a + ',' + it.sum(2)"
        ),
        "12,200"
    );
}

#[test]
fn a_guard_inside_a_comparison_hands_back_both_operands() {
    // `a === b` on two non-numbers hands the body back owing both operands.
    let body = "function warm(a, b) { return a === b ? 1 : 0 }";
    assert_eq!(
        hot(body, "warm('type', 'type') + ',' + warm('a', 'b')"),
        "1,0"
    );
    assert_eq!(
        hot(body, "var o = {}; warm(o, o) + ',' + warm({}, {})"),
        "1,0"
    );
    let mixed = "function warm(a, b) { return a !== b }";
    assert_eq!(
        hot(mixed, "warm('x', 'x') + ',' + warm('x', 'y')"),
        "false,true"
    );
    // And the same where one of them is a number, which is the shape that made the tier take the
    // body in the first place.
    let numbers = "function warm(a, b) { if (a === b) { return 'same' } return 'other' }";
    assert_eq!(
        hot(numbers, "warm(1, 1) + ',' + warm('x', 1)"),
        "same,other"
    );
}

#[test]
fn what_a_body_gives_up_on_it_gives_up_on_whole() {
    // Every operand an instruction held must come back, whichever guard inside it failed, as runs
    // under `ROCKJUMPER_JIT_STRESS` check too.
    let body = "function pair(xs, i) { return (xs[i] & 7) + (xs[i + 1] >> 1) }
        var a = [1, 2, 3, 4];
        function warm() { return pair(a, 0) }";
    assert_eq!(hot(body, "pair(a, 0) + ',' + pair(a, 2)"), "2,5");
    // Past the end is `undefined`, which `>>` makes zero, the body hands itself back and the
    // interpreter says so.
    assert_eq!(hot(body, "pair(a, 3)"), "4");
    assert_eq!(hot(body, "pair([1e12, 2], 0)"), "1");
}

/// A single activation must reach machine code. Repeated calls cannot hide a missing OSR path.
fn first_activation(source: &str, expected: &str) {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "the compiled program answers what the interpreter does"
    );
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the first activation never entered compiled code"
    );
    assert_eq!(
        run_under_stress(source),
        expected,
        "GC changed the OSR result"
    );
    assert_eq!(
        run_while_deoptimizing(source),
        expected,
        "interruption changed the OSR result"
    );
}

#[test]
fn osr_imports_locals_without_repeating_the_function_prologue() {
    first_activation(
        r"
        var starts = 0;
        function once(n) {
            starts++;
            var sum = 7, scale = 0.5;
            for (var i = 0; i < n; i++) sum += i & 7;
            // A future typed local has no incoming value at the first header.
            for (var j = 0; j < 10; j++) scale += 0.5;
            return starts + ':' + sum + ':' + scale;
        }
        once(20000)
    ",
        "1:70007:5.5",
    );
}

#[test]
fn osr_preserves_script_completion_and_global_bindings() {
    first_activation(
        "var sum = 9; for (var i = 0; i < 20000; i++) sum += i & 7; sum",
        "70009",
    );
}

#[test]
fn a_long_script_loop_pays_for_its_declarations_and_rechecks_call_targets() {
    first_activation(
        r"
        var a = 1, b = 2, c = 3, d = 4, e = 5, f = 6, g = 7, h = 8;
        function add(a, b) { return this.base + a + b; }
        var receiver = {base: 1};
        var sum = 0;
        for (var i = 0; i < 20000; i++) {
            sum += add.call(receiver, i, 1);
            if (i === 10000) {
                add.call = function (receiver, a, b) { return receiver.base + a + b + 3; };
            }
        }
        sum + a + b + c + d + e + f + g + h
    ",
        "200060033",
    );
}

#[test]
fn osr_imports_open_captured_scopes_and_survives_collection() {
    first_activation(
        r"
        function once(n) {
            var answer;
            { let seed = 3;
              function read() { return seed; }
              for (var i = 0; i < n; i++) { seed++; answer = read(); }
            }
            return answer;
        }
        once(20000)
    ",
        "20003",
    );
}

#[test]
fn osr_preserves_values_only_exception_handlers_read() {
    // The result is caught in a caller, so the OSR frame has to be unwound exactly once.
    first_activation(
        r"
        var finalized = 0;
        function once(n) {
            var remembered = 43;
            try {
                for (var i = 0; i < n; i++) {
                    if (i === 19999) throw 5;
                }
            } catch (error) { throw remembered + error; }
            finally { finalized++; }
        }
        function caller() { try { once(20000); } catch (error) { return error + ':' + finalized; } }
        caller()
    ",
        "48:1",
    );
}

#[test]
fn osr_preserves_constructor_receiver_arguments_and_new_target() {
    first_activation(
        r"
        var starts = 0;
        function Once(n) {
            'use strict';
            starts++;
            this.args = arguments;
            var sum = 0;
            for (var i = 0; i < n; i++) sum += i & 7;
            this.answer = sum + this.args[0];
            this.target = new.target === Once;
            return 17;
        }
        var result = new Once(20000);
        starts + ':' + result.answer + ':' + result.target + ':' + (result.args.length === 1)
    ",
        "1:90000:true:true",
    );
}

#[test]
fn osr_can_widen_after_an_integer_accumulator_overflows() {
    first_activation(
        r"
        function once(n) {
            var sum = 0;
            for (var i = 0; i < n; i++) sum += i;
            return sum;
        }
        once(100000)
    ",
        "4999950000",
    );
}

#[test]
fn a_compiled_loop_is_terminated_from_another_thread() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let handle = engine.interrupt();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle.terminate();
    });
    let result = engine.eval("function spin() { let i = 0; while (true) i = (i + 1) | 0; } spin()");
    stopper.join().expect("the stopping thread");
    assert!(result.is_err(), "the loop was not stopped");
    assert!(engine.is_terminating());
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the loop never ran compiled"
    );
}

#[test]
fn a_termination_passes_by_a_catch_compiled_code_runs_itself() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let _armed = engine.interrupt();
    engine.define_host_function("stop", 0, |engine, _, _| {
        engine.terminate();
        Ok(rockjumper::Value::UNDEFINED)
    });
    // `inner` is never compiled (`with`), so its loop's poll ends it with the termination, which
    // reaches `outer`'s compiled `catch` as a throw.
    let result = engine.eval(
        "var caught = 0; function inner(x) { with ({}) {} if (x) { stop(); for (;;) {} } throw 1; } \
         function outer(x) { try { inner(x); } catch (e) { caught++; } } \
         for (var i = 0; i < 20000; i++) outer(false); outer(true); caught = -1;",
    );
    assert!(result.is_err(), "the termination was caught");
    engine.cancel_termination();
    let caught = engine.eval("caught").expect("it reads");
    assert_eq!(
        caught,
        rockjumper::Value::int(20_000),
        "no catch saw the termination"
    );
    assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
}

#[test]
fn a_host_request_reaches_a_compiled_loop() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let handle = engine.interrupt();
    let served = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&served);
    engine.set_on_interrupt(Box::new(move |engine| {
        seen.set(true);
        engine.terminate();
    }));
    let asker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        handle.request();
    });
    let result = engine.eval("function spin() { let i = 0; while (true) i = (i + 1) | 0; } spin()");
    asker.join().expect("the asking thread");
    assert!(result.is_err(), "the loop was not stopped");
    assert!(served.get(), "the host's callback never ran");
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the loop never ran compiled"
    );
}

#[test]
fn osr_keeps_the_execution_limit_effective() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.set_step_budget(12000);
    let result =
        engine.eval_to_string("function forever() { var i = 0; while (true) i++; } forever()");
    assert!(result.is_err(), "OSR bypassed the execution limit");
    assert!(
        engine.jit_counters().compiled > 0,
        "the loop never reached compilation"
    );
}

#[test]
fn osr_native_calls_honor_allocation_pressure_with_live_arguments() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let result = engine
        .eval_to_string(
            r"
        function once() {
            var sum = 0;
            for (var i = 0; i < 30000; i++) {
                var text = ('item' + i).repeat(96);
                sum += text.length;
            }
            return sum;
        }
        once()
    ",
        )
        .unwrap();
    assert_eq!(result, "24853440");
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the allocating loop never entered compiled code"
    );
    assert!(
        engine.collections() >= 2,
        "native calls deferred the loop's allocation pressure"
    );
}

#[test]
fn osr_literal_allocations_collect_without_native_calls() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let result = engine
        .eval_to_string(
            r"
        var kept = null;
        function once() {
            var sum = 0;
            // Past the young generation's least size (`INITIAL_GC_THRESHOLD`), so the loop the
            // engine moves on to Peak code still makes its cells, and there they escape no further.
            for (var i = 0; i < 400000; i++) {
                var data = [{x: i}, {x: i + 1}];
                kept = data;
                sum += data[0].x & 7;
            }
            return sum;
        }
        once()
    ",
        )
        .unwrap();
    assert_eq!(result, "1400000");
    assert!(engine.jit_counters().loop_entries > 0);
    assert!(
        engine.collections() > 0,
        "compiled literals never serviced allocation pressure"
    );
}

/// Allocation pressure after compilation, both collection schedules running compiled calls.
fn collecting_calls(source: &str, expected: &str) {
    for every in [1, 17] {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        engine.stress_gc(every);
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "the compiled program answers what the interpreter does"
        );
        assert!(
            engine.jit_counters().entered > 0,
            "the test never made a compiled call"
        );
        assert!(engine.collections() > 0, "the test never collected");
    }
}

#[test]
fn a_string_a_loop_builds_is_the_name_it_spells() {
    let source = r"
        const object = { length: 'own', dup: 'dup!', x: 'one' };
        const map = new Map([['dup', 1], ['length', 2]]);
        function build(codes) { let s = ''; for (let i = 0; i < codes.length; i++) s += String.fromCharCode(codes[i]); return s; }
        const words = ['length', 'dup', 'x', 'unknownname', 'a b'];
        const codes = words.map((word) => [...word].map((c) => c.charCodeAt(0)));
        let out = [];
        for (let round = 0; round < 200; round++) {
            out = codes.map((c) => {
                const s = build(c);
                return [s, s === words[codes.indexOf(c)], object[s], map.get(s), s.length].join('/');
            });
        }
        out.join(',')
    ";
    collecting_calls(
        source,
        "length/true/own/2/6,dup/true/dup!/1/3,x/true/one//1,unknownname/true///11,a b/true///3",
    );
}

#[test]
fn a_map_set_of_a_held_key_in_compiled_code_is_the_built_ins() {
    let source = r"
        const keys = [1, 'name', {}, 0, 2.5];
        const map = new Map(keys.map((key, i) => [key, i]));
        function put(m, k, v) { return m.set(k, v); }
        let made = [];
        for (let round = 0; round < 300; round++) {
            for (let i = 0; i < keys.length; i++) put(map, keys[i], { round, i });
            put(map, -0, 'zero');
            made.push(new Array(8).fill(round));
        }
        put(map, 'fresh', 'new');
        const seen = [];
        for (const [key, value] of map) seen.push(typeof key === 'object' ? 'obj' : String(key), typeof value === 'object' ? value.round + '/' + value.i : value);
        [map.size, put(map, 1, 0) === map, seen.join(',')].join(';')
    ";
    collecting_calls(
        source,
        "6;true;1,299/0,name,299/1,obj,299/2,0,zero,2.5,299/4,fresh,new",
    );
}

#[test]
fn a_built_string_key_is_found_in_place_as_the_built_in_finds_it() {
    let source = r"
        function seed() { return 0; }
        const prefix = '/lib/' + ['x', 'y'][seed()];
        const paths = [];
        for (let i = 0; i < 6; i++) paths.push(prefix + '/file' + i + '.d.ts');
        const map = new Map(), set = new Set(), named = {};
        for (let i = 0; i < 6; i += 2) { map.set(paths[i], i); set.add(paths[i]); }
        function get(m, k) { return m.get(k); }
        function has(m, k) { return m.has(k); }
        function held(s, k) { return s.has(k); }
        function put(m, k, v) { return m.set(k, v); }
        const out = [];
        for (let round = 0; round < 300; round++) {
            for (let i = 0; i < 6; i++) {
                const again = prefix + '/file' + i + '.d.ts';
                const keyed = prefix + '/file' + i + '.d.ts';
                named[keyed] = i;
                const answer = [get(map, paths[i]), get(map, again), has(map, again), held(set, paths[i]), held(set, keyed), get(map, keyed)].join('/');
                if (round === 299) out.push(answer);
            }
            put(map, paths[2], round);
            put(map, prefix + '/file4.d.ts', 'four');
        }
        out.push(get(map, paths[2]), get(map, paths[4]), map.size, get(map, prefix + '/none'), has(map, prefix + '/none'));
        out.join(',')
    ";
    collecting_calls(
        source,
        "0/0/true/true/true/0,//false/false/false/,298/298/true/true/true/298,//false/false/false/,four/four/true/true/true/four,//false/false/false/,299,four,3,,false",
    );
}

#[test]
fn a_weak_map_set_in_compiled_code_is_the_built_ins() {
    let source = r"
        const objects = [{}, {}, {}];
        const symbol = Symbol('own');
        const weak = new WeakMap();
        function put(m, k, v) { return m.set(k, v); }
        for (let round = 0; round < 300; round++) {
            for (let i = 0; i < objects.length; i++) put(weak, objects[i], { round, i });
            put(weak, symbol, round);
        }
        const fresh = {};
        put(weak, fresh, 'new');
        const thrown = [1, 'text', Symbol.for('registered')].map((key) => {
            try { put(weak, key, 0); return 'kept'; } catch (error) { return error.constructor.name; }
        });
        [objects.map((o) => weak.get(o).round + '/' + weak.get(o).i).join(','), weak.get(symbol), weak.get(fresh), put(weak, fresh, 1) === weak, thrown.join(',')].join(';')
    ";
    collecting_calls(
        source,
        "299/0,299/1,299/2;299;new;true;TypeError,TypeError,TypeError",
    );
}

#[test]
fn collecting_compound_stores_do_not_restart_completed_coercions() {
    let source = r"
        var conversions = 0;
        var suffix = { valueOf: function () { conversions++; return 'b'; } };
        function append(file, data) {
            file.text += data;
            file.offset += 1;
            return file.text;
        }
        var file = { text: '', offset: 0 };
        for (var i = 0; i < 250; i++) append(file, 'a');
        for (var i = 0; i < 250; i++) append(file, suffix);
        file.text.length + ',' + file.offset + ',' + conversions
    ";
    let expected = "500,500,250";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn compiled_collection_throws_a_catchable_heap_limit_error() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine
        .eval_to_string(
            r"
        function allocate() {
            try {
                var first = {value: 123};
                return {value: first};
            } catch (e) {
                return e.name + ': ' + e.message;
            }
        }
        for (var i = 0; i < 600; i++) allocate();
    ",
        )
        .unwrap();
    assert!(engine.jit_counters().entered > 0);
    let deopts = engine.jit_counters().deopts;
    // Keep enough entries live for the collector's heap-budget check, without executing a
    // JavaScript loop that could take the interpreter's own heap-limit exit first.
    let mut roots = Vec::new();
    for _ in 0..(1 << 16) {
        let object = engine.new_ordinary_object();
        roots.push(rockjumper::Value::from_object(object));
    }
    let held = engine.root_all(&roots);
    engine.set_memory_budget(1);
    engine.collect();
    let result = engine.eval_to_string("allocate()").unwrap();
    assert_eq!(
        result.trim_matches(['"', '\'']),
        "RangeError: out of memory: the heap is full"
    );
    assert!(
        engine.jit_counters().deopts > deopts,
        "the compiled frame did not resume in its catch handler"
    );
    engine.set_memory_budget(usize::MAX);
    engine.unroot(held);
    engine.collect();
    assert_eq!(
        engine.eval_to_string("allocate().value.value").unwrap(),
        "123"
    );
}

#[test]
fn shared_call_stubs_reuse_contexts_with_and_without_captured_scopes() {
    // A function-valued parameter keeps invoke's target dynamic. Three targets reuse its call
    // records and activation, while collection invalidates records and recycles scope slots.
    let source = r"
        function plain(n) {
            var sum = 0;
            for (var k = 0; k < 4; k++) sum += n;
            return sum;
        }
        function make(seed) {
            return function (n) {
                var sum = seed.value;
                for (var k = 0; k < 4; k++) sum += n;
                return sum;
            };
        }
        function invoke(f, n) { return f(n); }
        var left = make({value: 3}), right = make({value: 7});
        var total = 0;
        for (var i = 0; i < 1000; i++) {
            total += invoke(plain, i) + invoke(left, i) + invoke(right, i);
        }
        for (var j = 0; j < 100; j++) total += invoke(make({value: j}), 2);
        total
    ";
    assert_eq!(run(source), "6009750");
    assert_eq!(run_while_deoptimizing(source), "6009750");
    collecting_calls(source, "6009750");
}

#[test]
fn shared_call_stubs_preserve_receivers_arguments_and_constructor_results() {
    let source = r"
        function Box(n) {
            'use strict';
            var sum = 0;
            for (var k = 0; k < 4; k++) sum += n;
            if (!new.target) return [this, arguments.length, arguments[2], sum].join(':');
            this.value = sum;
            this.target = new.target === Box;
            return n < 0 ? {value: -sum, target: 'replacement'} : 17;
        }
        function allocate(n) { return new Box(n); }
        function call(n) { return Box.call(null, n, 10, 11); }
        var result;
        for (var i = 0; i < 1000; i++) {
            result = allocate(i);
            call(i);
        }
        var replacement = allocate(-2);
        [result.value, result.target, replacement.value, replacement.target,
         call(3), Box.call.call(Box, 5, 2, 3, 4)].join('|')
    ";
    let expected = "3996|true|8|replacement|:3:11:12|5:3:4:8";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn a_fresh_closure_survives_collection_before_its_name_is_set() {
    collecting_calls(
        r"
        function make(n) {
            var named = function () { return n; };
            return named.name + ':' + named();
        }
        var answer;
        for (var i = 0; i < 1000; i++) answer = make(i);
        answer
    ",
        "named:999",
    );
}

#[test]
fn fresh_string_operands_survive_collection_before_reading_length() {
    collecting_calls(
        r"
        function width(n) { return ('entry' + n).repeat(256).toUpperCase().length; }
        var total = 0;
        for (var i = 0; i < 5000; i++) total += width(i);
        total
    ",
        "11235840",
    );
}

#[test]
fn a_compiled_activation_keeps_its_cached_arguments_alive() {
    collecting_calls(
        r"
        function remembered(n) {
            'use strict';
            arguments[0] = n + 1;
            var temporary = {x: n};
            return arguments[0] + temporary.x;
        }
        var answer;
        for (var i = 0; i < 1000; i++) answer = remembered(i);
        answer
    ",
        "1999",
    );
}

#[test]
fn live_property_caches_follow_new_shapes_and_overflow_slots() {
    collecting_calls(
        r"
        function batch(object) {
            var sum = 0;
            for (var i = 0; i < 256; i++) sum += object.value;
            return sum;
        }
        var initial = {value: 1};
        for (var n = 0; n < 200; n++) batch(initial);
        var total = 0;
        for (var shape = 0; shape < 20; shape++) {
            var object = {};
            for (var slot = 0; slot < shape + 4; slot++) object['p' + slot] = slot;
            object.value = shape;
            total += batch(object);
            object.value = shape + 1;
            total += batch(object);
        }
        total
    ",
        "102400",
    );
}

#[test]
fn live_property_caches_observe_prototypes_getters_and_proxies() {
    collecting_calls(
        r"
        function batch(object) {
            var sum = 0;
            for (var i = 0; i < 128; i++) sum += object.value;
            return sum;
        }
        var initial = {value: 1};
        for (var n = 0; n < 200; n++) batch(initial);
        var total = 0, object, prototype;
        for (var shape = 0; shape < 20; shape++) {
            prototype = {};
            for (var slot = 0; slot < shape + 4; slot++) prototype['p' + slot] = slot;
            prototype.value = shape + 1;
            object = Object.create(prototype);
            object['tag' + shape] = shape;
            total += batch(object);
            prototype.value = shape + 2;
            total += batch(object);
        }
        var seen = 0;
        Object.defineProperty(prototype, 'value', {
            configurable: true,
            get: function () { seen++; return {value: 30}.value; }
        });
        total += batch(object);
        Object.setPrototypeOf(object, {value: 31});
        total += batch(object);
        Object.defineProperty(object, 'value', {value: 32, configurable: true});
        total += batch(object);
        var proxy = new Proxy(object, {get: function () { return 33; }});
        total += batch(proxy);
        total + ':' + seen
    ",
        "72448:128",
    );
}

#[test]
fn numeric_compound_assignments_keep_conversions_and_merged_values() {
    let source = r"
function sum(values, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total += values[i & 3];
    return total;
}
function product(value, count) {
    var total = 1;
    for (var i = 0; i < count; i++) total *= value;
    return total;
}
function joined(flag) {
    var total = 0;
    for (var i = 0; i < 64; i++) total = flag && total + 0.5;
    return total;
}
var values = [0.25, 1.5, 2.75, 3.5];
for (var warm = 0; warm < 200; warm++) {
    sum(values, 64);
    product(0.5, 8);
    joined(true);
}
var numeric = sum(values, 64);
var calls = 0;
var converted = {valueOf: function () { calls++; return 2; }};
var objects = sum([converted, 1, converted, 3], 12);
var text = sum(['a', 1, 'a', 3], 8);
var nan = sum([NaN, 1, 2, 3], 8);
[numeric, objects, calls, text, nan !== nan, 1 / product(-0, 3),
 joined(false) === false, joined(true)].join(':')
";
    let expected = "128:24:6:0a1a3a1a3:true:-Infinity:true:32";
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_site_over_one_class_with_many_layouts_reads_new_ones_without_deopting() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    // Nodes of one class, each with a field of its own kind, an open set of layouts. Every node is
    // made before the read is compiled, so only the read can hand back.
    engine.eval_to_string(r"
        function Node(kind) { this.kind = kind; this.flags = kind; }
        var nodes = [];
        for (var k = 0; k < 12; k++) { var node = new Node(k); node['own' + k] = k; nodes.push(node); }
        function flagsOf(node) { return node.flags; }
        var sum = 0;
        for (var i = 0; i < 600; i++) sum += flagsOf(nodes[i % 6]);
    ").unwrap();
    assert!(engine.jit_counters().entered > 0);
    let deopts = engine.jit_counters().deopts;
    // Straight-line calls from the interpreter, no loop of the script's own is compiled to lose.
    let source = "flagsOf(nodes[6]) + flagsOf(nodes[7]) + flagsOf(nodes[8]) + flagsOf(nodes[9]) + flagsOf(nodes[10]) + flagsOf(nodes[11])";
    assert_eq!(engine.eval_to_string(source).unwrap(), "51");
    assert_eq!(engine.eval_to_string(source).unwrap(), "51");
    assert_eq!(
        engine.jit_counters().deopts,
        deopts,
        "a new layout of an open set handed back"
    );

    // Closed sets are still bet on, so a seventh layout loses, but a class's grown layouts read
    // through its base.
    let grown = "function Core(k) { this.flags = k; } function grown(k) { var core = new Core(k); for (var j = 0; j < k; j++) core['p' + j] = j; return core; }";
    let closed = [
        (
            "a class each",
            "",
            "new (eval('(function Kind' + k + '() { this.flags = ' + k + '; })'))()",
            true,
        ),
        ("an object as it grew", grown, "grown(k)", false),
        (
            "a literal each",
            "",
            "eval('({flags: ' + k + ', own' + k + ': 0})')",
            true,
        ),
    ];
    for (what, setup, make, bet) in closed {
        let mut engine = Engine::new();
        engine.stress_jit(7);
        engine
            .eval_to_string(&format!(
                r"
            {setup}
            var made = [];
            for (var k = 0; k < 7; k++) made.push({make});
            function flagsOf(node) {{ return node.flags; }}
            var sum = 0;
            for (var i = 0; i < 600; i++) sum += flagsOf(made[i % 6]);
        "
            ))
            .unwrap();
        let deopts = engine.jit_counters().deopts;
        assert_eq!(engine.eval_to_string("flagsOf(made[6])").unwrap(), "6");
        assert_eq!(
            engine.jit_counters().deopts > deopts,
            bet,
            "layouts of {what}: bet on, {bet}"
        );
    }
}

#[test]
fn changing_an_inlined_callee_costs_one_deopt_and_the_caller_made_again_keeps_a_fallback() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine
        .eval_to_string(
            r"
        function first(x) { return x + 1; }
        function second(x) { return x + 2; }
        var handler = first;
        function dispatch(x) { return handler(x); }
        for (var i = 0; i < 600; i++) dispatch(i);
    ",
        )
        .unwrap();
    assert!(engine.jit_counters().entered > 0);
    let deopts = engine.jit_counters().deopts;
    // A callee reached through a global is bet on, one other function costing a deopt.
    assert_eq!(
        engine
            .eval_to_string("handler = second; dispatch(40)")
            .unwrap(),
        "42"
    );
    assert!(
        engine.jit_counters().deopts <= deopts + 1,
        "a different callee cost more than one deopt"
    );
    engine
        .eval_to_string("for (var i = 0; i < 600; i++) dispatch(i);")
        .unwrap();
    let deopts = engine.jit_counters().deopts;
    assert_eq!(
        engine
            .eval_to_string("handler = first; dispatch(40)")
            .unwrap(),
        "41"
    );
    assert_eq!(
        engine
            .eval_to_string("handler = second; dispatch(40)")
            .unwrap(),
        "42"
    );
    assert_eq!(
        engine.jit_counters().deopts,
        deopts,
        "the caller made again did not keep its fallback"
    );
}

#[test]
fn inline_call_fallbacks_preserve_receivers_exceptions_and_live_values() {
    let source = r"
        function original(x) { return this.value + x; }
        var prototype = {method: original};
        var object = Object.create(prototype);
        object.value = 10;
        function inner(object, x) { return object.method(x); }
        function outer(object, x) { return inner(object, x) + 1; }
        for (var i = 0; i < 600; i++) outer(object, i);
        function changed(x) {
            var live = {value: this.value};
            var rows = [];
            for (var j = 0; j < 40; j++) rows.push({value: j});
            return live.value + arguments[0] + rows[39].value;
        }
        var total = 0;
        for (var i = 0; i < 200; i++) {
            prototype.method = i & 1 ? original : changed;
            total += outer(object, i & 7);
        }
        prototype.method = Math.abs;
        var native = outer(object, -5);
        prototype.method = function(x) { return this.value + x; }.bind({value: 30});
        var bound = outer(object, 2);
        var seen = 0;
        prototype.method = new Proxy(original, {apply: function(target, receiver, args) {
            seen += receiver === object ? 1 : 1000;
            return target.call(receiver, args[0]) + 3;
        }});
        var proxied = outer(object, 2);
        prototype.method = function(x) { throw {value: x, receiver: this}; };
        var caught = false;
        try { outer(object, 17); }
        catch (error) { caught = error.value === 17 && error.receiver === object; }
        prototype.method = original;
        [total, native, bound, proxied, seen, caught, outer(object, 2)].join(':')
    ";
    let expected = "6800:6:33:16:1:true:13";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn nested_this_calls_preserve_receivers_overrides_and_getters() {
    let source = r"
        function Meter(value) { this.value = value; }
        Meter.prototype.read = function() { return this.value; };
        Meter.prototype.add = function(value) { this.value += value; return this.read(); };
        Meter.prototype.step = function(value) { return this.add(value) + this.read(); };
        function invoke(object, value) { return object.step(value); }
        var first = new Meter(0), second = new Meter(0);
        for (var i = 0; i < 600; i++) invoke(i & 1 ? first : second, 1);
        first.value = 3; second.value = 8;
        var a = invoke(first, 2), b = invoke(second, 3);
        first.read = function() { return this.value + 100; };
        var own = invoke(first, 1);
        Meter.prototype.read = function() { return this.value * 2; };
        var changed = invoke(second, 1);
        var reads = 0;
        Object.defineProperty(first, 'read', {configurable: true, get: function() {
            reads++;
            return function() { return this.value + 7; };
        }});
        var getter = invoke(first, 2);
        function capture() { return () => this.read(); }
        var fixed = capture.call(second);
        function arrow() { return fixed(); }
        for (var i = 0; i < 600; i++) arrow();
        second.value = 13;
        var lexical = arrow();
        [a, b, own, changed, getter, reads, lexical].join(':')
    ";
    let expected = "10:22:212:48:30:2:26";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn nested_this_calls_keep_strict_and_sloppy_primitive_receivers_distinct() {
    let source = r"
        Number.prototype.read = function() { return this; };
        Number.prototype.chain = function() { return this.read(); };
        Number.prototype.strictRead = function() { 'use strict'; return this; };
        Number.prototype.strictChain = function() { 'use strict'; return this.strictRead(); };
        function sloppy(value) { return value.chain(); }
        function strict(value) { return value.strictChain(); }
        var ordinary = Object.create(Number.prototype);
        for (var i = 0; i < 600; i++) { sloppy(ordinary); strict(ordinary); }
        var correct = true;
        for (var i = 0; i < 400; i++) {
            if (i & 1) {
                correct = correct && sloppy(ordinary) === ordinary && strict(ordinary) === ordinary;
            } else {
                var boxed = sloppy(i);
                correct = correct && typeof boxed === 'object'
                    && Number.prototype.valueOf.call(boxed) === i && strict(i) === i;
            }
        }
        correct
    ";
    assert_eq!(run(source), "true");
    collecting_calls(source, "true");
    assert_eq!(run_while_deoptimizing(source), "true");
}

#[test]
fn typed_inline_loops_restore_nested_frames_across_calls_and_deopts() {
    let source = r"
        function leaf(n, box) {
            var whole = 3, fraction = 0.5;
            for (var j = 0; j < n; j++) {
                whole += j;
                fraction += 0.25;
                if (j === 2) box.touch;
            }
            return whole + fraction;
        }
        function middle(n, box) {
            var sum = 0.25;
            sum += leaf(n, box);
            sum += leaf(n, box);
            sum += leaf(n, box);
            return sum;
        }
        function invoke(n, box) {
            var kept = box, whole = 7, fraction = 0.125;
            var answer = middle(n, box);
            return whole + fraction + answer + kept.value;
        }
        var box = {value: 0, get touch() { this.value += 2; }};
        for (var i = 0; i < 600; i++) invoke(4, box);
        box.value = 0;
        var a = invoke(5, box), b = invoke(1, box);
        Object.defineProperty(box, 'touch', {get: function() {
            this.extra = new Array(30).fill(2); this.value += this.extra[4];
        }});
        var c = invoke(4, box);
        Object.defineProperty(box, 'touch', {get: function() { this.value += 2; throw 'stop'; }});
        var failed = false;
        try { invoke(5, box); } catch (error) { failed = error === 'stop'; }
        [a, b, c, failed, box.value, box.extra.length].join(':')
    ";
    let expected = "57.625:24.625:50.875:true:14:30";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn typed_inline_siblings_reuse_high_physical_slots_with_different_representations() {
    // Sibling inline frames reuse VM offsets past the outer frame's 64-bit type masks.
    let declarations = (0..66)
        .map(|i| format!("v{i} = {i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let total = (0..66)
        .map(|i| format!("v{i}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let source = r"
        function integer(flag) {
            var value = 40;
            for (var i = 0; i < 3; i++) value += i;
            return flag ? value : value + 1;
        }
        function fraction(flag) {
            var value = 0.25;
            for (var i = 0; i < 3; i++) value += 0.5;
            return flag ? value : value + 0.25;
        }
        function object(flag) {
            var value = {n: 7};
            if (flag) value.n++;
            return value.n;
        }
        function wide(flag) {
            DECLARATIONS
            var a = integer(flag), b = fraction(flag), c = object(flag);
            return a + b + c + TOTAL;
        }
        for (var i = 0; i < 600; i++) wide(i & 1);
        [wide(false), wide(true)].join(':')
    "
    .replace("DECLARATIONS", &format!("var {declarations};"))
    .replace("TOTAL", &total);
    let expected = "2198:2197.75";
    assert_eq!(run(&source), expected);
    collecting_calls(&source, expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn typed_inline_exception_exits_preserve_the_correct_activation() {
    let source = r"
        function integer(fail) {
            var value = 40;
            value += 1;
            value += 2;
            JSON.parse(fail ? '!' : '0');
            return value;
        }
        function fraction(fail) {
            var value = 0.25;
            value += 0.5;
            value += 1;
            JSON.parse(fail ? '!' : '0');
            return value;
        }
        function invoke(which) {
            var before = 7, live = {n: 13};
            try {
                before += integer(which === 1);
                before += fraction(which === 2);
                return before + live.n;
            } catch (error) {
                return before + live.n + (error instanceof SyntaxError ? 100 : 1000);
            }
        }
        for (var i = 0; i < 600; i++) invoke(0);
        [invoke(0), invoke(1), invoke(2), invoke(0)].join(':')
    ";
    let expected = "64.75:120:163:64.75";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn typed_inline_slots_do_not_expose_dead_handles_from_an_earlier_callee() {
    let source = r"
        function heap() {
            var value = {n: 1}, a = {n: 2}, b = {n: 3}, c = {n: 4};
            return value.n + a.n + b.n + c.n;
        }
        function numeric() {
            var value = 1;
            var created = [];
            return value + created.length;
        }
        function invoke() {
            var a = heap();
            var trigger = [];
            var b = numeric();
            return a + b + trigger.length;
        }
        for (var i = 0; i < 600; i++) invoke();
        invoke()
    ";
    assert_eq!(run(source), "11");
    collecting_calls(source, "11");
    assert_eq!(run_while_deoptimizing(source), "11");
}

#[test]
fn inline_argument_types_survive_loops_without_constraining_reassigned_parameters() {
    let source = r"
        function stable(n, object) {
            var sum = 0;
            for (var i = 0; i < n; i++) sum += object.value;
            return sum;
        }
        function changing(n) {
            for (var i = 0; i < 2; i++) { if (i === 1) n = 'x'; }
            return n;
        }
        function dividing(n) {
            for (var i = 0; i < 2; i++) n /= 2;
            return n;
        }
        function reciprocal(n) {
            for (var i = 0; i < 2; i++) { if (i === 1) return 1 / n; }
        }
        function invoke() {
            return [stable(4, {value: 3}), changing(4), dividing(10), reciprocal(-0), reciprocal(NaN)].join(':');
        }
        for (var i = 0; i < 600; i++) invoke();
        invoke()
    ";
    let expected = "12:x:2.5:-Infinity:NaN";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn mutable_inline_numeric_parameters_preserve_number_boundaries() {
    let source = r"
        function increment(value, count) {
            while (count-- > 0) value++;
            return value;
        }
        function halve(value, count) {
            while (count-- > 0) value *= 0.5;
            return value;
        }
        function invoke(value, count, fractional) {
            return fractional ? halve(value, count) : increment(value, count);
        }
        for (var i = 0; i < 600; i++) {
            invoke(8, 3, false); invoke(8.5, 3, true);
        }
        var nan = invoke(NaN, 2, true);
        [invoke(2147483647, 2, false), invoke(-2147483648, 1, false),
         1 / invoke(-0, 2, true), 1 / invoke(-0, 0, false),
         invoke(Infinity, 2, true), invoke(-Infinity, 2, false), nan !== nan,
         invoke(3.5, 2, false), invoke(3, 2, true)].join(':')
    ";
    let expected = "2147483649:-2147483647:-Infinity:-Infinity:Infinity:-Infinity:true:5.5:0.75";
    collecting_calls(source, expected);
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.stress_jit(1);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    assert!(
        engine.jit_counters().deopts > 0,
        "mutated numeric parameters must survive an actual loop handback"
    );
}

#[test]
fn mutable_inline_parameter_guards_preserve_coercion_and_effect_order() {
    let source = r"
        function advance(value, count, box) {
            box.enter;
            while (count-- > 0) {
                value += 1;
                if (count === 1) box.value = value;
            }
            return value;
        }
        function invoke(value, count, box) {
            var live = {stamp: 41};
            var answer = advance(value, count, box);
            if (live.stamp !== 41) throw 'lost caller object';
            return answer;
        }
        var box = {enter: 0, value: 0};
        for (var i = 0; i < 600; i++) invoke(7, 2, box);
        var log = '', conversions = 0, reads = 0, countConversions = 0;
        Object.defineProperty(box, 'enter', {get: function() { log += '>enter'; }});
        Object.defineProperty(box, 'value', {set: function(value) { log += '>set:' + value; }});
        // The first changed call admits the first argument and refuses the second.
        var counted = invoke(1, {valueOf: function() {
            countConversions++; log += '>count';
            this.kept = new Array(17).fill(box);
            return 2;
        }}, box), countOrder = log;
        log = '';
        var input = {get item() {
            reads++; log += 'arg';
            return {valueOf: function() { conversions++; log += '>coerce'; return 7; }};
        }};
        var converted = invoke(input.item, 2, box), ordered = log;
        log = '';
        var token = {}, failed = false;
        try { invoke({valueOf: function() {
            conversions++; log += '>throw'; throw token;
        }}, 2, box); } catch (error) { failed = error === token; }
        var throwOrder = log;
        log = '';
        var countFailed = false;
        try { invoke(3, {valueOf: function() {
            countConversions++; log += '>countThrow';
            this.kept = new Array(17).fill(box);
            throw token;
        }}, box); } catch (error) { countFailed = error === token; }
        var countThrowOrder = log;
        var text = invoke('x', 2, box);
        [converted, reads, conversions, ordered, counted, countConversions,
         countOrder, failed, throwOrder, countFailed, countThrowOrder, text].join('|')
    ";
    let expected = "9|1|2|arg>enter>coerce>set:8|3|2|>enter>count>set:2|true|>enter>throw|true|>enter>countThrow|x11";
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn mutable_inline_parameters_restore_nested_siblings_after_gc_callbacks() {
    // The nested leaf frames reuse physical slots beyond the caller's type-mask width.
    // Accessors provide callbacks without making the loop contain an explicit Call opcode.
    let declarations = (0..66)
        .map(|i| format!("v{i} = {i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let total = (0..66)
        .map(|i| format!("v{i}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let source = r"
        function integer(value, count, box) {
            while (count-- > 0) {
                value += 1;
                if (count === 1) { box.value = value; box.touch; }
            }
            return value;
        }
        function fraction(value, count, box) {
            while (count-- > 0) {
                value *= 0.5;
                if (count === 1) { box.value = value; box.touch; }
            }
            return value;
        }
        function middle(value, count, box) {
            return integer(value, count, box) + fraction(value + 0.5, count, box);
        }
        function wide(box) {
            DECLARATIONS
            var live = {value: 11};
            var a = middle(4, 3, box), b = integer(20, 2, box);
            return a + b + live.value + TOTAL;
        }
        var hits = 0, failAt = 0, token = {}, active = false;
        var box = {value: 0, kept: null, get touch() {
            if (active) {
                hits++;
                this.kept = [{value: this.value}, new Array(16).fill(this.value)];
                if (hits === failAt) throw token;
            }
        }};
        for (var i = 0; i < 600; i++) wide(box);
        active = true;
        var first = wide(box), firstHits = hits;
        hits = 0; failAt = 3;
        var failed = false;
        try { wide(box); } catch (error) { failed = error === token; }
        var partial = box.kept[0].value;
        failAt = 0;
        var again = wide(box);
        [first, firstHits, failed, partial, again, hits, box.kept[1].length].join(':')
    "
    .replace("DECLARATIONS", &format!("var {declarations};"))
    .replace("TOTAL", &total);
    let expected = "2185.5625:3:true:21:2185.5625:6:16";
    collecting_calls(&source, expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn cached_fields_observe_alias_writes_and_descriptor_changes() {
    let source = r"
        function readAndWrite(a, b, value) {
            var before = a.x + a.x;
            b.x = value;
            return before + a.x + a.x;
        }
        var a = {x: 1}, b = {x: 2};
        for (var i = 0; i < 600; i++) readAndWrite(a, b, i);
        var first = readAndWrite(a, a, 3), second = readAndWrite(a, b, 5);
        Object.defineProperty(b, 'x', {set: function(value) {
            a.x = value * 2;
            this.kept = [a, {value: value}];
        }});
        var third = readAndWrite(a, b, 7), hits = 0;
        Object.defineProperty(a, 'x', {get: function() { return ++hits; }});
        var fourth = readAndWrite(a, b, 2);
        [first, second, third, fourth, hits, b.kept[1].value].join(':')
    ";
    let expected = "8:12:34:10:4:2";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn cached_fields_are_invalidated_by_getters_and_prototype_mutations() {
    let source = r"
        function read(o) { return o.x + o.touch + o.x + o.y + o.y; }
        function inherited(o) { return o.x + o.x + o.y + o.y; }
        var o = {x: 1, y: 3, touch: 0}, prototype = {x: 4, y: 8};
        var child = Object.create(prototype);
        for (var i = 0; i < 600; i++) { read(o); inherited(child); }
        Object.defineProperty(o, 'touch', {get: function() {
            this.x++;
            delete this.y;
            this.y = this.x + 5;
            this.kept = [{value: this.x}];
            return 4;
        }});
        var first = read(o), second = read(o), third = inherited(child);
        prototype.x = 9;
        var fourth = inherited(child);
        Object.setPrototypeOf(child, {x: 3, y: 5});
        [first, second, third, fourth, inherited(child)].join(':')
    ";
    let expected = "21:25:24:34:16";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn cached_receiver_addresses_do_not_cross_joins_or_allocations() {
    let source = r"
        function around(a, b, flag) {
            var first = a.x + a.x;
            var chosen = flag ? b : a;
            var middle = chosen.x + chosen.x;
            var spare = [{x: first}, {x: middle}];
            return first + chosen.x + chosen.x + spare[0].x + spare[1].x;
        }
        var a = {x: 1}, b = {x: 3};
        for (var i = 0; i < 600; i++) around(a, b, i & 1);
        [around(a, b, true), around(a, b, false), around(b, a, true)].join(':')
    ";
    let expected = "16:8:16";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn accessor_callbacks_refresh_array_spans_before_compiled_access_continues() {
    let source = r"
        var values = [2, 4, 6];
        var reader = {get touch() { values.pop(); return 0; }};
        var writer = {set touch(value) { values.pop(); }};
        function read(array, object) {
            var first = array[2];
            var ignored = object.touch;
            var second = array[2];
            return first === 6 && second === undefined;
        }
        function write(array, object) {
            var first = array[2];
            object.touch = 0;
            var second = array[2];
            return first === 6 && second === undefined;
        }
        var bad = 0;
        for (var i = 0; i < 600; i++) {
            if (!read(values, reader)) bad++;
            values.push(6);
            if (!write(values, writer)) bad++;
            values.push(6);
        }
        bad
    ";
    assert_eq!(run(source), "0");
    collecting_calls(source, "0");
    assert_eq!(run_while_deoptimizing(source), "0");
}

#[test]
fn array_initializers_keep_identity_holes_and_their_own_constant_pool() {
    let source = r#"
        function first() { return [7, 2.5, "\ud800", "ok", , true, null]; }
        function second() { return ["other", 8]; }
        function warm() {
            var a = first(), b = first(), c = second();
            a[0] = 99;
            a[4] = 12;
            c[0] = "changed";
            return b[0] + ":" + b[1] + ":" + b[2].charCodeAt(0) + ":" +
                (4 in b) + ":" + b[5] + ":" + b[6] + ":" + second()[0];
        }
        for (var i = 0; i < 700; i++) warm();
        warm()
    "#;
    let expected = "7:2.5:55296:false:true:null:other";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_groups_preserve_spread_order_abrupt_completion_and_holes() {
    let source = r#"
        var log = "";
        function mark(name) { log += name; return {name: name}; }
        function fail() { log += "!"; throw new Error("stop"); }
        var iterable = {
            [Symbol.iterator]: function () {
                log += "i";
                var count = 0;
                return { next: function () {
                    log += "n";
                    return count++ === 0 ? {value: mark("s"), done: false} : {done: true};
                }};
            }
        };
        function warm(stop) {
            log = "";
            try {
                var a = [1, 2, mark("a"), mark("b"), ...iterable,
                    mark("c"), , stop ? fail() : mark("d")];
                return a.length + ":" + (6 in a) + ":" + a[2].name + ":" + a[3].name +
                    ":" + a[4].name + ":" + a[5].name + ":" + a[7].name + ":" + log;
            } catch (error) { return log; }
        }
        for (var i = 0; i < 700; i++) warm(false);
        warm(false) + "|" + warm(true)
    "#;
    let expected = "8:false:a:b:s:c:d:abinsncd|abinsnc!";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_groups_root_temporary_values_across_multiple_operand_batches() {
    let elements = (0..140)
        .map(|index| match index {
            63 | 64 | 127 => String::new(),
            0 | 62 | 65 | 128 | 139 => format!("make({index})"),
            _ => index.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        r#"
        function make(i) {{ return {{i: i, text: "value-" + i}}; }}
        function wide() {{ return [{elements}]; }}
        var a;
        for (var i = 0; i < 1000; i++) a = wide();
        var total = 0;
        for (var j = 0; j < a.length; j++) {{
            if (j in a) total += typeof a[j] === "object" ? a[j].i : a[j];
        }}
        a.length + ":" + total + ":" + (63 in a) + ":" + (64 in a) + ":" +
            (127 in a) + ":" + a[139].text
    "#
    );
    let expected = "140:9476:false:false:false:value-139";
    assert_eq!(run(&source), expected);
    collecting_calls(&source, expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn unreached_array_descriptors_keep_strings_alive_across_collections() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.stress_gc(1);
    engine
        .eval_to_string(
            r#"
        globalThis.later = function () {
            return ["kept only by the descriptor", "\ud800", "🍂", , 1.25, true];
        };
        "ready"
    "#,
        )
        .unwrap();
    engine.collect();
    assert_eq!(
        engine
            .eval_to_string(
                r#"
        for (var i = 0; i < 700; i++) later();
        var a = later();
        a[0] = "changed";
        var b = later();
        b[0] + ":" + b[1].charCodeAt(0) + ":" + b[2].codePointAt(0) + ":" +
            (3 in b) + ":" + b[4] + ":" + b[5]
    "#
            )
            .unwrap()
            .trim_matches(['"', '\'']),
        "kept only by the descriptor:55296:127810:false:1.25:true"
    );
    assert!(engine.jit_counters().entered > 0);
}

#[test]
fn object_initializers_preserve_duplicate_order_names_and_independent_descriptors() {
    let source = r"
        var log = '';
        function mark(n) { log += n; return n; }
        Object.defineProperty(Object.prototype, 'a', {set: function () {
            throw new Error('an initializer called an inherited setter');
        }, configurable: true});
        function first() {
            return {a: mark(1), b: function () {}, a: mark(3), c: class {},
                d: mark(4), e: 5, f: 6, g: 7, h: 8};
        }
        function second() { return {other: 9, tail: 10}; }
        function warm() {
            log = '';
            var a = first(), b = first(), c = second();
            delete a.a;
            Object.defineProperty(a, 'e', {get: function () { return 99; }});
            a.h = 100;
            c.other = 20;
            var descriptor = Object.getOwnPropertyDescriptor(b, 'a');
            return [log, b.a, b.b.name, b.c.name, b.e, b.h, second().other,
                Object.keys(b).join(','), descriptor.writable, descriptor.enumerable,
                descriptor.configurable].join(':');
        }
        for (var i = 0; i < 700; i++) warm();
        warm()
    ";
    let expected = "134134:3:b:c:5:8:9:a,b,c,d,e,f,g,h:true:true:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn object_initializers_root_partial_storage_across_callbacks_and_suspension() {
    let source = r"
        var log = '';
        function make(n, stop) {
            log += n;
            if (stop) throw new Error('stop');
            return {number: n, text: 'field-' + n};
        }
        function build(stop) {
            return {a: make(1), b: make(2), c: make(3), d: make(4),
                e: make(5, stop), f: make(6), g: make(7), h: make(8)};
        }
        function* paused() {
            return {a: make(1), b: make(2), c: make(3), d: yield 'pause',
                e: make(5), f: make(6), g: make(7), h: make(8)};
        }
        function warm(stop) {
            log = '';
            try {
                var a = build(stop), generator = paused();
                var first = generator.next().value;
                var b = generator.next(make(4)).value;
                return [a.a.text, a.h.number, first, b.d.text, b.h.number, log].join(':');
            } catch (error) { return log + '!'; }
        }
        for (var i = 0; i < 700; i++) warm(false);
        warm(false) + '|' + warm(true)
    ";
    let expected = "field-1:8:pause:field-4:8:1234567812345678|12345!";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn object_initializers_keep_dictionary_and_special_literal_semantics() {
    let fields = (0..64)
        .map(|index| format!("k{index}: n + {index}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!(
        r"
        function shared(n) {{ return {{{fields}}}; }}
        function dictionary(n) {{ return {{{fields}, k64: n + 64}}; }}
        var __proto__ = 17;
        function warm(n) {{
            var a = shared(n), b = shared(n), c = dictionary(n), d = dictionary(n);
            delete a.k63;
            a.extra = 99;
            delete c.k0;
            c.other = 100;
            var nullProto = {{__proto__: null, value: n}};
            var shorthand = {{__proto__, value: n}};
            var special = {{get x() {{ return this.y; }}, y: n, method() {{ return super.valueOf() === this; }},
                ['dynamic']: n + 1, 0: n + 2}};
            return [Object.keys(b).length, b.k63, Object.keys(d).length, d.k0, d.k64,
                Object.getPrototypeOf(nullProto) === null, shorthand.__proto__,
                Object.getPrototypeOf(shorthand) === Object.prototype, special.x,
                special.method(), special.dynamic, special[0]].join(':');
        }}
        for (var i = 0; i < 700; i++) warm(i);
        warm(3)
    "
    );
    let expected = "64:66:65:3:67:true:17:true:3:true:4:5";
    assert_eq!(run(&source), expected);
    collecting_calls(&source, expected);
    assert_eq!(run_while_deoptimizing(&source), expected);
}

#[test]
fn object_initializer_descriptors_and_weak_layouts_survive_collections() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.stress_gc(1);
    engine
        .eval_to_string(
            r"
        globalThis.later = function (n) {
            return {'kept only by the descriptor': n, '\ud800': n + 1, '🍂': n + 2,
                tail: {value: n + 3}};
        };
        'ready'
    ",
        )
        .unwrap();
    engine.collect();
    let source = r"
        for (var i = 0; i < 700; i++) {
            var previous = later(i);
            Object.setPrototypeOf(previous, null);
            delete previous.tail;
            previous = null;
        }
        var fresh = later(7);
        [fresh['kept only by the descriptor'], fresh['\ud800'], fresh['🍂'], fresh.tail.value,
            Object.getPrototypeOf(fresh) === Object.prototype].join(':')
    ";
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "7:8:9:10:true"
    );
    engine.eval_to_string("fresh = null; 'cleared'").unwrap();
    engine.collect();
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "7:8:9:10:true"
    );
    assert!(engine.jit_counters().entered > 0);
}

#[test]
fn forwarded_calls_preserve_arity_receivers_and_constructor_results() {
    let source = r"
        var receiver = {tag: 'held'};
        function leaf(a, b, c) {
            'use strict';
            var sum = 0;
            for (var j = 0; j < 3; j++) sum += (a || 0) + (b || 0) + (c || 0);
            return [this === null ? 'null' : typeof this, arguments.length,
                String(arguments[3]), sum].join(':');
        }
        function forward() { return leaf.apply(receiver, arguments); }
        function Box() { this.initialize.apply(this, arguments); }
        Box.prototype.initialize = function (n) {
            this.value = n;
            this.plain = new.target === undefined;
            return {ignored: true};
        };
        for (var i = 0; i < 800; i++) { forward(1, 2, 3, 4); new Box(i); }
        var a = forward(), b = forward(2), c = forward(1, 2, 3, 9);
        receiver = null;
        var d = forward(2, 3);
        receiver = 7;
        var e = forward(3, 4, 5), box = new Box(17);
        [a, b, c, d, e, box.value, box.plain, box instanceof Box].join('|')
    ";
    let expected = "object:0:undefined:0|object:1:undefined:6|object:4:9:18|null:2:undefined:15|number:3:undefined:36|17|true|true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn forwarded_calls_keep_operands_for_replaced_native_bound_and_proxy_targets() {
    let source = r"
        var receiver = {value: 7}, hits = 0;
        function plain(a, b) { hits++; return this.value + a + b; }
        function alternate(a, b) { hits++; return this.value + a * b; }
        var target = plain;
        function forward() {
            try { return target.apply(receiver, arguments); }
            catch (error) { return error instanceof TypeError ? 'type' : error.message; }
        }
        for (var i = 0; i < 800; i++) forward(2, 3);
        hits = 0;
        var result = [forward(2, 3)];
        target = alternate;
        result.push(forward(2, 3));
        alternate.apply = function (ctx, args) {
            var extra = [{value: 40}];
            args[0] += 10;
            return [ctx === receiver, Array.isArray(args), args.length, args[0], extra[0].value].join(':');
        };
        result.push(forward(2, 3));
        delete alternate.apply;
        result.push(forward(2, 3));
        target = plain.bind({value: 10}, 4);
        result.push(forward(2, 3));
        target = new Proxy(plain, {apply: function (fn, ctx, args) {
            return fn.call(ctx, args[0] + 1, args[1] + 1);
        }});
        result.push(forward(2, 3));
        target = Math.max;
        result.push(forward(2, 3));
        target = {apply: Function.prototype.apply};
        result.push(forward(2, 3));
        target = function () { throw new Error('stop'); };
        result.push(forward(2, 3));
        target = plain;
        result.push(forward(2, 3), hits);
        result.join('|')
    ";
    let expected = "12|13|true:false:2:12:40|13|16|14|3|type|stop|12|6";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn forwarded_calls_root_wide_and_nested_arguments_across_growth_and_deoptimization() {
    let source = r"
        function leaf(first) {
            var tail = arguments[arguments.length - 1];
            var temporary = [{value: first.value + 1}, {value: tail.value + 2}];
            var sum = 0;
            for (var j = 0; j < 4; j++) sum += temporary[0].value + temporary[1].value;
            if (first.value < 0) throw new Error('negative');
            return arguments.length + ':' + sum + ':' + tail.text;
        }
        function inner() { return leaf.apply(this, arguments); }
        function outer() {
            var before = {value: 19};
            try { return before.value + ':' + inner.apply(this, arguments); }
            catch (error) { return before.value + ':' + error.message; }
        }
        var first = {value: 3}, last = {value: 7, text: 'kept'};
        for (var i = 0; i < 800; i++) outer(first, last);
        var wide = new Array(2048);
        for (var k = 0; k < wide.length; k++) wide[k] = {value: k, text: 'tail-' + k};
        var result = outer.apply(null, wide);
        var failed = outer({value: -1}, last);
        [result, failed, outer(first, last)].join('|')
    ";
    let expected = "19:2048:8200:tail-2047|19:negative|19:2:52:kept";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn forwarded_calls_recognize_local_and_this_reads_without_losing_this_coercion() {
    let source = r"
        var receiver = {value: 9};
        function leaf(a, b) { return typeof this + ':' + this.valueOf() + ':' + (a + b); }
        function local() { var target = leaf; return target.apply(receiver, arguments); }
        function viaThis() { return this.apply(receiver, arguments); }
        for (var i = 0; i < 800; i++) { local(2, 3); viaThis.call(leaf, 4, 5); }
        receiver = 7;
        var a = local(2, 3), b = viaThis.call(leaf, 4, 5);
        receiver = null;
        var c = local(2, 3);
        receiver = undefined;
        var d = viaThis.call(leaf, 4, 5);
        [a, b, c.indexOf('object:') === 0, d.indexOf('object:') === 0].join('|')
    ";
    let expected = "object:7:5|object:7:9|true|true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn forwarded_calls_observe_arguments_exposed_by_an_earlier_custom_apply() {
    let source = r"
        var saved, hits = 0;
        var target = function (n) { return n + arguments.length * 100; };
        var original = Function.prototype.apply;
        target.apply = original;
        function forward() {
            var total = 0;
            for (var k = 0; k < 3; k++) total += target.apply(null, arguments);
            return total;
        }
        for (var i = 0; i < 800; i++) forward(1, 2);
        target.apply = function (receiver, args) {
            saved = args;
            args.length = 1;
            Object.defineProperty(args, '0', {get: function () {
                var live = [{value: 9}];
                return live[0].value + hits++;
            }});
            target.apply = original;
            return 4;
        };
        var answer = forward(1, 2);
        [answer, hits, saved.length].join(':')
    ";
    let expected = "223:2:1";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn argument_calls_forward_multiple_sites_and_builtin_aliases() {
    let source = r"
        function first(a, b) { this.left = a; this.right = b; return a + b; }
        function second(a, b) { this.total = this.left + this.right + a * b; return this.total; }
        function Pair() {
            first.apply(this, arguments);
            second.apply(this, arguments);
        }
        first.invoke = Function.prototype.apply;
        second.invoke = Function.prototype.apply;
        var state = {left: 0, right: 0, total: 0};
        function both() { return first.invoke(state, arguments) + second.invoke(state, arguments); }
        for (var i = 0; i < 800; i++) { new Pair(3, 4); both(2, 5); }
        var pair = new Pair(3, 4), total = both(2, 5);
        [pair.left, pair.right, pair.total, total, state.total].join(':')
    ";
    let expected = "3:4:19:24:17";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn argument_calls_preserve_exposed_bindings_for_ordinary_calls_and_later_apply() {
    let source = r"
        var held;
        function sum(a, b) { return (a || 0) + (b || 0) + arguments.length * 100; }
        function capture(marker, args) { held = args; args[0] += 4; return marker; }
        function run() {
            var a = sum.apply(null, arguments);
            var marker = capture('live', arguments);
            var b = sum.apply(null, arguments);
            var same = arguments === held;
            held.length = 1;
            var c = sum.apply(null, arguments), caught = false;
            try { var bad = 0; bad(null, arguments); }
            catch (error) { caught = error instanceof TypeError; }
            return [a, marker, b, same, c, caught].join(':');
        }
        for (var i = 0; i < 800; i++) run(1, 2);
        run(1, 2)
    ";
    let expected = "203:live:207:true:105:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn argument_calls_preserve_lexical_mapped_dynamic_and_suspended_bindings() {
    let source = r"
        function list() { return Array.prototype.join.call(arguments, ','); }
        function mapped(n) { n += 4; return list.apply(null, arguments); }
        function strict(n) { 'use strict'; n += 4; return list.apply(null, arguments); }
        function lexical(n) { var arrow = () => list.apply(null, arguments); n += 4; return arrow(100); }
        function assigned() { arguments = [9, 10]; return list.apply(null, arguments); }
        function dynamic() { eval('arguments[0] = 8'); return list.apply(null, arguments); }
        function rest(...values) { values[0] = 9; return list.apply(null, arguments); }
        function take(marker, args) { return Array.isArray(args) + ':' + args.length + ':' + args[0]; }
        var choose = true, saved;
        function conditional() { return take(null, choose ? arguments : [7]); }
        function* paused() { saved = arguments; yield list.apply(null, arguments); return list.apply(null, arguments); }
        function warm() {
            return [mapped(1), strict(1), lexical(1), assigned(1), dynamic(1), rest(1)].join('|');
        }
        for (var i = 0; i < 800; i++) { warm(); conditional(11, 12); var g = paused(2, 3); g.next(); g.next(); }
        var a = conditional(11, 12);
        choose = false;
        var b = conditional(11, 12), generator = paused(2, 3), first = generator.next().value;
        saved[0] = 9;
        [warm(), a, b, first, generator.next().value].join('|')
    ";
    let expected = "5|1|5|9,10|8|1|false:2:11|true:1:7|2,3|9,3";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn argument_bindings_survive_parameter_writes_closure_escape_and_tier_exits() {
    let source = r"
        function original(a, b, c) {
            'use strict';
            a = 91; b = 92; c = 93;
            return arguments.length + ':' + Array.prototype.join.call(arguments, ',');
        }
        function capture(value) { return () => arguments[0].label; }
        var escaped = capture({label: 'alive'});
        function retained() {
            var held = arguments;
            held[0] = 'kept';
            for (var i = 0; i < 8; i++) { var garbage = {label: 'temporary-' + i}; }
            return (arguments === held) + ':' + arguments[0] + ':' + arguments[1].label;
        }
        function warm() {
            return [original(), original(1), original(1, 2, 3), original(1, 2, 3, 4),
                escaped(99), retained(0, {label: 'tail'})].join('|');
        }
        for (var i = 0; i < 800; i++) warm();
        warm()
    ";
    let expected = "0:|1:1|3:1,2,3|4:1,2,3,4|alive|true:kept:tail";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_transitions_initialize_inline_and_spilled_slots_with_aliases() {
    let source = r"
        function point(object, n) { object.x = n; object.y = n + 1; object.z = n + 2; return object; }
        function wide(object, n) {
          object.a = n; object.b = n + 1; object.c = n + 2; object.d = n + 3;
          object.e = n + 4; object.f = n + 5; object.g = n + 6; object.h = {value: n + 7};
          return object;
        }
        function use(n) {
          var a = point({}, n), alias = a;
          point(a, n + 1);
          var b = wide({}, n);
          delete b.a; delete b.b; delete b.c; delete b.d;
          delete b.e; delete b.f; delete b.g; delete b.h;
          wide(b, n + 2);
          return [alias === a, a.x, a.z, b.a, b.h.value, Object.keys(a).join(','), Object.keys(b).join(',')].join(':');
        }
        for (var i = 0; i < 800; i++) use(i);
        use(10)
    ";
    let expected = "true:11:13:12:19:x,y,z:a,b,c,d,e,f,g,h";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_transitions_respect_setters_readonly_properties_and_prototype_users() {
    let source = r"
        var proto = {}, calls = 0, seen;
        function write(object, value) { 'use strict'; object.field = value; return object; }
        function read(object) { return object.field; }
        function warm() { return read(write(Object.create(proto), 3)); }
        for (var i = 0; i < 800; i++) warm();
        Object.defineProperty(proto, 'field', {configurable: true, set: function(value) { calls++; seen = value; }});
        var a = write(Object.create(proto), 7), noOwn = !Object.prototype.hasOwnProperty.call(a, 'field');
        delete proto.field;
        Object.defineProperty(proto, 'field', {configurable: true, value: 19, writable: false});
        var blocked = false;
        try { write(Object.create(proto), 9); } catch (error) { blocked = error instanceof TypeError; }
        delete proto.field;
        var holder = Object.create(proto), child = Object.create(holder);
        for (var j = 0; j < 800; j++) { write(Object.create(proto), j); read(child); }
        var before = String(read(child));
        write(holder, 23);
        [calls, seen, noOwn, blocked, before, read(child)].join(':')
    ";
    let expected = "1:7:true:true:undefined:23";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_transitions_preserve_exotic_and_nonextensible_receiver_semantics() {
    let source = r"
        function length(object, value) { 'use strict'; object.length = value; return object.length; }
        function field(object, value) { object.field = value; return object; }
        for (var i = 0; i < 800; i++) { length({}, i); field({}, i); }
        var array = [1, 2, 3]; Object.setPrototypeOf(array, Object.prototype);
        length(array, 1);
        var invalid = false;
        try { length(array, 1.5); } catch (error) { invalid = error instanceof RangeError; }
        var sealed = Object.preventExtensions({}), frozen = false;
        try { length(sealed, 4); } catch (error) { frozen = error instanceof TypeError; }
        field(sealed, 5);
        var target = {}, traps = 0, proxy = new Proxy(target, {set: function(object, key, value) {
          traps++; object[key] = value + 1; return true;
        }});
        field(proxy, 9);
        var primitive = false;
        try { length(1, 2); } catch (error) { primitive = error instanceof TypeError; }
        [array.length, 1 in array, invalid, frozen, 'field' in sealed, traps, target.field, primitive].join(':')
    ";
    let expected = "1:false:true:true:false:1:10:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_transition_fallbacks_refresh_arrays_and_use_the_inlined_code_owner() {
    let source = r"
        function left(object, value) { object.left = value; return object; }
        function right(object, value) { object.right = value; return object; }
        var values = [1, 2], calls = 0;
        function use(a, b, n) {
          var before = values[0];
          left(a, n); right(b, n + 1);
          return before + ':' + values[values.length - 1] + ':' + values.length;
        }
        for (var i = 0; i < 800; i++) use({}, {}, i);
        var a = {}, b = {};
        Object.defineProperty(a, 'left', {set: function(value) {
          calls++; for (var j = 0; j < 1024; j++) values.push({value: j}); values[values.length - 1] = value;
        }});
        Object.defineProperty(b, 'right', {set: function(value) { calls++; values[values.length - 1] += value; }});
        var answer = use(a, b, 10), caught;
        var throwing = {};
        Object.defineProperty(throwing, 'left', {set: function(value) { throw new Error('left-' + value); }});
        try { use(throwing, {}, 17); } catch (error) { caught = error.message; }
        [answer, calls, caught, use({}, {}, 20)].join('|')
    ";
    let expected = "1:21:1026|2|left-17|1:21:1026";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn constructor_layouts_follow_prototype_values_and_new_target() {
    let source = r"
        function Point(n) { this.x = n; }
        function Other() {}
        function make(n) { return new Point(n); }
        var original = Point.prototype;
        for (var i = 0; i < 800; i++) make(i);
        var old = make(3), changed = {label: 'changed'};
        Point.prototype = changed;
        var next = make(5);
        Point.extra = 1;
        var reshaped = make(7);
        Point.prototype = null;
        var fallback = make(11);
        Point.prototype = 17;
        var primitive = make(13);
        Point.prototype = original;
        Other.prototype = {label: 'other'};
        var reflected = Reflect.construct(Point, [19], Other);
        var seen = 0;
        Object.defineProperty(original, 'x', {set: function(n) { seen += n; }, configurable: true});
        var inherited = make(23);
        [Object.getPrototypeOf(old) === original, next.label, reshaped.label,
         Object.getPrototypeOf(fallback) === Object.prototype, primitive.x,
         Object.getPrototypeOf(reflected) === Other.prototype, reflected.x,
         seen, Object.hasOwn(inherited, 'x')].join(':')
    ";
    let expected = "true:changed:changed:true:13:true:19:23:false";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn constructor_layouts_preserve_accessors_proxies_and_missing_prototypes() {
    let source = r"
        function Point(n) { this.x = n; }
        var Bound = Point.bind(null), proto = {label: 'own'};
        Bound.prototype = proto;
        function make(target, n) { return Reflect.construct(Point, [n], target); }
        for (var i = 0; i < 800; i++) make(Bound, i);
        var hits = 0;
        Object.defineProperty(Bound, 'prototype', {configurable: true, get: function() {
          hits++; return proto;
        }});
        var accessor = make(Bound, 5);
        delete Bound.prototype;
        Object.setPrototypeOf(Bound, {prototype: {label: 'inherited'}});
        var inherited = make(Bound, 7);
        var proxy = new Proxy(Point, {get: function(target, key, receiver) {
          if (key === 'prototype') { hits++; return proto; }
          return Reflect.get(target, key, receiver);
        }});
        var proxied = make(proxy, 11), thrown = '';
        Object.defineProperty(Bound, 'prototype', {get: function() { throw new Error('prototype'); }});
        try { make(Bound, 13); } catch (error) { thrown = error.message; }
        [accessor.label, accessor.x, inherited.label, proxied.x, hits, thrown].join(':')
    ";
    let expected = "own:5:inherited:11:2:prototype";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn constructor_layouts_survive_collections_and_ephemeral_constructors() {
    let source = r"
        function factory(n) {
          function Item(x) { this.x = x; }
          Item.prototype = {label: n};
          return Item;
        }
        function make(C, n) { return new C(n); }
        var held = [], total = 0;
        for (var i = 0; i < 900; i++) {
          var C = factory(i);
          var a = make(C, i), b = make(C, i + 1);
          total += a.x + b.x + a.label + b.label;
          held[i % 8] = b;
          C.prototype = {label: -i};
          total += make(C, 2).label;
        }
        var labels = [];
        for (var j = 0; j < held.length; j++) labels.push(held[j].label + ':' + held[j].x);
        total + '|' + labels.join(',')
    ";
    let expected = "1214550|896:897,897:898,898:899,899:900,892:893,893:894,894:895,895:896";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn inlined_constructors_preserve_receivers_returns_and_argument_layouts() {
    let source = r"
        function Point(a, b, c) { this.a = a; this.b = b; this.c = c; return 17; }
        function Empty() { this.x = 3; }
        function Replacement(n) { this.ignored = n; return {value: n + 1}; }
        var space = {inner: {Point: Point}};
        function make(n) {
          var a = new space.inner.Point(n, n + 1, n + 2, 'extra');
          var b = new Point(n), c = new Empty(), d = new Replacement(n);
          return [a.a, a.b, a.c, b.a, String(b.b), c.x, d.value,
            Object.getPrototypeOf(a) === Point.prototype, 'ignored' in d].join(':');
        }
        for (var i = 0; i < 800; i++) make(i);
        make(11)
    ";
    let expected = "11:12:13:11:undefined:3:12:true:false";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn inlined_constructors_restore_new_target_and_partial_initialization() {
    let source = r"
        function Part(n) { this.left = n; if (n < 0) return new.target; this.right = n + 1; }
        function make(n) { return new Part(n); }
        for (var i = 0; i < 800; i++) make(i);
        var target = make(-1) === Part, seen, calls = 0, caught = '';
        Object.defineProperty(Part.prototype, 'right', {configurable: true, set: function(n) {
          calls++; seen = this; this.seen = n; throw new Error('right-' + n);
        }});
        try { make(17); } catch (error) { caught = error.message; }
        var fields = Object.keys(seen).join(',');
        delete Part.prototype.right;
        Part.prototype = 42;
        var fallback = make(23);
        [target, calls, seen.left, seen.seen, fields, caught,
          fallback.left, fallback.right, Object.getPrototypeOf(fallback) === Object.prototype].join(':')
    ";
    let expected = "true:1:17:18:left,seen:right-18:23:24:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn inlined_constructors_nest_and_survive_callee_changes_and_gc_callbacks() {
    let source = r"
        function Leaf(n) { this.value = n; }
        function Box(n) { this.left = new Leaf(n); this.right = new Leaf(n + 1); }
        function make(n) { return new Box(n); }
        for (var i = 0; i < 800; i++) make(i);
        var original = Leaf, values = [1, 2], calls = 0;
        Object.defineProperty(Box.prototype, 'right', {configurable: true, set: function(value) {
          calls++; for (var j = 0; j < 1024; j++) values.push({value: j});
          this.saved = value; values[values.length - 1] = value;
        }});
        var a = make(3);
        Leaf = function Other(n) { this.value = n * 10; };
        var b = make(5);
        delete Box.prototype.right;
        Leaf = original;
        var c = make(7);
        [a.left.value, a.saved.value, b.left.value, b.saved.value, c.left.value,
          c.right.value, calls, values.length, values[values.length - 1].value].join(':')
    ";
    let expected = "3:4:50:60:7:8:2:2050:60";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn inlined_constructor_guards_preserve_bound_proxy_and_class_construction() {
    let source = r"
        function Item(n) { this.value = n; }
        var Target = Item;
        function make(n) { return new Target(n); }
        for (var i = 0; i < 800; i++) make(i);
        Target = Item.bind(null, 19);
        var bound = make(1), traps = 0;
        Target = new Proxy(Item, {construct: function(target, args, next) {
          traps++; return Reflect.construct(target, [args[0] + 2], next);
        }});
        var proxied = make(3);
        class Derived extends Item { extra = 7; #secret = 11; read() { return this.#secret; } }
        Target = Derived;
        var derived = make(5), error = false;
        Target = () => 0;
        try { make(9); } catch (caught) { error = caught instanceof TypeError; }
        [bound.value, bound instanceof Item, proxied.value, traps, derived.value,
          derived.extra, derived.read(), error].join(':')
    ";
    let expected = "19:true:5:1:5:7:11:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn late_property_reads_follow_slots_descriptors_and_prototypes() {
    let source = r"
        var hits = 0;
        function getValue() { hits++; return 13; }
        function phases() {
          var total = 0;
          for (var i = 0; i < 20000; i++) total += i & 1;
          var proto = {a: 0, b: 0, c: 0, value: 7};
          var object = Object.create(proto);
          hits = 0;
          object.a = 1; object.b = 2; object.c = 3; object.value = 5;
          for (var j = 0; j < 1200; j++) {
            if (j === 200) delete object.value;
            if (j === 400) proto.value = 11;
            if (j === 600) Object.defineProperty(proto, 'value', {
              configurable: true, get: getValue
            });
            if (j === 800) Object.setPrototypeOf(object, {value: 17});
            if (j === 1000) Object.defineProperty(object, 'value', {value: 19});
            total += object.value;
          }
          return total + ':' + hits;
        }
        var answers = [];
        for (var round = 0; round < 4; round++) answers.push(phases());
        answers.join(',')
    ";
    let expected = "24400:200,24400:200,24400:200,24400:200";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn polymorphic_property_misses_keep_method_receivers_and_exceptions() {
    let source = r"
        var events = 0;
        function read(n) { return this.value * n; }
        function visit(record) { return record.read(3) + record.value; }
        function make(n) {
            var proto = {read: read};
            for (var slot = 0; slot < n + 4; slot++) proto['pad' + slot] = slot;
            proto.value = n;
            var record = Object.create(proto);
            record['kind' + n] = n;
            return record;
        }
        var first = make(1), total = 0;
        for (var warm = 0; warm < 600; warm++) total += visit(first);
        for (var shape = 0; shape < 20; shape++) {
            var record = make(shape);
            for (var i = 0; i < 320; i++) total += visit(record);
            Object.getPrototypeOf(record).value = shape + 1;
            total += visit(record);
        }
        Object.defineProperty(record, 'read', {configurable: true, get: function () {
            events++;
            return read;
        }});
        for (var i = 0; i < 40; i++) total += visit(record);
        Object.defineProperty(record, 'value', {configurable: true, get: function () {
            events++;
            throw 'value-failed';
        }});
        var caught = '';
        try { visit(record); } catch (error) { caught = error; }
        delete record.read;
        delete record.value;
        Object.setPrototypeOf(record, {read: read, value: 7});
        total += visit(record);
        var proxy = new Proxy(record, {get: function (target, key, receiver) {
            events++;
            return Reflect.get(target, key, receiver);
        }});
        total += visit(proxy);
        [total, events, caught, record.value].join(':')
    ";
    let expected = "249696:45:value-failed:7";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn late_property_fallbacks_refresh_arrays_and_preserve_receivers() {
    let source = r"
        var values, calls;
        function getValue() {
          calls++;
          if (calls === 1) for (var k = 0; k < 1024; k++) values.push({index: k});
          values[0] = 5; return this.extra;
        }
        function trap(target, key, receiver) { calls++; return Reflect.get(target, key, receiver); }
        function phases() {
          var total = 0;
          for (var i = 0; i < 20000; i++) total += i & 1;
          values = [1, 2]; calls = 0;
          var object = {value: 3};
          for (var j = 0; j < 1000; j++) {
            if (j === 200) object = Object.defineProperty({extra: 7}, 'value', {get: getValue});
            if (j === 400) object = new Proxy({value: 11}, {get: trap});
            if (j === 600) object = 17;
            if (j === 800) object = {value: 13};
            var found = object.value;
            total += found === undefined ? 19 : found;
            total += values[0];
          }
          return [total, calls, values.length, values[values.length - 1].index].join(':');
        }
        var answers = [];
        for (var round = 0; round < 4; round++) answers.push(phases());
        answers.join(',')
    ";
    let expected =
        "24800:400:1026:1023,24800:400:1026:1023,24800:400:1026:1023,24800:400:1026:1023";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn polymorphic_property_misses_refresh_resized_and_detached_views() {
    let source = r"
        var buffer = new ArrayBuffer(8, {maxByteLength: 64});
        var data = new Uint8Array(buffer), events = 0;
        data[0] = 1;
        function read(record) {
            var first = data[0];
            return first + record.value + data[0];
        }
        var record = {value: 1}, total = 0;
        for (var warm = 0; warm < 600; warm++) total += read(record);
        for (var shape = 0; shape < 20; shape++) {
            record = {};
            for (var slot = 0; slot < shape + 4; slot++) record['pad' + slot] = slot;
            record.value = shape;
            for (var i = 0; i < 32; i++) total += read(record);
        }
        Object.defineProperty(record, 'value', {configurable: true, get: function () {
            events++;
            buffer.resize(64);
            data[0] = 7;
            return 13;
        }});
        var resized = read(record);
        Object.defineProperty(record, 'value', {get: function () {
            events++;
            buffer.transfer();
            return 0;
        }});
        var detached = String(read(record));
        [total, resized, detached, events, data.length].join(':')
    ";
    let expected = "9160:21:NaN:2:0";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn late_property_caches_survive_ephemeral_inlined_owners() {
    let source = r"
        function factory(n) {
          var proto = {a: 0, b: 0, c: 0, value: n,
            read: Function('late', 'return late ? this.value : 1;')};
          return Object.create(proto);
        }
        function visit() {
          var total = 0;
          for (var i = 0; i < 12000; i++) total += record.read(false);
          for (var j = 0; j < 400; j++) total += record.read(true);
          return total;
        }
        var total = 0, held = [];
        for (var round = 0; round < 24; round++) {
          var record = factory(round);
          total += visit();
          held[round % 3] = record;
        }
        total + ':' + held.map(function(record) { return record.read(true); }).join(',')
    ";
    let expected = "398400:21,22,23";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn own_method_inlines_preserve_nested_receivers_and_argument_evaluation() {
    let source = r"
        function less(a, b) { return a < b; }
        function pick(a, b) { return (this.less(a, b) ? a : b) + this.bias; }
        var first = {less: less, pick: pick, bias: 10};
        var second = {less: less, pick: pick, bias: 100};
        var space = {inner: first};
        function invoke(a, b) { return space.inner.pick(a, b); }
        for (var i = 0; i < 800; i++) invoke(i, 4);
        function replace() { space.inner = second; return 3; }
        var original = space.inner.pick(replace(), 4);
        var changed = invoke(3, 4);
        space.inner = first;
        var restored = invoke(7, 4);
        first.less = function(a, b) { return a > b; };
        var retargeted = invoke(7, 4);
        [original, changed, restored, retargeted].join(':')
    ";
    let expected = "13:103:14:17";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn callback_inlines_preserve_reassigned_parameters_and_function_kinds() {
    let source = r"
        function plain(n) { return this === globalThis ? n + 1 : -1; }
        function strict(n) { 'use strict'; return typeof this + ':' + n; }
        function invoke(fn, n) { return fn(n); }
        function changed(fn, other, n) { fn = other; return fn(n); }
        for (var i = 0; i < 800; i++) { invoke(plain, i); changed(plain, plain, i); }
        var holder = {base: 10, make: function() { return n => this.base + n; }};
        var arrow = holder.make(), traps = 0;
        var proxy = new Proxy(plain, {apply: function(target, receiver, args) {
          traps++; return Reflect.apply(target, receiver, [args[0] + 10]);
        }});
        var results = [invoke(plain, 3), invoke(strict, 4), invoke(arrow, 5),
          invoke(plain.bind(null, 19), 6), invoke(proxy, 7), changed(plain, strict, 8)];
        var failed = false;
        try { invoke(17, 9); } catch (error) { failed = error instanceof TypeError; }
        results.concat([traps, failed]).join('|')
    ";
    let expected = "4|undefined:4|15|20|18|undefined:8|1|true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn own_method_candidates_do_not_execute_accessors_or_skip_proxy_traps() {
    let source = r"
        function method(n) { if (n < 0) throw new Error('negative'); return this.base + n; }
        var object = {base: 10, method: method}, values = [1, 2], hits = 0;
        function invoke(n) { var before = values[0]; return before + object.method(n) + values[0]; }
        for (var i = 0; i < 800; i++) invoke(i);
        Object.defineProperty(object, 'method', {configurable: true, get: function() {
          hits++;
          if (hits === 1) for (var j = 0; j < 1024; j++) values.push({value: j});
          values[0] = 5;
          return method;
        }});
        var accessor = invoke(3), thrown = '';
        try { invoke(-1); } catch (error) { thrown = error.message; }
        object = new Proxy({base: 20, method: method}, {get: function(target, key, receiver) {
          hits++; return Reflect.get(target, key, receiver);
        }});
        var proxied = invoke(7);
        [accessor, proxied, hits, values.length, values[values.length - 1].value, thrown].join(':')
    ";
    let expected = "19:37:4:1026:1023:negative";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn captured_call_targets_keep_identity_across_rebinding_and_collections() {
    let source = r"
        function make(fn) {
          return {invoke: function(n) { return fn(n); }, set: function(next) { fn = next; }};
        }
        function twice(n) { return n * 2; }
        function plus(n) { return n + 7; }
        var box = make(twice), total = 0;
        for (var i = 0; i < 800; i++) total += box.invoke(i);
        box.set(plus);
        var changed = box.invoke(3);
        box.set(twice);
        var restored = box.invoke(5);
        var held = [];
        for (var round = 0; round < 24; round++) {
          var current = make(Function('n', 'return n + ' + round));
          for (var j = 0; j < 500; j++) total += current.invoke(j);
          held[round % 3] = current;
        }
        [total, changed, restored, held[0].invoke(1), held[2].invoke(1)].join(':')
    ";
    let expected = "3771200:10:10:22:24";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_values_observe_aliases_and_writes_to_prototype_holders() {
    let source = r"
        function update(a, b, n) {
            var before = a.x + a.y;
            b.x = n;
            return before + a.x + a.y;
        }
        var a = {x: 2, y: 3}, b = {x: 5, y: 7};
        for (var i = 0; i < 800; i++) update(a, b, 5);
        var separate = update(a, b, 11), aliased = update(a, a, 13);
        var restored = update(a, b, 17);
        var holder = {pad0: 0, pad1: 0, pad2: 0, x: 2, y: 3};
        var reader = Object.create(holder);
        function inherited(read, write, n) {
            var before = read.x + read.y;
            write.x = n;
            return before + read.x + read.y;
        }
        for (var j = 0; j < 800; j++) inherited(reader, holder, 2);
        var changed = inherited(reader, holder, 11);
        Object.defineProperty(holder, 'x', {value: 7, writable: false});
        [separate, aliased, restored, changed, inherited(reader, holder, 19)].join(':')
    ";
    let expected = "10:21:32:19:20";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_values_preserve_numeric_representations_and_stored_identities() {
    let source = r"
        function calculate(o, n) {
            o.x = n * 1.25;
            o.y = o.x + 0.5;
            o.z = o.x + o.y;
            return o.x + o.y + o.z;
        }
        function roundtrip(o, value) { o.x = value; o.y = 17; return o.x; }
        function integer(o, n) { o.x = (n | 0) + 1; o.y = 17; return o.x | 0; }
        function boolean(o, n) { o.x = n < 0; o.y = 17; return o.x ? o.y + 1 : o.y - 1; }
        var record = {pad0: 0, pad1: 0, pad2: 0, x: 0, y: 0, z: 0};
        for (var i = 0; i < 800; i++) {
            calculate(record, i); roundtrip(record, i); integer(record, i); boolean(record, i);
        }
        var answer = calculate(record, 4), passed = 0;
        var values = [-0, NaN, Infinity, -Infinity, 2147483648, true, undefined,
                      null, 'field', {key: 7}, 17n, Symbol('x')];
        for (var j = 0; j < values.length; j++) {
            if (Object.is(roundtrip(record, values[j]), values[j])) passed++;
        }
        [answer, passed, Object.is(roundtrip(record, -0), -0), calculate(record, 4),
         integer(record, 2147483647), boolean(record, -1), boolean(record, 1)].join(':')
    ";
    let expected = "21:12:true:21:-2147483648:18:16";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn integer_field_offsets_preserve_overflow_and_conversion_effects() {
    let source = r"
        function post(o) { return o.n++; }
        function pre(o) { return --o.n; }
        function add(o) { o.n = o.n + 1; return o.n; }
        function reverse(o) { o.n = 1 - o.n; return o.n; }
        function multiply(o) { o.n = o.n * -2; return o.n; }
        var o = {n: 0}, wide = {a:0,b:0,c:0,d:0,n:0};
        for (var i = 0; i < 800; i++) { post(o); pre(o); add(wide); reverse(wide); multiply(o); }
        var answers = [];
        o.n = 2147483647; answers.push(post(o), o.n);
        o.n = -2147483648; answers.push(pre(o), o.n);
        o.n = -2147483648; answers.push(reverse(o), o.n);
        o.n = -2147483648; answers.push(multiply(o), o.n);
        o.n = 0; answers.push(Object.is(multiply(o), -0));
        o.n = 0.5; answers.push(add(o), post(o), o.n);
        o.n = NaN; answers.push(Number.isNaN(add(o)));
        o.n = Infinity; answers.push(reverse(o));
        var hits = 0;
        o.n = {valueOf: function() { hits++; return 7; }}; answers.push(post(o), o.n, hits);
        o.n = '5'; answers.push(add(o), post(o), o.n);
        o.n = 1n; answers.push(String(post(o)), String(o.n));
        var held = {n: 3}, accesses = 0, stores = 0;
        var proxy = new Proxy(held, {
            get: function(o,k) { accesses++; return o[k]; },
            set: function(o,k,v) { stores++; o[k]=v; return true; }
        });
        answers.push(post(proxy), held.n, accesses, stores);
        Object.defineProperty(o, 'n', {value: 3, writable: false}); answers.push(post(o), o.n);
        answers.join(':')
    ";
    let expected = "2147483647:2147483648:-2147483649:-2147483649:2147483649:2147483649:4294967296:4294967296:true:1.5:1.5:2.5:true:-Infinity:7:8:1:51:51:52:1:2:3:4:1:1:3:3";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn double_fields_keep_numeric_keys_indices_and_special_values() {
    let source = r"
        function store(o, n) { o.x = n * 1; return o.x; }
        var o = {x: 0}, spilled = {a:0,b:0,c:0,d:0,x:0};
        for (var i = 0; i < 800; i++) { store(o, i); store(spilled, i); }
        var seen = 0, map = new Map(), set = new Set();
        var values = [-0, NaN, Infinity, -Infinity, 0, 1, 7, 2147483647, 2147483648, 9007199254740991, 0.25];
        for (var i = 0; i < values.length; i++) {
            var n = values[i], result = store(o, n), other = store(spilled, n);
            if (Object.is(result, n) && Object.is(o.x, n) && Object.is(other, n)) seen++;
            map.set(result, i); set.add(other);
            if (map.get(n) !== i || !set.has(n)) throw 'numeric-key';
        }
        store(o, 7);
        var array = []; array[o.x] = 23;
        var indexed = array[7] + ':' + array.length + ':' + Number.isInteger(o.x) + ':' + (o.x === 7);
        var hits = 0, target = {};
        Object.defineProperty(target, 'x', {set: function(n) { hits++; this.saved = n; }, get: function() { return this.saved; }});
        var throughSetter = store(target, 11);
        var proxy = new Proxy({x: 0}, {set: function(o, key, n) { hits++; o[key] = n; return true; }});
        var throughProxy = store(proxy, 13);
        Object.defineProperty(o, 'x', {value: 7, writable: false});
        var unchanged = store(o, 17);
        [seen, map.size, set.size, indexed, throughSetter, throughProxy, hits, unchanged,
         Object.is(store(spilled, -0), -0)].join(':')
    ";
    let expected = "11:10:10:23:8:true:true:11:13:2:7:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn field_values_refresh_after_accessors_and_storage_growth() {
    let source = r"
        function read(o, n) {
            o.x = n + 0.5;
            var before = o.x, side = o.trigger;
            return before + o.x + side + o.y;
        }
        function write(o, n) { var before = o.x; o.trigger = n; return before + o.x + o.y; }
        var object = {x: 1, y: 2, trigger: 0}, target = {x: 1, y: 2, trigger: 0};
        var held = [], hits = 0;
        for (var i = 0; i < 800; i++) { read(object, i); write(target, i); }
        Object.defineProperty(object, 'trigger', {get: function() {
            hits++;
            for (var j = 0; j < 128; j++) held.push({value: j});
            this.x += 100; this.y = 7;
            return 3;
        }});
        Object.defineProperty(target, 'trigger', {set: function(n) {
            hits++;
            for (var j = 0; j < 128; j++) held.push({value: j});
            this.x = n + 10; this.y = 9;
        }});
        var readBack = read(object, 4), written = write(target, 5);
        [readBack, written, hits, held.length, held[held.length - 1].value].join(':')
    ";
    let expected = "119:25:2:256:127";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn number_facts_follow_ssa_values_without_caching_mutable_fields() {
    let source = r"
        function arithmetic(value) {
            var left = value * 2, right = value * 3;
            return left + right + (value < 4 ? value * 5 : value * 7);
        }
        function repeated(o) { var before = o.x * 2; o.y = 3; return before + o.x * o.x + o.x; }
        function mutate(a, b, n) { var before = a.x * 2; b.x = n; return before + a.x * a.x; }
        var object = {x: 3, y: 4}, other = {x: 5, y: 6};
        for (var i = 0; i < 800; i++) {
            arithmetic(3); repeated(object); mutate(object, other, 4);
        }
        var first = repeated(object);
        object.x = 10;
        var second = repeated(object);
        object.x = 3;
        var aliased = mutate(object, object, 5), hits = 0;
        var coercible = {valueOf: function() { return ++hits; }};
        var coerced = arithmetic(coercible);
        [first, second, aliased, coerced, hits, Object.is(arithmetic(-0), -0), Number.isNaN(arithmetic(NaN))].join(':')
    ";
    let expected = "18:130:31:28:4:true:true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn number_facts_do_not_escape_branches_or_loop_iterations() {
    let source = r"
        function joined(value, choose) {
            var first = choose ? value * 2 : 0;
            var less = value < 4;
            return first + ':' + less + ':' + typeof value;
        }
        function loop(values) {
            var total = 0;
            for (var i = 0; i < values.length; i++) {
                var value = values[i];
                total += value * 2 + value * 3;
            }
            return total;
        }
        for (var i = 0; i < 800; i++) { joined(3, true); loop([1, 2, 3, 4]); }
        var first = joined(3, true), second = joined('3', false), hits = 0;
        var third = joined({valueOf: function() { hits++; return 7; }}, false);
        var calls = 0;
        var total = loop([1, 2.5, '3', {valueOf: function() { calls++; return 4; }}]);
        [first, second, third, hits, total, calls].join('|')
    ";
    let expected = "6:true:number|0:true:string|0:false:object|1|52.5|2";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn number_facts_keep_negative_zero_separate_from_integer_conversions() {
    let source = r"
        function mixed(value, view) { var before = value * 2; view[0] = value; return before + value * 3; }
        function reciprocal(value, view) { view[0] = value; return 1 / (value * 1); }
        function bits(value) { var first = value * 2, word = value | 0; return first + value * 3 + word; }
        var integers = new Int32Array(1), doubles = new Float64Array(1);
        for (var i = 0; i < 800; i++) {
            mixed(i, integers); mixed(i, doubles); reciprocal(i + 1, integers); bits(i);
        }
        [Object.is(mixed(-0, integers), -0), reciprocal(-0, integers), bits(1.5), bits(2147483648), Number.isNaN(mixed(NaN, doubles)), mixed(Infinity, doubles)].join(':')
    ";
    let expected = "true:-Infinity:8.5:8589934592:true:Infinity";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_length_loads_preserve_unsigned_range_and_live_mutations() {
    let source = r"
        function size(a) { return a.length; }
        function arithmetic(a) { return a.length * 2 + a.length; }
        function change(a, b, n) { var before = a.length; b.length = n; return before * 1000 + a.length; }
        var a = [1, 2, 3], b = [4, 5];
        for (var i = 0; i < 800; i++) { size(a); arithmetic(a); change(a, b, 2); }
        var separate = change(a, b, 7), aliased = change(a, a, 5);
        a[10] = 1;
        var grown = size(a);
        a.length = 2;
        var shrunk = size(a), sparse = new Array(4294967295);
        Object.defineProperty(a, 'length', {writable: false});
        Object.freeze(b);
        [separate, aliased, grown, shrunk, size(a), size(b), size(sparse), arithmetic(sparse),
         size(new Array(2147483648)), 1 / size([])].join(':')
    ";
    let expected = "3003:3005:11:2:2:7:4294967295:12884901885:2147483648:Infinity";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_length_loads_fall_back_for_other_receivers_and_calls() {
    let source = r"
        function size(a) { return a.length; }
        function invoke(a) { return a.length(); }
        var array = [1, 2, 3], hits = 0, throws = 0;
        for (var i = 0; i < 800; i++) {
            size(array);
            try { invoke(array); } catch (error) { if (error instanceof TypeError) throws++; }
        }
        var getter = {get length() { hits++; return 17; }};
        var proxy = new Proxy(array, {get: function(target, key, receiver) {
            hits++; return key === 'length' ? 23 : Reflect.get(target, key, receiver);
        }});
        var result = [size({length: 'own'}), size('abc'), size(Object('abcd')),
                      size(new Uint8Array(5)), size(getter), size(proxy)];
        var method = {base: 31, length: function() { return this.base; }};
        result.push(invoke(method));
        try { size(null); } catch (error) { result.push(error instanceof TypeError); }
        var revoked = Proxy.revocable(array, {});
        revoked.revoke();
        try { size(revoked.proxy); } catch (error) { result.push(error instanceof TypeError); }
        result.push(size(array));
        [result.join(','), hits, throws].join(':')
    ";
    let expected = "own,3,4,5,17,23,31,true,true,3:2:800";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn array_length_loads_refresh_after_calls_and_slab_growth() {
    let source = r"
        function Box(a) { this.items = a; }
        Box.prototype.size = function() { return this.items.length; };
        function read(box, action) { var before = box.size(); action(); return before * 1000 + box.size(); }
        var box = new Box([1, 2, 3]), held = [], hits = 0;
        function nothing() {}
        for (var i = 0; i < 800; i++) read(box, nothing);
        var grown = read(box, function() {
            for (var j = 0; j < 1024; j++) held.push({value: j});
            box.items.push(4, 5);
        });
        var replaced = read(box, function() { box.items = new Array(17); });
        Object.defineProperty(box, 'items', {get: function() { hits++; return new Array(hits + 1); }});
        var accessor = read(box, nothing);
        [grown, replaced, accessor, hits, held.length, held[1023].value].join(':')
    ";
    let expected = "3005:5017:2003:2:1024:1023";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn element_addresses_keep_index_checks_and_storage_conversions() {
    let source = r"
        function update(a, index, n) {
            a[index] = a[index] * 0.5 + n;
            var before = a[index];
            a[index] += 2;
            return before + a[index] * 3;
        }
        var warm = new Float64Array([3, 5]);
        for (var i = 0; i < 800; i++) update(warm, i & 1, 2);
        var a = new Float64Array([3, 5]);
        var first = update(a, 1, 2), zero = update(a, -0, 2), text = update(a, '0', 1);
        var bounds = [0.5, -1, 2, 4294967296].map(function(index) { return Number.isNaN(update(a, index, 1)); });
        var integers = new Int32Array([3, 5]);
        [first, zero, text, bounds.join(','), update(integers, 1, 2), a[0], a[1]].join(':')
    ";
    let expected = "24:20:21:true,true,true,true:22:5.75:6.5";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn element_addresses_follow_receivers_without_reusing_stored_values() {
    let source = r"
        function update(a, b, index) { a[index] += 1; b[index] = 7; return a[index] + b[index]; }
        function switcher(a, b, index) { var before = a[index]; a = b; a[index] += 1; return before + a[index]; }
        var warmA = new Float64Array(2), warmB = new Float64Array(2);
        for (var i = 0; i < 800; i++) { update(warmA, warmB, i & 1); switcher(warmA, warmB, i & 1); }
        var a = new Float64Array([1, 2]), b = new Float64Array([3, 4]);
        var separate = update(a, b, 0), aliased = update(a, a, 0), changed = switcher(a, b, 0);
        var buffer = new ArrayBuffer(32), left = new Float64Array(buffer, 0, 2), right = new Float64Array(buffer, 0, 2);
        left[0] = 3;
        var overlapping = update(left, right, 0);
        [separate, aliased, changed, overlapping, left[0], right[0], a[0], b[0]].join(':')
    ";
    let expected = "9:14:15:14:7:7:7:8";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn element_addresses_refresh_after_resize_transfer_and_collecting_calls() {
    let source = r"
        function during(view, action) { var before = view[0]; action(); return before + ':' + view[0] + ':' + view.length; }
        var buffer = new ArrayBuffer(32, {maxByteLength: 128}), view = new Float64Array(buffer);
        var held = [], moved;
        view[0] = 3;
        function nothing() {}
        for (var i = 0; i < 800; i++) during(view, nothing);
        var grown = during(view, function() {
            buffer.resize(64); view[0] = 5;
            for (var j = 0; j < 256; j++) held.push({value: j});
        });
        var shrunk = during(view, function() { buffer.resize(8); });
        var detached = during(view, function() { moved = buffer.transfer(); });
        [grown, shrunk, detached, new Float64Array(moved)[0], held.length, held[255].value].join('|')
    ";
    let expected = "3:5:8|5:5:1|5:undefined:0|5|256|255";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn element_addresses_keep_held_receivers_across_binding_changes() {
    let source = r"
        function local(a, b) { a[0] += (a = b, a[0]); return a[0]; }
        function make() {
            var current, next;
            return {
                reset: function(a, b) { current = a; next = b; },
                update: function() { current[0] += (current = next, current[0]); return current[0]; }
            };
        }
        var state = make(), warmA = new Float64Array([1]), warmB = new Float64Array([2]);
        for (var i = 0; i < 800; i++) {
            local([1], [2]);
            state.reset(warmA, warmB); state.update();
        }
        var old = [3], next = [20], answer = local(old, next);
        var left = new Float64Array([3]), right = new Float64Array([20]);
        state.reset(left, right);
        var captured = state.update();
        [answer, old[0], next[0], captured, left[0], right[0]].join(':')
    ";
    let expected = "20:23:20:20:23:20";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn indexed_dispatch_preserves_assignment_values_and_numeric_storage() {
    let source = r"
        function read(a, i) { var value = a[i]; return value + a[i] + a[0]; }
        function write(a, i, value) { var answer = (a[i] = value); a[i] = answer; return answer; }
        var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array,
            Int32Array, Uint32Array, Float16Array, Float32Array, Float64Array];
        var results = [];
        for (var k = 0; k < kinds.length; k++) {
            var a = new kinds[k](2);
            for (var i = 0; i < 220; i++) { write(a, i & 1, 258.5); read(a, i & 1); }
            results.push(write(a, 1, 258.5) + ':' + read(a, 1));
        }
        var floats = new Float64Array(1), negative = write(floats, 0, -0);
        var zero = Object.is(negative, -0) && Object.is(floats[0], -0);
        write(floats, 0, NaN);
        [results.join('|'), zero, Number.isNaN(floats[0])].join(';')
    ";
    let expected = "258.5:6|258.5:6|258.5:765|258.5:774|258.5:774|258.5:774|258.5:774|258.5:775.5|258.5:775.5|258.5:775.5;true;true";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn indexed_dispatch_keeps_coercions_and_exotic_reads_observable() {
    let source = r"
        function read(a, i) { var value = a[i]; return value + a[i]; }
        function write(a, i, value) { return a[i] = value; }
        var a = new Float64Array([3, 5]);
        for (var i = 0; i < 800; i++) { read(a, i & 1); write(a, i & 1, 3); }
        var events = [], buffer = new ArrayBuffer(16, {maxByteLength: 32});
        var view = new Float64Array(buffer);
        var key = {toString: function() { events.push('key'); buffer.resize(32); return '1'; }};
        var value = {valueOf: function() { events.push('value'); return 7; }};
        var same = write(view, key, value) === value;
        var stored = read(view, 1);
        var moved, detach = {valueOf: function() { moved = buffer.transfer(); return 9; }};
        var detached = write(view, 1, detach) === detach;
        var big = new BigInt64Array([4n]), shared = new Int32Array(new SharedArrayBuffer(8));
        write(big, 0, 7n); write(shared, 0, 11);
        function mapped(parameter) { parameter = 13; return read(arguments, 0); }
        var hole = new Array(1), prototype = Object.create(Array.prototype);
        Object.defineProperty(prototype, '0', {get: function() { events.push('get'); return 17; }});
        Object.setPrototypeOf(hole, prototype);
        var trapped = new Proxy([1], {get: function(target, key) { events.push('proxy'); return 19; }});
        var exotic = [read(hole, 0), read(trapped, 0), mapped(1)];
        [same, stored, detached, view[1], new Float64Array(moved)[1], read(big, 0),
            read(shared, 0), exotic.join(','), events.join(',')].join('|')
    ";
    let expected = "true|14|true||7|14|22|34,38,26|key,value,get,get,proxy,proxy";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn indexed_dispatch_overwrites_dense_values_without_changing_array_structure() {
    let source = r"
        function put(a, index, value) { return a[index] = value; }
        var warm = [1, 2];
        for (var i = 0; i < 800; i++) put(warm, i & 1, i);
        var a = [1, 2], object = {value: 31}, symbol = Symbol('cell');
        Object.preventExtensions(a);
        Object.defineProperty(a, 'length', {writable: false});
        var identity = put(a, 0, object) === object, field = a[0].value;
        put(a, 0, 7n); var big = a[0];
        put(a, 0, symbol); var same = a[0] === symbol;
        var negative = put(a, 1, -0);
        var zero = Object.is(negative, -0) && Object.is(a[1], -0);
        var prototype = [3], child = Object.create(prototype);
        put(prototype, 0, 23);
        var sealed = Object.seal([2]), answer = put(sealed, 0, 19);
        [identity, field, big, same, zero, a.length, child[0], answer, sealed[0]].join('|')
    ";
    let expected = "true|31|7|true|true|2|23|19|19";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn indexed_dispatch_keeps_array_holes_descriptors_and_exotic_writes() {
    let source = r"
        function put(a, index, value) { 'use strict'; return a[index] = value; }
        function refused(a, index, value) {
            try { put(a, index, value); return false; } catch (error) { return error instanceof TypeError; }
        }
        var warm = [1, 2];
        for (var i = 0; i < 800; i++) put(warm, i & 1, i);
        var frozen = Object.freeze([3]), readonly = [4], events = [], observed = 0;
        Object.defineProperty(readonly, '0', {writable: false});
        var accessor = [5];
        Object.defineProperty(accessor, '0', {get: function() { return observed; }, set: function(v) { observed = v; }});
        var answer = put(accessor, 0, 17);
        var hole = new Array(2), prototype = Object.create(Array.prototype);
        Object.defineProperty(prototype, '0', {set: function(v) { events.push(this === hole); observed = v; }});
        Object.defineProperty(prototype, '1', {value: 9, writable: false});
        Object.setPrototypeOf(hole, prototype);
        put(hole, 0, 23);
        var blocked = refused(hole, 1, 7), closed = Object.preventExtensions(new Array(1));
        var fixed = [1]; Object.defineProperty(fixed, 'length', {writable: false}); put(fixed, 0, 11);
        var short = [1, 2]; short.length = 0; put(short, 1, 13);
        function mapped(parameter) { put(arguments, 0, 29); return parameter; }
        var target = [1], proxy = new Proxy(target, {set: function(a, key, value) { events.push('proxy'); a[key] = value; return true; }});
        put(proxy, 0, 31);
        var coerced = [1], key = {toString: function() { Object.freeze(coerced); return '0'; }};
        [refused(frozen, 0, 8), frozen[0], refused(readonly, 0, 8), readonly[0], answer,
            observed, Object.hasOwn(hole, 0), blocked, refused(closed, 0, 1), fixed[0],
            refused(fixed, 1, 2), short.length, Object.hasOwn(short, 0), short[1], mapped(1),
            target[0], refused(coerced, key, 8), coerced[0], events.join(',')].join('|')
    ";
    let expected = "true|3|true|4|17|23|false|true|true|11|true|2|false|13|29|31|true|1|true,proxy";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn compact_calls_preserve_effects() {
    let source = r"
        var conversions = 0, gets = 0, sets = 0;
        function update(flag, amount) {
            if (flag) this.out = this.left * amount;
            else this.out = this.right + amount;
        }
        function alternate(flag, amount) { return amount; }
        function invoke(f, object, flag, amount) { return f.call(object, flag, amount); }
        var object = {left: 3, right: 7, out: 0};
        for (var i = 0; i < 1000; i++) { invoke(alternate, object, true, i); update.call(object, true, i); }
        for (var i = 0; i < 1000; i++) invoke(update, object, (i & 1) === 0, i);
        var numeric = object.out;
        var amount = {valueOf: function () { conversions++; return 5; }};
        invoke(update, object, true, amount);
        var coerced = object.out;
        Object.defineProperty(object, 'left', {get: function () { gets++; return 4; }});
        Object.defineProperty(object, 'out', {set: function (v) { sets++; this.saved = v; }});
        invoke(update, object, true, amount);
        var proxy = new Proxy({left: 8, right: 9, out: 0}, {
            get: function (o, k) { gets++; return o[k]; },
            set: function (o, k, v) { sets++; o[k] = v; return true; }
        });
        invoke(update, proxy, false, 2);
        var failure = '';
        Object.defineProperty(object, 'left', {get: function () { gets++; throw 'read-failed'; }});
        try { invoke(update, object, true, 2); } catch (e) { failure = e; }
        function unsafeTail(o, x) { o.a++; o.b = x.value; return o.b; }
        var target = {a: 0, b: 0}, source = {value: 2};
        for (var i = 0; i < 1000; i++) unsafeTail(target, source);
        Object.defineProperty(source, 'value', {get: function () { gets++; throw 'tail-failed'; }});
        try { unsafeTail(target, source); } catch (e) { failure += ':' + e; }
        var result = [numeric, coerced, object.saved, proxy.out, conversions, gets, sets, target.a, target.b, failure].join(':');
        result
    ";
    let expected = "1006:15:20:11:2:5:2:1001:2:read-failed:tail-failed";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn compact_calls_preserve_arguments() {
    let source = r"
        function numeric(a, b) { var saved = a; a = a + b; return saved - a; }
        function strictReceiver(x) { 'use strict'; return this; }
        function looseReceiver(x) { return this; }
        function alternate(a, b) { return a; }
        function invoke(f, a, b) { return f(a, b); }
        function receiver(f, self, x) { return f.call(self, x); }
        for (var i = 0; i < 1000; i++) { numeric(4, 2); invoke(alternate, i, 2); receiver(alternate, null, 2); strictReceiver(1); looseReceiver(1); }
        var sum = 0;
        for (var i = 0; i < 1000; i++) sum += invoke(numeric, i, 2);
        var counter = 0, value = {valueOf: function () { counter++; return 3; }};
        var numbers = [sum, numeric(5), numeric(5, 2, 8), invoke(numeric, 5, value), counter];
        function assign(v) { this.value = v; }
        for (var i = 0; i < 1000; i++) { assign.call({}, i); new assign(i); }
        var made = new assign(42);
        var strict = [receiver(strictReceiver, undefined, 1) === undefined,
            receiver(strictReceiver, null, 1) === null, receiver(strictReceiver, 3, 1) === 3];
        var global = Function('return this')();
        var loose = [receiver(looseReceiver, null, 1) === global,
            receiver(looseReceiver, undefined, 1) === global,
            receiver(looseReceiver, 3, 1).valueOf() === 3];
        var result = numbers.concat(strict, loose, [made.value, made instanceof assign]).join(':');
        result
    ";
    let expected = "-2000:NaN:-2:-3:1:true:true:true:true:true:true:42:true";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn repeated_dense_reads_observe_effects_aliases_and_exact_keys() {
    let source = r"
function split(a, index) {
    var low = a[index] & 16383;
    var high = a[index] >> 14;
    return high * 100000 + low;
}
function update(a, b, index) { var before = a[index]; b[index] = 32775; return before + a[index]; }
function named(a) { var before = a[0]; a['0'] = 32776; return before + a[0]; }
function changeIndex(a, i) { var before = a[i]; i++; return before + a[i]; }
function changeReceiver(a, b, i) { var before = a[i]; a = b; return before + a[i]; }
function conditional(a, i, flag) { var before = a[i]; if (flag) a[i] = 73; return before + a[i]; }
function during(a, action) { var before = a[0]; action(a); return before + ':' + a[0]; }
function reciprocal(a, i) { return 1 / a[i] + 1 / a[i]; }
var warmA = [16385, 32770], warmB = [49155, 65540];
function idle() {}
for (var i = 0; i < 800; i++) {
    warmA[0] = 16385; warmB[0] = 49155;
    split(warmA, 0); update(warmA, warmB, 0); named(warmA);
    changeIndex(warmA, 0); changeReceiver(warmA, warmB, 0);
    conditional(warmA, 0, (i & 1) !== 0); during(warmA, idle); reciprocal(warmA, 0);
}
var answers = [], events = [], gets = 0, inheritedGets = 0, traps = 0, replacements = 0;
answers.push(split([16385], 0));
var getter = [];
Object.defineProperty(getter, '0', {configurable: true, get: function () {
    gets++; events.push('g'); return gets * 16385;
}});
answers.push(split(getter, 0), gets);
var inherited = new Array(1), proto = Object.create(Array.prototype);
Object.defineProperty(proto, '0', {get: function () { inheritedGets++; return inheritedGets * 16385; }});
Object.setPrototypeOf(inherited, proto);
answers.push(split(inherited, 0), inheritedGets);
var proxy = new Proxy([1], {get: function (target, key) {
    traps++; events.push('p'); return traps * 16385;
}});
answers.push(split(proxy, 0), traps);
var replaced = [];
Object.defineProperty(replaced, '0', {configurable: true, get: function () {
    replacements++; Object.defineProperty(replaced, '0', {value: 32770, writable: true, configurable: true});
    return 16385;
}});
answers.push(split(replaced, 0), replacements, replaced[0]);
var coerced = [{valueOf: function () { events.push('c'); coerced[0] = 32770; return 16385; }}];
answers.push(split(coerced, 0), coerced[0]);
var token = {}, throws = 0, throwing = [];
Object.defineProperty(throwing, '0', {get: function () { if (++throws === 2) throw token; return 16385; }});
var sameThrow = false;
try { split(throwing, 0); } catch (error) { sameThrow = error === token; }
answers.push(sameThrow, throws);
var left = [16385], right = [7];
answers.push(update(left, right, 0), left[0], right[0]);
answers.push(update(left, left, 0), left[0], named([16385]));
answers.push(changeIndex([16385, 32770], 0), changeReceiver([16385], [49155], 0));
answers.push(conditional([7], 0, false), conditional([7], 0, true));
var held;
answers.push(during([16385], function (a) { held = new Array(32).fill({stamp: 7}); a[0] = 32775; }));
answers.push(held.length, held[31].stamp);
var indices = [16385]; indices[0.5] = 32770; indices[-1] = 49155; indices[4294967296] = 65540;
answers.push(split(indices, '0'), split(indices, -0), split(indices, 0.5), split(indices, -1), split(indices, 4294967296));
answers.push(split([], 0), split([NaN], 0), split([Infinity], 0), reciprocal([-0], -0));
answers.push(events.join(''), split([49155], 0));
var answer = answers.join('|');
answer
";
    let expected = "100001|200001|2|200001|2|200001|2|200001|1|32770|200001|32770|true|2|32770|16385|32775|49160|32775|49161|49155|65540|14|80|16385:32775|32|7|100001|100001|200002|300003|400004|0|0|0|-Infinity|ggppc|300003";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn rest_arguments_and_numeric_handler_locals_survive_gc_and_handback() {
    let setup = r"
        var events = '', active = false, token = {}, observed, kept;
        function gather(n, ...rest) {
            var whole = 0, fraction = 0.5;
            for (var i = 0; i < n; i++) { whole += i; fraction += 0.25; }
            observed = rest;
            if (active) events += 'r';
            rest[1] = 99;
            // The materialized rest array must not replace the original argument packet.
            return whole + fraction + rest[0].value + rest.length + arguments[2];
        }
        function recover(n, object, tail) {
            var remembered = 40, fraction = 0.125, live = {stamp: 7};
            try {
                remembered += 2;
                var result = gather(n, object, tail);
                if (active) events += 'n';
                return result;
            } catch (error) {
                if (error !== token) throw error;
                events += 'c:' + remembered + ':' + fraction + ':' + live.stamp + ';';
                return remembered + fraction + live.stamp;
            } finally {
                if (active) events += 'f:' + remembered + ':' + fraction + ':' + live.stamp + ';';
            }
        }
        var box = {value: 3};
        for (var warm = 0; warm < 600; warm++) recover(4, box, 5);
    ";
    let observe = r"
        active = true;
        var normal = recover(4, box, 5);
        Object.defineProperty(box, 'value', {get: function() {
            events += 'g';
            kept = [];
            for (var j = 0; j < 20; j++) kept.push({rest: observed});
            throw token;
        }});
        var caught = recover(4, box, 5);
        [normal, caught, observed.length, observed[1], observed[0] === box,
         kept[19].rest === observed, events].join('|')
    ";
    let expected = "17.5|49.125|2|99|true|true|rnf:42:0.125:7;rgc:42:0.125:7;f:42:0.125:7;";
    for every in [1, 17] {
        for handback in [false, true] {
            let mut engine = Engine::new();
            engine.stress_jit(7);
            engine
                .eval(setup)
                .expect("warm the rest-argument callee and its handler-bearing caller");
            assert!(
                engine.jit_counters().entered > 0,
                "warmup must compile actual calls"
            );
            engine.stress_gc(every);
            if handback {
                engine.stress_jit(1);
            }
            let before = (
                engine.jit_counters().entered,
                engine.jit_counters().deopts,
                engine.collections(),
            );
            let answer = engine
                .eval_to_string(observe)
                .expect("rest arguments and handlers preserve state");
            assert_eq!(
                answer.trim_matches(['"', '\'']),
                expected,
                "gc={every}, handback={handback}"
            );
            assert!(
                engine.jit_counters().entered + engine.jit_counters().deopts > before.0 + before.1,
                "the observed calls must enter generated code"
            );
            assert!(
                engine.collections() > before.2,
                "the observed calls must collect"
            );
            if handback {
                assert!(
                    engine.jit_counters().deopts > before.1,
                    "the warmed callee's loop must hand back"
                );
            }
        }
    }
}

#[test]
fn compiled_stores_into_old_things_are_remembered_by_minor_collections() {
    let mut engine = Engine::new();
    // `ROCKJUMPER_GC_STRESS_INCREMENTAL` makes each due collection a slice of a cycle of its own.
    if std::env::var_os("ROCKJUMPER_GC_STRESS_INCREMENTAL").is_some() {
        return;
    }
    engine.stress_jit(7);
    engine.eval_to_string(r"
        var holder = {last: null};
        var bucket = [];
        for (var i = 0; i < 64; i++) bucket.push(null);
        function fill(rounds) {
            for (var i = 0; i < rounds; i++) {
                holder.last = {v: i};
                bucket[i & 63] = {v: i};
            }
        }
        function counter() {
            var last = null;
            return {
                set: function (o) { last = o; },
                get: function () { return last; },
            };
        }
        var c = counter();
        let fixed = null;
        function setFixed(o) { fixed = o; }
        function pushed(n) {
            var out = null;
            {
                let held = null;
                for (var i = 0; i < n; i++) {
                    held = {v: i};
                    if (i == n - 1) out = function () { return held; };
                }
            }
            return out();
        }
        function drive(n) {
            for (var i = 0; i < n; i++) {
                c.set({v: i});
                setFixed({w: i});
            }
        }
        function check(rounds, driven, n) {
            var fine = holder.last.v === rounds - 1;
            for (var k = 0; k < 64; k++) {
                var expect = k;
                while (expect + 64 < rounds) expect += 64;
                fine = fine && bucket[k].v === expect;
            }
            return fine && c.get().v === driven - 1 && fixed.w === driven - 1 && pushed(n).v === n - 1;
        }
        fill(600); drive(600); pushed(600);
    ").unwrap();
    assert!(engine.jit_counters().entered > 0, "nothing ran compiled");
    let calls = engine.jit_counters().entered;
    let collections = engine.collections();
    engine.stress_gc(1);
    let answer = engine
        .eval_to_string("fill(300); drive(200); check(300, 200, 50)")
        .unwrap();
    assert_eq!(
        answer, "true",
        "a store the collector was not told about lost its object"
    );
    assert!(
        engine.jit_counters().entered > calls,
        "the stores did not run compiled"
    );
    assert!(
        engine.collections() > collections + 100,
        "the stores did not run under collection stress"
    );
}

#[test]
fn a_value_stored_into_a_smi_run_widens_its_kind_for_every_reader() {
    let source = r"
        function put(a, v) { a[0] = v; }
        function first(a) { return a[0] + 1; }
        for (var i = 0; i < 300; i++) { put(['x', 'y'], 'z'); first([1, 2, 3]); }
        var smi = [1, 2, 3];
        var before = first(smi);
        put(smi, 'hello');
        before + ':' + first(smi) + ':' + put.length
    ";
    let expected = "2:hello1:2";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn a_number_run_reads_back_its_integers_and_doubles() {
    let source = r"
        function fill(a, n) { for (var i = 0; i < n; i++) a[i] = i % 3 == 0 ? i * 0.5 : i; return a; }
        function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s; }
        var a = fill(new Array(40), 40);
        var index = [0, 0, 0, 0][a[4] - 4];
        var keys = new Map([[a[4], 'four']]);
        var total = 0;
        for (var k = 0; k < 200; k++) total += sum(a);
        [total, a[4] === 4, Object.is(a[4], 4), index, keys.get(4), [0, 1, 2, 3, 4, 5, 6][a[5]], String(a[7]), a.indexOf(8), a.includes(10)].join()
    ";
    let expected = "128700,true,true,0,four,5,7,8,true";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    collecting_calls(source, expected);
}

#[test]
fn kinds_widen_across_the_classes_and_a_site_reads_every_one_it_met() {
    let source = r"
        function put(a, i, v) { a[i] = v; }
        function push(a, v) { a.push(v); return a.length; }
        function lit(x, y) { return [1, 2, x, y]; }
        function read(a, i) { return a[i] * 2; }
        var out = [];
        for (var k = 0; k < 150; k++) {
            var smi = [1, 2, 3, 4];
            put(smi, k & 3, k & 1 ? 0.5 : 7);
            push(smi, k & 2 ? 'x' : 2.25);
            var made = lit(k & 1 ? 1.5 : 3, k & 4 ? 'y' : 4);
            if (k > 140) out.push(smi.join('|') + '/' + made.join('|') + '/' + read(smi, 1) + '/' + read(made, 2));
        }
        out.join(' ')
    ";
    let answer = run(source);
    assert_eq!(run_while_deoptimizing(source), answer);
    let interpreted = {
        let mut engine = Engine::new();
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\''])
            .to_string()
    };
    assert_eq!(answer, interpreted, "compiled and interpreted disagree");
    collecting_calls(source, &answer);
}

#[test]
fn a_nan_with_the_holes_bits_is_no_hole() {
    let source = r"
        var words = new Uint32Array(2); words[0] = 4; words[1] = 0xFFFA0000;
        var odd = new Float64Array(words.buffer)[0];
        function put(a, i, v) { a[i] = v * 1; }
        function get(a, i) { return a[i]; }
        var a = [0.5, 1.5, 2.5];
        for (var k = 0; k < 300; k++) { put(a, k % 3, k % 2 ? odd : 0.25); get(a, k % 3); }
        put(a, 1, odd);
        var b = [0.5, 1.5]; b[1] = odd;
        [1 in a, Number.isNaN(get(a, 1)), a.length, 1 in b, Number.isNaN(b[1]), Object.is(get([-0, 0.5], 0), -0)].join()
    ";
    let expected = "true,true,3,true,true,true";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn keys_sliced_out_of_text_read_and_write_by_their_canonical_name() {
    let source = r"
        var o = {alpha: 1, beta: 2, gamma: 3};
        var text = '.alpha.beta.gamma.delta.';
        function key(k) { var at = [1, 7, 12, 18][k]; return text.slice(at, text.indexOf('.', at)); }
        function read(object, name) { return object[name]; }
        function write(object, name, value) { object[name] = value; }
        var keys = [key(0), key(1), key(2), key(3)];
        var sum = 0, absent = 0;
        for (var i = 0; i < 400; i++) {
            var name = keys[i & 3];
            var value = read(o, name);
            if (value === undefined) absent++; else sum += value;
            if ((i & 3) === 1) write(o, name, 2);
        }
        // A twin nothing else holds, made, found, and let go of.
        var made = {}; made['ep' + 'silon'] = 5;
        var eps = text.slice(0, 0) + 'epsilon'.slice(0);
        var seen = 0;
        for (var j = 0; j < 200; j++) seen += read(made, eps) === 5 ? 1 : 0;
        made = null;
        if (typeof gc === 'function') gc();
        var again = {epsilon: 7};
        for (var j = 0; j < 200; j++) seen += read(again, eps) === 7 ? 1 : 0;
        [sum, absent, o.beta, seen, keys.join('|')].join()
    ";
    let expected = "600,100,2,400,alpha|beta|gamma|delta";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn arguments_elements_read_from_the_run_or_through_the_mapping() {
    let source = r"
        function strict() { 'use strict'; var s = 0; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
        function none() { var s = 0; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s + (arguments[9] === undefined ? 1 : 0); }
        function mapped(a, b) { a = a * 10; return arguments[0] + arguments[1]; }
        function holed() { delete arguments[1]; return (arguments[1] === undefined ? 100 : 0) + arguments[0]; }
        Object.prototype[7] = 1000;
        function inherited() { return arguments[7]; }
        var total = 0;
        for (var k = 0; k < 300; k++) {
            total += strict(1, 2, 3) + none(4, 5) + mapped(k & 3, 1) + holed(2, 3) + inherited(1, 2);
        }
        delete Object.prototype[7];
        [total, strict(), none(), mapped(1, 2), holed(5)].join()
    ";
    let expected = "340200,0,1,12,105";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_compile_inside_a_job_runs_no_other_job() {
    let source = r"
var log = [];
async function* g() { log.push('a'); yield 1; log.push('b'); yield 2; log.push('c'); yield 3; }
(async () => { for await (const v of g()) log.push('v' + v); log.push('done'); })();
var chain = Promise.resolve();
for (let i = 1; i <= 10; i++) chain = chain.then(() => log.push('t' + i));
var out = '';
chain.then(() => { out = log.join(','); });
";
    let expected = "a,t1,v1,b,t2,t3,v2,c,t4,t5,v3,t6,done,t7,t8,t9,t10";
    for stress in 1..=8 {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "stress {stress}"
        );
    }
}

#[test]
fn a_yield_that_stops_without_its_body_leaves_what_the_body_would_have() {
    let source = r"var log = [];
var out = '';
async function* g(n) {
  const fns = [];
  for (let i = 0; i < n; i++) {
    const sent = [i, yield i * 10, i + 1];
    fns.push(() => i + ':' + sent.join('/'));
    try {
      const r = yield Promise.resolve(i + 0.5);
      log.push('r' + r);
    } catch (e) {
      log.push('caught ' + e);
    } finally {
      log.push('fin' + i);
    }
    try { yield Promise.reject('no' + i); } catch (e) { log.push('rej ' + e); }
  }
  return fns.map((f) => f()).join(';');
}
const show = (r) => JSON.stringify(r);
(async () => {
  const it = g(3);
  const rows = [];
  rows.push(show(await it.next('ignored')));
  rows.push(show(await it.next('a')));
  rows.push(show(await it.throw('thrown')));
  rows.push(show(await it.next('c')));
  rows.push(show(await it.next('d')));
  rows.push(show(await it.next('e')));
  // Three requests queued before any is answered.
  const [p1, p2, p3] = [it.next('q1'), it.next('q2'), it.next('q3')];
  rows.push(show(await p1), show(await p2), show(await p3));
  rows.push(show(await it.return('early')));
  // A return at a yield inside a try runs the finally.
  const r = g(3);
  rows.push(show(await r.next()), show(await r.next('x')), show(await r.return('stop')), show(await r.next()));
  // A consumer that does not wait, interleaved with other jobs.
  const h = g(2);
  const ticks = [];
  Promise.resolve().then(() => ticks.push('t1')).then(() => ticks.push('t2')).then(() => ticks.push('t3')).then(() => ticks.push('t4'));
  for await (const v of h) { ticks.push(String(v)); if (ticks.length > 12) break; }
  out = rows.join(' ') + ' | ' + log.join(',') + ' | ' + ticks.join(',');
})().catch((e) => { out = 'FAILED ' + e; });
";
    let expected = r#"{"value":0,"done":false} {"value":0.5,"done":false} {"value":10,"done":false} {"value":1.5,"done":false} {"value":20,"done":false} {"value":2.5,"done":false} {"value":"0:0/a/1;1:1/c/2;2:2/e/3","done":true} {"done":true} {"done":true} {"value":"early","done":true} {"value":0,"done":false} {"value":0.5,"done":false} {"value":"stop","done":true} {"done":true} | caught thrown,fin0,rej no0,rd,fin1,rej no1,rq1,fin2,rej no2,fin0,rundefined,fin0,rej no0,rundefined,fin1,rej no1 | t1,t2,0,t3,t4,0.5,10,1.5"#;
    for stress in 1..=8 {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "stress {stress}"
        );
    }
    let mut engine = Engine::new();
    engine.eval_to_string(source).unwrap();
    engine.run_jobs();
    assert_eq!(
        engine
            .eval_to_string("out")
            .unwrap()
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn an_await_of_a_fulfilled_promise_is_one_job_and_only_for_a_plain_one() {
    let source = r"var log = [];
var out = '';
async function f1() { await Promise.resolve(1); log.push('f1a'); await Promise.resolve(2); log.push('f1b'); return 'r1'; }
async function f2() { const p = Promise.resolve(3); p.constructor = function () {}; await p; log.push('f2 patched'); }
class MyP extends Promise {}
async function f3() { await MyP.resolve(4); log.push('f3 subclass'); }
async function f4() { const t = { then(r) { log.push('then called'); r(5); } }; await t; log.push('f4 thenable'); }
async function f5() { const p = Promise.resolve(6); await p; await p; log.push('f5 twice'); }
async function f6() { try { await Promise.reject(new Error('x')); } catch (e) { log.push('f6 caught ' + e.message); } await Promise.resolve(); log.push('f6 after'); }
async function f7() { const p = Promise.resolve(7); Object.defineProperty(p, 'then', { value() { log.push('own then'); return Promise.prototype.then.apply(this, arguments); } }); await p; log.push('f7 own then'); }
async function* g1() { await Promise.resolve(1); log.push('g1a'); const x = yield Promise.resolve(2); log.push('g1b ' + x); await Promise.resolve(3); return 'gr'; }
async function f8() { const it = g1(); const a = await it.next(); const b = await it.next('s'); log.push('f8 ' + JSON.stringify([a, b])); }
async function f9() { for await (const v of [Promise.resolve('p1'), 'p2', Promise.resolve('p3')]) log.push('f9 ' + v); }
Promise.resolve().then(() => log.push('t1')).then(() => log.push('t2')).then(() => log.push('t3')).then(() => log.push('t4')).then(() => log.push('t5')).then(() => log.push('t6')).then(() => log.push('t7')).then(() => log.push('t8'));
f1(); f2(); f3(); f4(); f5(); f6(); f7(); f8(); f9();
Promise.resolve().then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => 0).then(() => { out = log.join(','); if (typeof print === 'function') print(out); });
";
    let expected = r#"t1,f1a,then called,f6 caught x,f7 own then,g1a,t2,f1b,f4 thenable,f5 twice,f6 after,f9 p1,t3,f2 patched,f3 subclass,g1b s,t4,f9 p2,t5,t6,f8 [{"value":2,"done":false},{"value":"gr","done":true}],f9 p3,t7,t8"#;
    for stress in 1..=8 {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "stress {stress}"
        );
    }
    let mut engine = Engine::new();
    engine.eval_to_string(source).unwrap();
    engine.run_jobs();
    assert_eq!(
        engine
            .eval_to_string("out")
            .unwrap()
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_bitwise_operator_takes_the_undefined_it_knows_as_zero() {
    let body = r"
function missing(a, b, c) { return a + (b | 0) + (c | 0); }
function bits(a, b) { return [a | b, a & b, a ^ b, a << b, a >> b, a >>> b, ~b]; }
function stored(a) { const t = new Int32Array(1); t[0] = a; const u = new Uint8ClampedArray(1); u[0] = a; return t[0] + u[0]; }
function sum(xs) { let s = 0; for (const x of xs) s = (s + x) | 0; return s; }
var total = 0;
function warm() {
  let acc = 0;
  for (let i = 0; i < 40; i++) {
    acc = (acc + missing(i)) | 0;
    acc = (acc + missing(i, null, undefined)) | 0;
    acc = (acc + sum(bits(i + 7))) | 0;
    acc = (acc + sum(bits(i + 7, null))) | 0;
    acc = (acc + sum(bits(null, i))) | 0;
    acc = (acc + sum(bits(undefined, undefined))) | 0;
    acc = (acc + stored(undefined) + stored(null) + stored(i)) | 0;
  }
  total = (total + acc) | 0;
}
";
    let ask = "total + ' ' + JSON.stringify([bits(5), bits(5, null), bits(undefined, 3)]) + ' ' + missing(4) + ' ' + stored(undefined)";
    assert_eq!(
        hot(body, ask),
        "2868000 [[5,0,5,5,5,5,-1],[5,0,5,5,5,5,-1],[3,0,3,0,0,0,-4]] 4 0"
    );
}

#[test]
fn an_ordering_takes_the_oddball_it_knows_as_its_number() {
    let body = r"
function inside(t, near, far) { return t < near || t > far ? 0 : 1; }
function ordered(a, b) { return [a < b, a > b, a <= b, a >= b].map(Number).join(''); }
var total = 0, seen = '';
function warm() {
  let acc = 0;
  for (let i = 0; i < 40; i++) {
    acc += inside(i);
    acc += inside(i, 10) * 2;
    acc += inside(i, 10, 30) * 4;
    acc += inside(i, null, true) * 8;
    acc += inside(i - 20, false, null) * 16;
  }
  total += acc;
  seen = [ordered(1), ordered(1, null), ordered(-1, null), ordered(0, false), ordered(2, true), ordered(undefined, 1), ordered(null, 1), ordered(true, 1), ordered(NaN, undefined), ordered(0.5, true)].join(' ');
}
";
    assert_eq!(
        hot(body, "total + ' ' + seen"),
        "43200 0000 0101 1010 0011 0101 0000 1010 0011 0000 1010"
    );
}

#[test]
fn a_base_constructor_under_many_subclasses_is_not_compiled_once_a_store() {
    let source = concat!(
        include_str!("data/many-subclass-stores.js"),
        "\nmanySubclassStoresResult"
    );
    let expected = "32846887.5 200000 25560250";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    // Each of the twelve stores changes the layout, twice. A body kept until its replacement is in
    // deopts at most `jit::KEEP_EXITS` times. Not under GC stress, which frees the layouts too.
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts < 15 || collections_stressed(),
        "{deopts} deopts: a store site was bet on one of the layouts it met"
    );
}

#[test]
fn a_call_of_one_of_several_getters_compiles() {
    let source = r"
class A { get f() { return (x) => x + 1; } run(i) { return this.f(i); } }
class B extends A { get f() { return (x) => x * 2; } }
class C extends A { get f() { return (x) => x - 3; } }
const items = [new A(), new B(), new C()];
let total = 0;
for (let i = 0; i < 30000; i++) total += items[i % 3].run(i);
String(total)";
    assert_eq!(run(source), "599960000");
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        "599960000"
    );
    assert_eq!(engine.jit_counters().refused, 0, "a body was refused");
}

#[test]
fn additions_by_symbol_and_a_functions_names_answer_from_the_table() {
    let source = concat!(
        include_str!("data/symbol-keyed-table.js"),
        "\nsymbolKeyedTableResult"
    );
    let expected = "9026500 400 200 true 3000 null,null,0,sloppy,";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn keys_made_fresh_for_each_access_read_and_write_as_names() {
    let source = concat!(
        include_str!("data/fresh-string-keys.js"),
        "\nfreshStringKeysResult"
    );
    let expected = "516500 1,2,30,1000,undefined,twelve,[object Object],fn, 17999 1500 1 9003000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_lifted_kind_check_that_fails_outside_its_loop_keeps_the_checks_in_place() {
    let source = concat!(
        include_str!("data/lifted-kind-check.js"),
        "\nliftedKindCheckResult"
    );
    let expected = "62000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts < 30,
        "{deopts} deopts: a lifted kind check lost at every compile"
    );
}

#[test]
fn a_proxy_is_never_answered_from_what_ordinary_objects_taught_the_table() {
    let source = concat!(
        include_str!("data/proxy-through-table.js"),
        "\nproxyThroughTableResult"
    );
    let expected = "42,42,42,other,other,other,42,42,42,true,true,true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_read_site_that_meets_proxies_is_not_bet_on_its_other_layouts() {
    let source = concat!(
        include_str!("data/proxy-at-read-site.js"),
        "\nproxyAtReadSiteResult"
    );
    let expected = "bb!null";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.stress_jit(7);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
    let deopts = engine.jit_counters().deopts;
    assert!(
        deopts < 12,
        "{deopts} deopts: a site bet on its plain layouts and left at every proxy"
    );
}

#[test]
fn a_call_from_compiled_code_into_the_engine_roots_nothing_past_itself() {
    let source = r"
var target = { a: 1 };
var p = new Proxy(target, { get(t, k) { return t[k]; } });
var q = new Proxy(target, {});
function read(o) { return o.a; }
var s = 0;
for (var i = 0; i < 20000; i++) s += read(i & 1 ? p : q);
s
";
    for stress in [1, 7] {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        assert_eq!(engine.eval_to_string(source).unwrap(), "20000");
        let held = engine
            .heap_roots()
            .iter()
            .filter(|root| root.why == "a built-in's roots")
            .count();
        assert!(
            held < 100,
            "stress {stress}: {held} values left on the root list by 20 000 reads of a proxy"
        );
    }
}

#[test]
fn a_name_read_before_it_is_written_is_answered_both_ways_until_the_prototype_changes() {
    let source = concat!(
        include_str!("data/absent-then-added.js"),
        "\nabsentThenAddedResult"
    );
    let expected =
        "35994000:0:6000:6000 42000:3000:3000:0 30000:3000:3000:0 3000 36006000:0:6000:6000 1000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn an_addition_past_an_objects_record_grows_its_run_in_the_code() {
    let source = concat!(
        include_str!("data/megamorphic-additions-spill.js"),
        "\nmegamorphicAdditionsSpillResult"
    );
    let expected = "672275955:167980:1:1 81731355:54420:429:1 81731355:54420:429:273";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_store_of_the_value_a_constant_slot_holds_is_left_out_until_the_slot_changes() {
    let source = concat!(
        include_str!("data/same-value-store.js"),
        "\nsameValueStoreResult"
    );
    let expected = "13495500 0,true;1,true;2,true; 3800 undefined,thing,thing";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn an_array_shortened_by_its_length_is_cut_in_the_code_and_otherwise_by_the_engine() {
    let source = concat!(
        include_str!("data/array-length-store.js"),
        "\narrayLengthStoreResult"
    );
    let expected = "226016 5:false:undefined RangeError RangeError RangeError RangeError 1:1 3 TypeError 3:3 2:7 2:2:true 6:2:undefined 4";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_functions_names_are_written_through_the_table_but_caller_and_arguments() {
    let source = concat!(
        include_str!("data/function-stores.js"),
        "\nfunctionStoresResult"
    );
    let expected = "18003000 | sloppy setArguments object/object 2000; sloppy setCaller object/object 2000; strict setArguments TypeError 2000; strict setCaller TypeError 2000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_receiver_read_as_an_object_before_a_loop_has_its_method_looked_up_once() {
    let source = concat!(
        include_str!("data/made-receiver-loop.js"),
        "\nmadeReceiverLoopResult"
    );
    let expected = "576000 824000 38250";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_setter_up_the_chain_is_called_from_compiled_code_at_a_megamorphic_write() {
    let source = concat!(
        include_str!("data/megamorphic-setters.js"),
        "\nmegamorphicSettersResult"
    );
    let expected = "14388000 24000 24300 300 300 300 300 1200 600";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn a_literal_key_probes_the_shared_table_as_the_name_it_reads_as() {
    let source = concat!(include_str!("data/literal-keys.js"), "\nliteralKeysResult");
    let expected = "24 22360800 11200 u+-n+-t+-f+- 22400";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn an_accessor_of_the_objects_own_is_called_from_compiled_code_through_the_table() {
    let source = concat!(
        include_str!("data/own-accessors.js"),
        "\nownAccessorsResult"
    );
    let expected = "322000 2000 300000 ,plain,60 300 460000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(
        Engine::new()
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected
    );
}

#[test]
fn the_promise_combinators_walk_an_array_by_index_where_its_iteration_is_the_realms() {
    let source = include_str!("data/combinator-arrays.js");
    let expected = "all-many:1999000 any-none!p/q any:y growing:1/2/thenable/late holes:1/got/3 own-iterator:own race:fast reject!no replaced:replaced restored:4/5 settled:fa/rb/fc subclass:s1/s2";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 1 { 1 } else { 7 });
        if mode == 2 {
            engine.stress_gc(1);
        }
        engine.eval_to_string(source).unwrap();
        engine.run_jobs();
        assert_eq!(
            engine
                .eval_to_string("out.sort().join(' ')")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn a_keyed_access_by_a_name_is_answered_from_the_table_in_the_interpreter() {
    let source = concat!(include_str!("data/keyed-names.js"), "\nkeyedNamesResult");
    let expected = "30000 20000 2995,2996,2997,2998,2999 2010 2999 48000 2:undefined:20 4000 22000 1999:false found undefined 1 2000 5000:trap 4000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn an_integer_remainder_keeps_the_dividends_sign_and_its_negative_zero() {
    let source = r"
        var out = [];
        var xs = [7, -7, 6, -6, 0, -2147483648, 2147483647, 5.5, -0];
        var ys = [3, -3, 1, -1, 2147483647, -2147483648, 0, 2.5, -0];
        function rem(x, y) { return x % y; }
        for (var r = 0; r < 300; r++) {
          out.length = 0;
          for (var i = 0; i < xs.length; i++) for (var j = 0; j < ys.length; j++) {
            var v = rem(xs[i], ys[j]);
            out.push(Object.is(v, -0) ? '-0' : String(v));
          }
        }
        out.join(',')";
    let expected = "1,1,0,0,7,7,NaN,2,NaN,-1,-1,-0,-0,-7,-7,NaN,-2,NaN,0,0,0,0,6,6,NaN,1,NaN,-0,-0,-0,-0,-6,-6,NaN,-1,NaN,0,0,0,0,0,0,NaN,0,NaN,-2,-2,-0,-0,-1,-0,NaN,-0.5,NaN,1,1,0,0,0,2147483647,NaN,2,NaN,2.5,2.5,0.5,0.5,5.5,5.5,NaN,0.5,NaN,-0,-0,-0,-0,-0,-0,NaN,-0,NaN";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_proxys_get_trap_is_called_in_the_dispatch_chain_and_its_answer_vouched_for() {
    let source = concat!(
        include_str!("data/proxy-get-traps.js"),
        "\nproxyGetTrapsResult"
    );
    let expected = "36000:6000 self:7 14000 5 arrow:q bound:r function true thrown undefined/undefined/undefined frozen checked 2 accessor checked undefined revoked proxy receiver 10 249000 symbol:Symbol(Symbol.iterator),string:1,string:x,string:0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn stores_in_and_call_are_answered_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/chain-stores-in-call.js"),
        "\nchainStoresInCallResult"
    );
    let expected = "2992,2993,2994,2995,2996,2997,2998,2999 1500 string:s799 frozen,v1098,100,false 2000:200:300 33000 true false,true true,true,false,false,true,true,true type error 643500 object,undefined,object,number,object,109 class refused 16,proxy:2,9 not callable";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn derived_constructors_and_super_calls_are_entered_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/construct-in-chain.js"),
        "\nconstructInChainResult"
    );
    let expected = "4546500 D,D,true,true,own,axseenAbyseenBcz own object:true:false back forgot super super twice returned early returned a number true,Other,Other,false 3:list:true m:1:true 2 9 4 124750:6:true:2 8 9 caught RangeError not a constructor 20100";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn a_spread_construct_is_held_to_the_stack_budget_compiled_as_interpreted() {
    // Of a list the compiled code does not know, too long for the budget's stack either way.
    let source = "function F() { this.n = arguments.length; } function G(a) { this.a = a; }
        var big = new Set(); for (var i = 0; i < 300000; i++) big.add(i);
        function mk(C, xs) { return new C(...xs); }
        for (var i = 0; i < 3000; i++) { mk(F, new Set([1, 2])); mk(G, new Set([1])); }
        var out = [];
        for (var C of [F, G, Object, Array]) { try { mk(C, big); out.push(C.name + ' made'); } catch (e) { out.push(C.name + ' ' + e.constructor.name); } }
        out.join()";
    for compiled in [false, true] {
        let mut engine = Engine::new();
        engine.set_stack_budget(1 << 20);
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("it runs")
                .trim_matches(['"', '\'']),
            "F RangeError,G RangeError,Object RangeError,Array RangeError",
            "compiled {compiled}"
        );
    }
}

#[test]
fn a_new_of_no_constructor_names_it_as_written_in_every_tier() {
    // Spread or not, of a list known or not, interpreted, and compiled hot in line where the
    // compiled code throws.
    let source = "var num = 5, o = { inner: {} }, args = [1], set = new Set([1]), text = 'ab';
        var made = [() => new num(), () => new o.inner(1), () => new num(...args), () => new o.inner(...args),
            () => new num(...set), () => new o.inner(...text)];
        function via(f) { return f(); }
        var seen = {};
        for (var i = 0; i < 3000; i++) for (var f of made) { try { via(f); } catch (e) { seen[e.message] = 1; } }
        Object.keys(seen).join('|')";
    for compiled in [false, true] {
        let mut engine = Engine::new();
        if compiled {
            engine.set_compiling_in_line(true);
        } else {
            engine.set_compiling(false);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("it runs")
                .trim_matches(['"', '\'']),
            "num is not a constructor|o.inner is not a constructor",
            "compiled {compiled}"
        );
    }
}

#[test]
fn a_compiled_generator_body_runs_as_no_built_in_as_interpreted() {
    // Resumed by a built-in's `next`, the body still names what it called, and an iterator it
    // closes is worded as the program's own.
    let source = "var o = {};
        var it = { [Symbol.iterator]() { return this; }, next() { return { value: 1, done: false }; }, return() { return 5; } };
        var g = function* () { yield 1; return o.gen(); };
        var h = function* () { yield 1; for (var x of it) break; };
        var out = [];
        for (var f of [g, h]) for (var i = 0; i < 3; i++) { try { [...f()]; } catch (e) { out.push(e.message); } }
        out.join('|')";
    let mut answers = Vec::new();
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        answers.push(engine.eval_to_string(source).expect("it runs"));
    }
    assert!(
        answers[0].contains("o.gen is not a function"),
        "{}",
        answers[0]
    );
    assert_eq!(answers[1], answers[0]);
}

#[test]
fn a_reflected_functions_arguments_and_caller_answer_hot_as_cold() {
    // `f.arguments` and `f.caller` answer from the activation in every tier, for a function's own
    // read, a callee's and a forwarded call's. A caller inlined into `round` still answers by name.
    // Only the round where a background compile lands may see `null`.
    let source = "function take() { return Array.prototype.join.call(arguments, '|'); }
        function own(a) { return '' + own.arguments[0] + own.arguments.length; }
        function peek() { return outer.arguments.length + ':' + outer.arguments[0]; }
        function outer(a) { return peek(); }
        function forwards(a, b) { take.apply(this, arguments); return forwards.arguments.length + ''; }
        function viaCaller() { return viaCaller.caller === null ? 'null' : viaCaller.caller.name; }
        function a2() { return viaCaller(); }
        var finding = 0;
        function round(f) {
          var seen = new Set(), found = false;
          for (var k = 0; k < 3000; k++) { var said = f(); if (said === 'null') found = true; else seen.add(said); }
          finding += found;
          return [...seen].join(',');
        }
        round(a2);
        var answers = [round(() => own(5)), round(() => outer(7, 8)), round(() => forwards(1, 2, 3))];
        round(a2);
        answers.push(round(a2));
        answers.join(' ') + ' ' + (finding <= 1)";
    for mode in ["interpreted", "default", "stress"] {
        let mut engine = Engine::new();
        match mode {
            "interpreted" => engine.set_compiling(false),
            "stress" => engine.stress_jit(1),
            _ => {}
        }
        assert_eq!(
            engine.eval_to_string(source).expect("it runs"),
            "'51 2:7 3 a2 true'",
            "{mode}"
        );
    }
}

#[test]
fn a_sloppy_frame_hands_out_its_function_compiled_as_interpreted() {
    // A site's `getFunction()` of a plain sloppy function its receiver does not hold by its name,
    // called with nothing and as a method.
    let source = "Error.prepareStackTrace = (e, sites) => sites;
        function make() { return function inner() { return new Error('x').stack[0].getFunction(); }; }
        const plain = make();
        const holder = { method: make() };
        let all = true;
        for (let i = 0; i < 300; i++) all = all && plain() === plain && holder.method() === holder.method;
        Error.prepareStackTrace = undefined;
        all";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        } else {
            engine.set_compiling(false);
        }
        assert_eq!(
            engine.eval_to_string(source).expect("it runs"),
            "true",
            "stress {stress}"
        );
    }
}

#[test]
fn an_arrow_frame_hands_out_its_calls_receiver_compiled_as_interpreted() {
    // An arrow binds no `this`, its site's is the call's, the global object where a sloppy one is
    // called with nothing, as a sloppy function's is.
    let source = "Error.prepareStackTrace = (e, sites) => sites;
        const arrow = () => new Error('x').stack[0].getThis();
        const holder = { arrow };
        function sloppy() { return new Error('y').stack[0].getThis(); }
        let all = true;
        for (let i = 0; i < 300; i++) {
            all = all && arrow() === globalThis && arrow.call(null) === globalThis
                && holder.arrow() === holder && sloppy() === globalThis;
        }
        Error.prepareStackTrace = undefined;
        all";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        } else {
            engine.set_compiling(false);
        }
        assert_eq!(
            engine.eval_to_string(source).expect("it runs"),
            "true",
            "stress {stress}"
        );
    }
}

#[test]
fn strings_are_iterated_by_code_point_and_their_iterators_stay_observable() {
    let source = concat!(
        include_str!("data/string-iteration.js"),
        "\nstringIterationResult"
    );
    let expected = "34000 1121111 61,e9,1f600,62,d800,63,dc00 {\"done\":true}{\"done\":true} replaced a|b|c 0 0 3 not a string iterator 123 null refused refused after [],refused after [] 114570000 yz";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn rest_parameters_spreads_and_empty_literals_are_made_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/rest-spread-literal.js"),
        "\nrestSpreadLiteralResult"
    );
    let expected = "114000 1 21 ab 2,3,1 [1,\"a\",null] 36000 [1,null,3] 1,2,1,2 6 7,8,9 [1,2] 4510500 true  false x 0,x 1,2,3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn class_fields_and_derived_construction_run_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/class-fields-in-chain.js"),
        "\nfieldsInChainResult"
    );
    let expected = "503998 4000 1,2,3,k,undefined,1,80,5,static,x/y/computed/seen/bound/viaPrivate/id/z/scale caught RangeError elsewhere:stamped:true:false";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn global_lexicals_of_other_scripts_are_read_from_their_slots() {
    let scripts = [
        "let counter = 0; const LIMIT = 7; class Shape { constructor(n) { this.n = n; } area() { return this.n * LIMIT; } } globalThis.shadowed = 'object'; var out = []; function readLate() { return late; } function readShadowed() { return shadowed; }",
        "function work() { var total = 0; for (var i = 0; i < 2000; i++) { counter = counter + 1; total += new Shape(i & 3).area() + LIMIT; } return total; } out.push(work(), counter); try { (function () { LIMIT = 1; })(); out.push('no error'); } catch (e) { out.push(e.constructor.name); } try { readLate(); out.push('no error'); } catch (e) { out.push(e.constructor.name); } var seen = ''; for (var i = 0; i < 300; i++) seen = readShadowed(); out.push(seen);",
        "try { readLate(); out.push('no error'); } catch (e) { out.push('tdz ' + e.constructor.name); } let late = 'late'; let shadowed = 'lexical'; var later = ''; for (var i = 0; i < 300; i++) { later = readLate() + ':' + readShadowed(); counter++; } out.push(later, counter, globalThis.shadowed, typeof Shape, work(), counter);",
    ];
    let expected = "35000 2000 TypeError ReferenceError object tdz ReferenceError late:lexical 2300 object function 35000 4300";
    for mode in 0..4 {
        let mut engine = Engine::new();
        match mode {
            0 => engine.stress_jit(7),
            1 => engine.stress_jit(1),
            2 => {
                engine.stress_jit(7);
                engine.stress_gc(1);
            }
            _ => engine.set_compiling(false),
        }
        for script in scripts {
            engine.eval_to_string(script).unwrap();
        }
        assert_eq!(
            engine
                .eval_to_string("out.join(' ')")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn small_instructions_are_answered_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/small-instructions.js"),
        "\nsmallInstructionsResult"
    );
    let expected = "0,1,-1,1.5,01,obj|2000 1999:0:NaN:1.25:s:o:999.5 arrow,plain,klass,method,comp1,get g fixed 2019000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn for_in_and_table_iterators_step_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/iteration-steps.js"),
        "\niterationStepsResult"
    );
    let expected =
        "23996 owninherited xz p mimjninj 0string1string2string 36000 abc246 12345 13 19 3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn bigint_operators_are_answered_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/bigint-operators.js"),
        "\nbigintOperatorsResult"
    );
    let expected = "ac23f28815235d8c9dc1 12000 -1 -3 true true true true false RangeError RangeError TypeError true true true false 18446744073709551615";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn getters_are_called_in_the_dispatch_chain() {
    let source = concat!(
        include_str!("data/getters-in-chain.js"),
        "\ngettersInChainResult"
    );
    let expected = "5281420 3000 base:d base:d 13 bound ok RangeError:getter 9";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn regexp_literals_are_shared_and_for_in_stops_at_an_empty_chain() {
    let source = concat!(
        include_str!("data/regexp-literals-and-for-in.js"),
        "\nregexpForInResult"
    );
    let expected = "true | 0 | true | i | bb | 5 | 500 | z,y | 388500 | 0,1,b,a | f | 0,1,extra | a,leak | z,y,leak | a | s | q | p | 0,1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn instance_accessors_are_read_by_their_layout() {
    let source = concat!(
        include_str!("data/instance-accessors.js"),
        "\ninstanceAccessorsResult"
    );
    let expected = "291378 3000";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn names_read_by_name_learn_the_global() {
    let scripts = [
        "var out = [];\nglobalThis.G = 1; globalThis.H = 2; globalThis.D = 3;\nclass Runner { run(text) { let local = 10; return eval(text); } }\nvar made = new Runner().run('(function () { var s = 0; for (var i = 0; i < 300; i++) s += G + H + local + (typeof Missing === \"undefined\" ? 1 : 0); return [s, function () { return G; }, function () { return D; }]; })()');\nout.push(made[0], made[1]());\nfunction sloppy() {\n  var readG = eval('(function () { return G; })');\n  var before = 0; for (var i = 0; i < 300; i++) before += readG();\n  eval('var G = 100');\n  return [before, readG()];\n}\nout.push(sloppy().join(':'));\nvar withObj = { H: 'from with' };\nwith (withObj) { var viaWith = function () { return H; }; }\nvar w = 0; for (var i = 0; i < 300; i++) w = viaWith();\ndelete withObj.H; out.push(w, viaWith());\nvar acc = 0; for (var i = 0; i < 300; i++) acc += made[1]();\nObject.defineProperty(globalThis, 'G', { get: function () { return 7; }, configurable: true });\nout.push(acc, made[1]());\nfor (var i = 0; i < 300; i++) made[2]();\ndelete globalThis.D;\ntry { made[2](); out.push('no error'); } catch (e) { out.push(e.constructor.name); }\n",
        "let H = 'lexical';\nout.push(new Runner().run('(function () { return H; })')());\n",
    ];
    let expected = "4200 | 1 | 300:100 | from with | 2 | 300 | 7 | ReferenceError | lexical";
    for mode in 0..4 {
        let mut engine = Engine::new();
        match mode {
            0 => engine.stress_jit(7),
            1 => engine.stress_jit(1),
            2 => {
                engine.stress_jit(7);
                engine.stress_gc(1);
            }
            _ => engine.set_compiling(false),
        }
        for script in scripts {
            engine.eval_to_string(script).unwrap();
        }
        assert_eq!(
            engine
                .eval_to_string("out.join(' | ')")
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn bound_functions_are_called_as_the_calls_they_stand_for() {
    let source = concat!(include_str!("data/bound-calls.js"), "\nboundCallsResult");
    let expected = "465000 object number object undefined 9 7 TypeError 3 true 12:1,2,3,4,5,6,7,8,9,10,11,12 RangeError 500";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn typed_array_lengths_are_read_from_the_line() {
    let source = concat!(
        include_str!("data/typed-length-reads.js"),
        "\ntypedLengthResult"
    );
    let expected = "93378 1400 16,4,2,0 0 0 true 40 own 0 replaced 9 replaced 9 false 9 2 3 o";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn typed_arrays_are_iterated_in_the_chain() {
    let source = concat!(
        include_str!("data/typed-iteration.js"),
        "\ntypedIterationResult"
    );
    let expected = "343625971360 80 5,6,7 1,2,3,4,0,0,0 1,2,TypeError 1.5,2.5,TypeError 9,8 0,1,0:4,1:5 {\"value\":3,\"done\":false} 100,200,1,2";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn bigints_take_the_fused_instructions_in_the_chain() {
    let source = concat!(include_str!("data/bigint-fused.js"), "\nbigintFusedResult");
    let expected = "153243002136 | 305,1236,313,1550,1545,-4,176,310,309,-305,29503629,4,309,305,2472,154,1 | lL---n100 -L-Ge-001 --gG-n010 lL---n100 -L-G-n000 --gG-n010 -L-G-n000 --gG-n010 lL---n100 lL---n100 --gG-n010 lL---n100 -----n000 -L-G-n000 -L-G-n000 | fttt | 25 | RangeError | RangeError | TypeError | TypeError | RangeError | TypeError | -3 | 1,2,4,1.4142135623730951,0.5,1.2599210498948732,NaN,Infinity,2147483648,Infinity,1,-2,4,NaN,-0.5,NaN,NaN,Infinity,-2147483648,Infinity,1,0.5,0.25,0.7071067811865476,2,0.7937005259840998,NaN,0,4.656612873077393e-10,5.562684646268003e-309,1,-0,0,0,-Infinity,0,NaN,0,-0,0,1,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,NaN,1,Infinity,Infinity,Infinity,0,Infinity,NaN,Infinity,Infinity,Infinity,1,-8,64,NaN,-0.125,NaN,NaN,Infinity,-9.903520314283042e+27,Infinity,1,10,100,3.1622776601683795,0.1,2.154434690031884,NaN,Infinity,1e+31,Infinity | 4294967295,536870911,0,5,0,0,2147483648,268435456,7,2147483647,268435455,0,1,0,3,4294967295,536870911,0,0,0,7,0,0,7,0,0,7,4230196224,528774528,7";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn typed_elements_are_read_and_written_through_their_windows() {
    let source = concat!(
        include_str!("data/typed-elements.js"),
        "\ntypedElementsResult"
    );
    let expected = "Int8Array:0,1,-1,127,-128,-1,0,127,-1,-1,0,-1,0,-1,0,1,2,-1,-2,-1,0,0,0,0,0,0 | Uint8Array:0,1,255,127,128,255,0,127,255,255,0,255,0,255,0,1,2,255,254,255,0,0,0,0,0,0 | Uint8ClampedArray:0,1,0,127,128,255,255,0,255,255,255,255,255,0,255,2,2,0,254,255,0,0,255,0,255,0 | Int16Array:0,1,-1,127,128,255,256,-129,32767,-1,0,-1,0,-1,0,1,2,-1,254,255,0,0,0,0,0,0 | Uint16Array:0,1,65535,127,128,255,256,65407,32767,65535,0,65535,0,65535,0,1,2,65535,254,255,0,0,0,0,0,0 | Int32Array:0,1,-1,127,128,255,256,-129,32767,65535,65536,2147483647,-2147483648,2147483647,0,1,2,-1,254,255,0,0,0,0,0,0 | Uint32Array:0,1,4294967295,127,128,255,256,4294967167,32767,65535,65536,2147483647,2147483648,2147483647,0,1,2,4294967295,254,255,0,0,0,0,0,0 | Float32Array:0,1,-1,127,128,255,256,-129,32767,65535,65536,2147483648,2147483648,-2147483648,4294967296,1.5,2.5,-1.5,254.5,255.5,NaN,-0,Infinity,-Infinity,Infinity,0.10000000149011612 | Float64Array:0,1,-1,127,128,255,256,-129,32767,65535,65536,2147483647,2147483648,-2147483649,4294967296,1.5,2.5,-1.5,254.5,255.5,NaN,-0,Infinity,-Infinity,1e+300,0.1 | 0,0,239,190,0,0,0,0,4,3,2,1,8,6,4,2,12,9,6,3,16,12,8,4,0,0 | 31 | 67636240 |  |  | 7 | 4 | 0 | 10,11,12,33,0,0,0,77 | 10,11,12,33 | 5 | undefined | 2 | 0 | 10,5,0,0,0,0,0,0,0,0,0,0,0,0,0,0 | 5 | undefined | 0 | 11.5 | 13,14,13,14 | 253166.6666666666";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn setters_are_called_from_the_chain() {
    let source = concat!(
        include_str!("data/setters-in-chain.js"),
        "\nsettersInChainResult"
    );
    let expected = "600 600 300 299 300 600 7 TypeError too big 41 40 31 29 false proto 50 99 0 L19! 0123456789";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn plain_primitives_are_compared_in_the_chain() {
    let source = concat!(
        include_str!("data/plain-comparisons.js"),
        "\nplainComparisonsResult"
    );
    let expected = "f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,5aa,c33,5aa,5aa,5aa,c33,3cc,c33,f00,c33,f00,3cc,5aa,3cc,3cc,3cc,5aa,3cc,c33,f00,c33,f00,5aa,c33,5aa,5aa,5aa,c33,3cc,c33,f00,c33,f00,5aa,c33,5aa,5aa,5aa,c33,3cc,c33,f00,c33,f00,5aa,c33,5aa,5aa,5aa,c33,3cc,c33,f00,c33,f00,3cc,5aa,3cc,3cc,3cc,5aa,3cc,c33,f00,c33,f00,c33,c33,c33,c33,c33,c33,5aa,c33,f00,c33,f00,3cc,3cc,3cc,3cc,3cc,3cc,3cc,5aa,f00,c33,f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,f00,3cc,3cc,3cc,3cc,3cc,3cc,3cc,3cc,f00,5aa, 0,2,2,2,2,2,2,2,1,0,1,0,2,1,2,2,2,1,2,1,0,1,0,0,0,0,0,0,0,0,0,0,0,0,2,2,2,2,2,2,2,2,0,1,0,2,2,2,2,2,2,2,1,0,1,0,0,0,0,0,0,0,0,0,0,0,";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn arguments_length_needs_no_arguments_object() {
    let source = concat!(
        include_str!("data/arguments-length.js"),
        "\nargumentsLengthResult"
    );
    let expected = "2100 2:1:2 2:9 7  2 3 2 7 3 3/4-5-6";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn keyed_additions_are_taught_to_the_table() {
    let source = concat!(
        include_str!("data/keyed-additions.js"),
        "\nkeyedAdditionsResult"
    );
    let expected = "21100 true,true,setter 30,false,setter 31 20 40 1 1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn plain_elements_and_absent_indices_are_read_in_place() {
    let source = concat!(
        include_str!("data/plain-elements.js"),
        "\nplainElementsResult"
    );
    let expected = "12 3 far  1_3_______11_ three,,20,,got,,b,,trap 2 0000000000000000000011111111111111111111  from proto";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn loops_are_left_in_the_chain() {
    let source = concat!(
        include_str!("data/iterator-close.js"),
        "\niteratorCloseResult"
    );
    let expected = "1800 1050 300 3 20";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn iterators_are_opened_through_their_lines() {
    let source = concat!(
        include_str!("data/iterator-open.js"),
        "\niteratorOpenResult"
    );
    let expected = "4400 yhey 0,1,own,g0,0,1,own,g0,0,1,own,g0 0,1,patched,patched";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn a_jump_forward_by_one_is_no_loop_to_enter() {
    // The arms of a `try` meet after the `catch`'s last jump, a jump forward by one. That is no
    // loop, so nothing enters compiled code there.
    let mut engine = Engine::new();
    engine.set_compiling_in_line(true);
    let answer = engine
        .eval_to_string(
            "function f(i) { let n = 0; try { if (i & 1) throw i; n = 1; } catch (e) { n = 2; } return n; }
             Array.from({ length: 200000 }, (_, i) => f(i)).reduce((a, b) => a + b, 0)",
        )
        .expect("it runs");
    assert_eq!(answer, "300000");
    assert_eq!(engine.jit_counters().loop_entries, 0);
}

#[test]
fn a_constructor_that_never_returns_is_written_out_with_no_answer() {
    // An inlined constructor that only throws leaves no answer for its `new`. A body compiled again
    // after its calls threw, and a class built by its parent's constructor, compile too.
    let source = "function F0() {
             function f2() { throw 'toString'; }
             function f4(a5) {
               try { a5(a5); } catch (e) {}
               new f2();
               return F0;
             }
             try { new f4(f4); } catch (e) {}
           }
           new F0();
           new F0();
           'done'";
    // On a thread with the stack the engine's budget assumes, the recursion runs out of it.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let through = "class A { constructor() { throw 'x'; } }
                 class B extends A {}
                 function make() { try { new B(); } catch (e) {} return 1; }
                 let n = 0; for (let i = 0; i < 100000; i++) n += make();
                 n === 100000 ? 'done' : n";
            for program in [source, through] {
                for synchronous in [false, true] {
                    let mut engine = Engine::new();
                    engine.set_compiling_in_line(synchronous);
                    assert_eq!(
                        engine.eval_to_string(program).expect("it runs"),
                        "'done'",
                        "in line {synchronous}"
                    );
                }
            }
        })
        .expect("a thread")
        .join()
        .expect("the thread's checks");
}

#[test]
fn evalled_texts_are_compiled_once() {
    let source = concat!(include_str!("data/eval-cache.js"), "\nevalCacheResult");
    let expected = "123loader04,123loader04,123loader04,123loader04,123loader04,123loader04,123loader04,123loader04,123loader04,123loader04 | 1,2,3,4,5 | 2/no,undefined,object,2/no,undefined,object,2/no,undefined,object | 42,42,42 | SyntaxError,SyntaxError,SyntaxError | function named(x) { return x * 2; }";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn string_replace_from_compiled_code_answers_as_the_method_does() {
    let source = concat!(
        include_str!("data/replace-calls.js"),
        "\nreplaceCallsResult"
    );
    let expected = "abc|a_b  c|a..b..c|value=key|4://3|aXcabc|atwobtwo|own:axa:y|proto:a b";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn regexp_searches_take_the_one_frame_path() {
    let source = concat!(
        include_str!("data/regexp-protocol.js"),
        "\nregexpProtocolResult"
    );
    let expected = "a1,g,0,true,4,a2,,0,false,0,a3,g,0,true,4 | SyntaxError | SyntaxError | true | y | true | /(?:)/ | abc@0/3  @3/4 123@4/7  @7/8 de@8/10  @10/11 4@11/12 | 0 | 2:o: 3:o: 7:ou:u 10:o: 11:o: | 5 | 3 | on 2024-01 and | true | 2024-01|2024|01|| | 01 | 2024-01 | true | 2 | true | 4 | false";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn regexp_literals_are_made_in_place() {
    let source = concat!(
        include_str!("data/regexp-literals.js"),
        "\nregexpLiteralsResult"
    );
    let expected =
        "3000,6,a(b)?,g,true,[object RegExp],b,true,true,xxx,3,0,h*ll*,w*rld,1,extra,true:2 true:1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn oddball_arithmetic_converts_in_place() {
    let source = concat!(
        include_str!("data/oddball-arithmetic.js"),
        "\noddballArithmeticResult"
    );
    let expected = "8820120 | -3,0,0,0,0 / NaN,NaN,NaN,NaN,NaN / 0,0,NaN,NaN,1 / 3,0,-Infinity,NaN,1 / 1.5,2.5,2.5,0.5,2.5 / -2.5,0,0,0,0 / NaN,NaN,NaN,NaN,1 | 5,14,3.5,1,49 | 6,0,Infinity,NaN,1 | -15,16,0.0625,1,1 | TypeError | NaN,NaN,NaN,NaN,NaN | 5,31,NaN,NaN,0.5,5,0,7,7,12,123456789012345,1234567890123456,100000000000000000000,0,12,12,1000,-5 | 1500";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    for stress in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            expected,
            "interpreter, stress {stress}"
        );
    }
}

#[test]
fn in_with_a_variable_key_answers_from_the_table_as_the_operator_would() {
    let source = concat!(include_str!("data/in-keyed.js"), "\ninKeyedResult");
    let expected = "111101010010111011110 111101010010111011110  | 10,10,10,11,11,11,10,10,10,11,11,11, | 010101:100 | 3 32 key,key,key,1,1,TypeError | 111100 | 200 plain,plain,plain,tagged,plain,plain,";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn object_called_answers_an_object_as_itself_and_wraps_the_rest() {
    let source = concat!(include_str!("data/object-of.js"), "\nobjectOfResult");
    let expected = "object:true:true object:true:false function:true:false object:false:true object:false:true object:false:false:1 object:false:false:2.5 object:false:false:text object:false:false: object:false:false:true object:false:false:false object:false:false:symbol object:false:false:7 object:true:false object:true:false | true:true:0:true:false | 3:b:true:0,1,2 | 200 | false:object:0,true:object:0,";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn strings_of_digits_convert_in_place_where_the_site_met_them() {
    let source = concat!(
        include_str!("data/string-numbers.js"),
        "\nstringNumbersResult"
    );
    let expected = "1547 | 4,12,3,0,36,-4 / 9,36,4,0,1728,-9 / 6,27,3,0,729,-6 / -5,0,0,0,0,5 / 5,14,3.5,1,49,-5 / 999999998,999999999,999999999,0,999999999,-999999998 / 2,8,2,0,16,-2 | 000,111,000,001,111,001,|1111 | -0.5,1.5,3,true,true / 10,0,24,false,false / 10,0,24,false,false / 998,0,2000,false,false / -2,0,0,true,true / -7,-1,-10,true,true / 3,1,10,false,false / 14,0,32,false,false / NaN,NaN,NaN,false,false / 1234567888,0,2469135780,false,false / NaN,NaN,NaN,false,false / 10,0,24,false,false / 10,0,24,false,false / Infinity,NaN,Infinity,false,false / -1.5,0.5,1,true,true / 3,1,10,false,false / NaN,NaN,NaN,false,false | 3,18,2,0,216,-3:1:1 | TypeError | TypeError | 1 | 0";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn bitwise_operators_and_loose_equality_read_strings_beside_numbers_as_their_numbers() {
    let source = concat!(
        include_str!("data/string-number-sites.js"),
        "\nstringNumberSitesResult"
    );
    let expected = "2 1746340552,-14738152 1:102;9,1,8,36,4,9,11;true,true,false,true;true;false;1;16;5,5,4,20,2,5,7;true,false,true,false;false;true;2,2,3,8,1,2,3;false,false,true,false;false;true;1,1,0,4,0,1,3;true,false,true,false;false;true;0,0,1,0,0,0,3;false,false,true,false;false;true;0,0,1,0,0,0,3;false,false,true,false;false;true;3,3,2,12,1,3,3;true,false,true,false;true;false;8,0,9,32,4,8,11;true,false,true,false;false;true;TypeError;TypeError;false;true;TypeError;TypeError;true;false";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_collection_deletion_is_asked_of_the_table_as_the_built_in_would() {
    let source = concat!(include_str!("data/table-delete.js"), "\ntableDeleteResult");
    let expected = "true,false,true,false,true,false,5,0,6,0 | 56:0.4.8.12.16.20:56 | 295.296.297.298.299:6 | true:1.3 | 2.3.1 | TypeError | TypeError:1 | true:own:5";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_char_code_past_latin_one_is_made_without_leaving_once_the_site_met_one() {
    let source = concat!(
        include_str!("data/from-char-code-units.js"),
        "\nfromCharCodeUnitsResult"
    );
    let expected = "2 A|a| |ÿ|256:1|945:1|57344:1|55296:1|65535:1|65:1|65535:1|65:1|58368:1|0:1 true,true,true,α,Āx,☃a,true,true:2";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn index_of_and_includes_search_small_integers_in_place_as_the_built_ins_would() {
    let source = concat!(
        include_str!("data/array-includes.js"),
        "\narrayIncludesResult"
    );
    let expected = "1 -1:false 0:true -1:false -1:false 3:true 1:true 0:true 0:true 1:true 3:true 3:true 2:true 4:true 9:true -1:false -1:false -1:false 39:true -1:false -1:false -1:false -1:false -1:false -1:false -1:false -1:false -1:false -1:false 1:true 0:true 0:true 0:true -1:true -1:true 5:true 0:true 0:true -1:false 1:true 1:true 1:true -1:false 1:true true 2";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn has_own_property_answers_from_the_table_as_the_built_in_would() {
    let source = concat!(include_str!("data/has-own.js"), "\nhasOwnResult");
    let expected = "110000001100111100001E0E1100111100111100000011001111111111111100110011001100110011 110000001100111100001E0E1100111100111100000011001111111111111100110011001100110011 | 100,100,110,110,010,010,101,101, | 100,100,100,101,101,101, | 11,11,19,19,12,12, | 0101010101:100 | 30 3 key,key,key,1,1,1,1,key,TypeError | 111110 | 1010,0110,1110, | 01111000.01111000.01111000.01111011.01110000.01110000.01110000.01111000.01100100.,01111000.01111000.01111000.01111011.01110000.01110000.01110000.01111000.01100100.,01111000.01111000.01111000.01111011.01110000.01110000.01110000.01111000.01100100.,01111000.01111000.11111000.01111011.01110000.01110000.01110000.01111000.01100100.,01111000.01111000.01111000.01111011.01110000.01110000.01110000.01111000.01100100., | 11101110";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn untouched_regexp_calls_hold_by_their_dependencies() {
    let shared = "266 | 266 | 40 | 1596:mma3:gamma398:mm:mma3 | 58684:14 - 2 4 6 9 12 14 - 2 4 6 9 12 14 - 2 4 6 9 | 266/60 | 316";
    let tail = "266 | 1596:mma3:gamma398:mm:mma3";
    for (last, middle) in [
        ("grown", "798 | 1050 | 266"),
        ("replaced", "798/151 | 260/551"),
    ] {
        let source = format!(
            "{}\nregexpUntouched('{last}')",
            include_str!("data/regexp-untouched.js")
        );
        let expected = format!("{shared} | {middle} | {tail}");
        assert_eq!(run(&source), expected, "{last}");
        assert_eq!(
            run_under_stress(&source),
            expected,
            "{last}, collection stress"
        );
        for stress in [false, true] {
            let mut engine = Engine::new();
            engine.set_compiling(false);
            if stress {
                engine.stress_gc(1);
            }
            assert_eq!(
                engine
                    .eval_to_string(&source)
                    .unwrap()
                    .trim_matches(['"', '\'']),
                expected,
                "{last}, interpreter, stress {stress}"
            );
        }
    }
}

#[test]
fn astral_classes_match_as_pairs() {
    let source = concat!(include_str!("data/regexp-pairs.js"), "\nregexpPairsResult");
    let expected = "0:4/-/-/- -/-/-/- 1:4/-/-/- 2:4/-/-/- 1:6/-/-/- -/-/-/- -/-/-/- -/0:5/-/- -/-/-/- -/-/0/- -/-/-/- -/-/-/- -/-/-/0:4 0:4/-/-/2:4 | 0:4 - 0:6 3:3 2:2 - 3:3";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn replace_matches_kept_answer_alike() {
    let source = concat!(include_str!("data/replace-kept.js"), "\nreplaceKeptResult");
    let expected = "9711,2089076776,2374,11~5199~~~5202 | 9711,-645854464,2374,11~5199~~~5202 | 9711,1900043560,2374,11~5199~~~5202 | 9711,-1892362752,2374,11~5199~~~5202 | 7122,-907367885,2197,1639238107,F~5197~~F~5202 | 7122,2132104526,2197,-1288217184,F~5197~~F~5202 | 7122,982747603,2197,-2111050181,F~5197~~F~5202 | 9711 | 11~5199~~~5202 | 5204 | u~0~~~5202 | 9711 | 9711 | true | 9711 | true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn date_fields_read_as_integers() {
    let source = r#"function f(d) { return [d.getUTCHours() % 12, String(d.getUTCMinutes()), d.getUTCFullYear() + 1, d.getUTCDay() * 2, d.getTimezoneOffset() === d.getTimezoneOffset()].join(","); }
var out = [], d = new Date(Date.UTC(2007, 0, 1, 1, 11, 11));
for (var i = 0; i < 3000; i++) { var s = f(d); if (i % 1000 === 0) out.push(s); d.setTime(d.getTime() + 84266956); }
out.push(f(new Date(NaN)));
for (var i = 0; i < 3000; i++) { var s = f(i % 2 ? d : new Date(NaN)); if (i % 1000 === 1 || i % 1000 === 2) out.push(s); }
var dateIntResult = out.join(" | ");
dateIntResult"#;
    let expected = "1,11,2008,2,true | 8,40,2010,6,true | 4,9,2013,10,true | NaN,NaN,NaN,NaN,false | 11,38,2016,0,true | NaN,NaN,NaN,NaN,false | 11,38,2016,0,true | NaN,NaN,NaN,NaN,false | 11,38,2016,0,true | NaN,NaN,NaN,NaN,false";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn literal_methods_answer_alike() {
    let source = concat!(
        include_str!("data/literal-methods.js"),
        "\nliteralMethodsResult"
    );
    let expected = "0 0 derived+base 1 5 a greet am gen ag undefined object a,b,greet,a2,am,gen,ag,cd true 0 0 function 2 m,n function true 7 __proto__,x 0 3 x,y 1 true 1 | TypeError | 1000 2000 derived+base 2001 5 a greet am gen ag undefined object a,b,greet,a2,am,gen,ag,cd true 1000 1000 function 2 m,n function true 7 __proto__,x 1000 3 x,y 1001 true 1 | 2000 4000 derived+base 4001 5 a greet am gen ag undefined object a,b,greet,a2,am,gen,ag,cd true 2000 2000 function 2 m,n function true 7 __proto__,x 2000 3 x,y 2001 true 1 | 2999 5998 derived+base 5999 5 a greet am gen ag undefined object a,b,greet,a2,am,gen,ag,cd true 2999 2999 function 2 m,n function true 7 __proto__,x 2999 3 x,y 3000 true 1";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn greedy_class_runs_stop_where_the_engine_would() {
    let source = concat!(include_str!("data/regexp-runs.js"), "\nregexpRunsResult");
    let expected = "4860 928906349";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn compiled_code_searches_as_the_engine_would() {
    let source = concat!(include_str!("data/regexp-fast.js"), "\nregexpFastResult");
    let expected = "948675 abbbc|-|abbbc;abc|-|abc;.;.;.;.;abc|-|abc;.;.;.;.;.;.;abc|-|abc;.;.;.;.;.;.;.;.;ab|-|ab;.;.;.;ab|-|ab;.;.;.;.;.;.;.;abc|a|abc;.;.;.;.;🂡🂡|-|🂡🂡;.;.;.;.;.;.;🂡|-|🂡🂡;.;.;|-|;|-|;|-|;.;|-|;|-|;|-|;x|-|x;b|-|b;z|-|z;.;�|-|�;b|-|b;q|-|q;.;.;.;.;.;ef@gh|ef|ef@gh;.;.;.;.;.;.;ab@cd|ab|ab@cd;.;.;.;.;.;.;cd |-|cd ;.;.;.;.;.;.;.;c|-|c;b|-|x;.;.;.;🂡|-|b;c|-|h;q|-|c; 900 200 2,2,2 0,2,1,2";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn compiled_code_skips_a_long_subject_itself_and_answers_as_the_engine_would() {
    // Subjects past the code's short span, one and two bytes a unit, whose first units are found by
    // vector and whose second units refuse most of them before an attempt.
    let source = concat!(include_str!("data/regexp-long.js"), "\nregexpLongResult");
    let expected = "7837900 324:hfucce = 1:1;.;324:HFUCCE=x:x;.;.;.;.;.;.;24:=:-;24:=:-;24:=:-;70:=:-;0:=:-;.;80:=:-;.;.;24:=:-;24:=:-;24:=:-;70:=:-;.;.;80:=:-;.;.;324:hfuc:-;.;.;.;.;.;.;.;.;337:ai:-;.;.;.;.;.;.;120:ax:-;.;337:ai:-;.;.;.;.;.;.;120:ax:-;.;.;.;.;.;.;.;.;.;12:##OE##:-;6:hfu:h;6:hfu:h;6:hfu:h;.;.;.;.;.;.;6:hf:-;6:hf:-;6:hf:-;.;.;.;.;.;.;.;.;330:=x:-;.;0:=x:-;.;.;.;.;";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

#[test]
fn a_replace_refused_before_any_search_lets_compiled_code_search_both_widths() {
    // Short subjects where no match can begin, refused before a search, then subjects of both
    // widths that match, one only by a branch a one-byte subject cannot take.
    let source = r"
        function strip(s) { return s.replace(/[<>]|\u2014/g, ''); }
        let quiet = 0;
        for (let i = 0; i < 20000; i++) quiet += strip('abc' + (i & 7)).length;
        const seen = [];
        for (let i = 0; i < 2000; i++) {
            seen[0] = strip('a<b>c');
            seen[1] = strip('x\u2014y<z');
            seen[2] = strip('q\u00e9r');
        }
        quiet + ' ' + seen.join('|')
    ";
    let expected = "'80000 abc|xyz|q\u{e9}r'";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), expected);
    }
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine.eval_to_string(source).unwrap(),
        expected,
        "interpreter"
    );
}

#[test]
fn compiled_at_reads_a_run_in_place_and_leaves_the_rest_to_the_method() {
    // A site warmed on dense runs of small integers, then holes with and without an element on
    // the prototype, doubles' bits, accessors, proxies, array-likes and indices of every kind.
    let source = include_str!("data/array-at.js");
    let row = "undefined,10,40,10,40,undefined,20,20,10,10,undefined,undefined,30,undefined,undefined,\
               undefined,HOLE,HOLE,3,3.5,two,undefined,undefined,undefined,undefined,2,got,8,6,3,b,\
               undefined,HOLE,HOLE,HOLE,3.5,1.5";
    let expected = format!(
        "12500 {};{};{};threw index",
        row.replace("HOLE", "undefined"),
        row.replace("HOLE", "p"),
        row.replace("HOLE", "undefined")
    );
    let (interpreted, compiled, entered) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
    assert_eq!(compiled.trim_matches(['"', '\'']), expected, "compiled");
    assert!(entered > 0, "the site ran compiled");
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn compiled_digit_strings_read_in_place_answer_as_the_conversions_would() {
    // `+s`, `parseInt(s, 10)`, `parseInt(s)` and `Number(s)` warmed on short digit strings, then
    // whitespace, signs, points, exponents, long and wide strings, ropes, oddballs and objects.
    let source = include_str!("data/digit-strings.js");
    let expected = "1553223280 0/NaN/NaN/NaN/0 12/12/12/18/12 12/12/12/18/12 7/7/7/7/7 \
         123456789/123456789/123456789/4886718345/123456789 \
         1234567890/1234567890/1234567890/78187493520/1234567890 \
         99999999999/99999999999/99999999999/10555311626649/99999999999 NaN/12/12/18/NaN \
         -1/-1/-1/-1/-1 1/1/1/1/1 16/0/16/16/16 1000/1/1/483/1000 1.5/1/1/1/1.5 \
         NaN/NaN/NaN/NaN/NaN 12/12/12/18/12 123/123/123/291/123 NaN/NaN/NaN/161/NaN \
         1234/1234/1234/4660/1234 NaN/NaN/NaN/NaN/NaN Infinity/NaN/NaN/NaN/Infinity \
         42/42/42/66/42 0/0/0/0/0 0/0/0/0/0 NaN/NaN/NaN/NaN/NaN 0/NaN/NaN/NaN/0 1/NaN/NaN/NaN/1 \
         0/NaN/NaN/250/0 5/5/5/5/5 -0/0/0/0/-0 1.5/1/1/1/1.5 \
         2147483648/2147483648/2147483648/142929835592/2147483648 7/NaN/NaN/NaN/7 8/8/8/8/8 \
         0/NaN/NaN/NaN/0 9/9/9/9/9 NaN NaN NaN 1 0 1 0 0 7 7 TypeError TypeError 1 -Infinity NaN \
         TypeError";
    let (interpreted, compiled, entered) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
    assert_eq!(compiled.trim_matches(['"', '\'']), expected, "compiled");
    assert!(entered > 0, "the sites ran compiled");
    assert_eq!(run_while_deoptimizing(source), expected);
}

/// A program run with and without compiled code, both answers, and the compiled entries.
fn both_ways(source: &str) -> (String, String, u64) {
    let mut engine = Engine::new();
    engine.set_compiling(false);
    let interpreted = match engine.eval_to_string(source) {
        Ok(text) => text,
        Err(error) => format!("!! {error}"),
    };
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let compiled = match engine.eval_to_string(source) {
        Ok(text) => text,
        Err(error) => format!("!! {error}"),
    };
    (interpreted, compiled, engine.jit_counters().entered)
}

#[test]
fn an_update_of_an_inherited_property_reads_what_is_inherited_for_every_object() {
    let source = "
function P() {}
P.prototype.n = 0;
function Q() {}
Q.prototype = Object.create(P.prototype);
class C {}
C.prototype.n = 5;
class Base {}
Base.prototype.n = 10;
class Derived extends Base { up() { return super.n++; } add() { return (super.n += 2); } }
const makers = { P: () => new P(), Q: () => new Q(), C: () => new C(), Derived: () => new Derived() };
const FORMS = '({ post: (o) => o.n++, pre: (o) => ++o.n, add: (o) => (o.n += 1), sub: (o) => (o.n -= 1), dropped: (o) => { o.n++; return o.n; } })';
const sites = {};
for (const kind in makers) sites[kind] = eval(FORMS);
sites.Derived.superPost = (o) => o.up();
sites.Derived.superAdd = (o) => o.add();
const seen = [];
for (let turn = 0; turn < 30; turn++) {
  for (const kind in makers) {
    for (const form in sites[kind]) {
      const row = [];
      for (let i = 0; i < 5; i++) {
        const o = makers[kind]();
        row.push(sites[kind][form](o) + '/' + o.n);
      }
      if (turn === 0 || turn === 29) seen.push(turn + ' ' + kind + ' ' + form + ' ' + row.join(' '));
    }
  }
}
seen.join(' | ')";
    let rows = [
        ("P post", "0/1"),
        ("P pre", "1/1"),
        ("P add", "1/1"),
        ("P sub", "-1/-1"),
        ("P dropped", "1/1"),
        ("Q post", "0/1"),
        ("Q pre", "1/1"),
        ("Q add", "1/1"),
        ("Q sub", "-1/-1"),
        ("Q dropped", "1/1"),
        ("C post", "5/6"),
        ("C pre", "6/6"),
        ("C add", "6/6"),
        ("C sub", "4/4"),
        ("C dropped", "6/6"),
        ("Derived post", "10/11"),
        ("Derived pre", "11/11"),
        ("Derived add", "11/11"),
        ("Derived sub", "9/9"),
        ("Derived dropped", "11/11"),
        ("Derived superPost", "10/11"),
        ("Derived superAdd", "12/12"),
    ];
    let expected: Vec<String> = [0, 29]
        .iter()
        .flat_map(|turn| {
            rows.iter()
                .map(move |(site, answer)| format!("{turn} {site} {}", [*answer; 5].join(" ")))
        })
        .collect();
    let (interpreted, compiled, entered) = both_ways(source);
    assert_eq!(
        interpreted.trim_matches(['"', '\'']),
        expected.join(" | "),
        "interpreted"
    );
    assert_eq!(
        compiled.trim_matches(['"', '\'']),
        expected.join(" | "),
        "compiled"
    );
    assert!(entered > 0, "nothing was compiled");
}

#[test]
fn an_error_made_in_compiled_code_carries_the_frames_of_the_compiled_functions() {
    let source = "
function inner(x) { return new Error('e' + x).stack; }
function outer(x) { return inner(x + 1); }
class Counter {
  constructor() { this.n = 0; }
  log(x) { return new Error('k' + x).stack; }
  run(x) { return this.log(x + 1); }
}
function Made() { this.s = outer(2); }
function build() { return new Made().s; }
var counter = new Counter(), last;
for (var i = 0; i < 40; i++) last = outer(i) + '\\n--\\n' + counter.run(i) + '\\n--\\n' + build();
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0, "nothing was compiled");
    for name in [
        "at inner",
        "at outer",
        "at Counter.log",
        "at Counter.run",
        "at new Made",
        "at build",
    ] {
        assert!(
            interpreted.contains(name),
            "the interpreter's trace has {name}:\n{interpreted}"
        );
    }
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_constructor_the_engine_entered_for_compiled_code_is_new_in_a_trace() {
    let source = "
function inner() { return new Error('x').stack; }
function Made() { this.s = inner(); }
function build() { return new Made().s; }
var last; for (var i = 0; i < 3; i++) last = build();
last.split('\\n').slice(1, 4).map(s => s.trim().split(' (')[0]).join(' | ')";
    for stress in [1, 2, 3, 7] {
        let mut engine = Engine::new();
        engine.stress_jit(stress);
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("it runs")
                .trim_matches(['"', '\'']),
            "at inner | at new Made | at build",
            "stress {stress}"
        );
    }
}

#[test]
fn a_built_in_between_compiled_frames_is_a_frame() {
    let source = "
function make(x) { return new Error('m' + x).stack; }
function viaMap(a) { return a.map(x => make(x))[0]; }
function viaEach(a) { var s; a.forEach(x => { s = viaMap([x]); }); return s; }
var last;
for (var i = 0; i < 40; i++) last = viaEach([i]);
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert!(
        interpreted.contains("at Array.map (<anonymous>)")
            && interpreted.contains("at Array.forEach (<anonymous>)"),
        "{interpreted}"
    );
    assert_eq!(compiled, interpreted);
}

#[test]
fn capture_stack_trace_from_compiled_code_leaves_out_the_frames_it_is_asked_to() {
    let source = "
function capture(x, below) { var t = {}; Error.captureStackTrace(t, below); return t.stack; }
function helper(x) { return capture(x, helper); }
function whole(x) { return capture(x, undefined); }
function outer(x) { return helper(x) + '\\n--\\n' + whole(x); }
var last;
for (var i = 0; i < 40; i++) last = outer(i);
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert!(
        interpreted.contains("at whole") && interpreted.contains("at capture"),
        "{interpreted}"
    );
    assert_eq!(compiled, interpreted);
}

#[test]
fn capture_stack_trace_past_a_function_deep_in_compiled_code_shows_what_the_interpreter_does() {
    let source = "
function capture(below) { var t = {}; Error.captureStackTrace(t, below); return t.stack; }
function helper() { return capture(helper); }
function deep(n) { return n === 0 ? helper() : deep(n - 1); }
var last;
for (var i = 0; i < 40; i++) last = deep(25);
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert_eq!(interpreted.matches("at deep").count(), 10, "{interpreted}");
    assert!(!interpreted.contains("at helper"), "{interpreted}");
    assert_eq!(compiled, interpreted);
}

#[test]
fn call_sites_of_compiled_frames_answer_as_the_interpreters_do() {
    let source = "
function sites() {
  var old = Error.prepareStackTrace;
  Error.prepareStackTrace = (e, calls) => calls.map(c => [c.getFunctionName(), c.getTypeName(), c.getMethodName(), c.getLineNumber(), c.getColumnNumber(), c.isConstructor(), c.isToplevel(), c.isNative()].join(',')).join(';');
  var s = new Error('x').stack;
  Error.prepareStackTrace = old;
  return s;
}
class Holder { read(x) { return sites() + '|' + x; } call(x) { return this.read(x); } }
function Plain() { this.v = holder.call(1); }
var holder = new Holder(), last;
for (var i = 0; i < 40; i++) last = holder.call(i) + '#' + new Plain().v;
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert!(interpreted.contains("read,Holder"), "{interpreted}");
    assert_eq!(compiled, interpreted);
}

#[test]
fn constructors_written_out_in_place_are_named_and_placed_as_the_interpreters_frames_are() {
    let source = "
function sites() {
  var old = Error.prepareStackTrace;
  Error.prepareStackTrace = (e, calls) => calls.slice(1, 3).map(c => [c.getFunctionName(), c.getTypeName(), c.getMethodName(), c.isConstructor(), c.isToplevel()].join(',')).join(';');
  var s = new Error('x').stack;
  Error.prepareStackTrace = old;
  return s;
}
function text() { return new Error('x').stack.split('\\n').slice(2, 4).map(line => line.trim().split(' (')[0]).join(';'); }
function Plain() { this.v = sites(); }
var ns = { Ctor: function Ctor() { this.v = sites(); } };
class Base { constructor() { this.v = sites(); this.t = text(); } }
class Derived extends Base { constructor() { var early = sites(); super(); this.early = early; } }
function strictCtor() { 'use strict'; this.v = sites(); }
function run() {
  var d = new Derived();
  return [new Plain().v, new ns.Ctor().v, new Base().v, d.early, d.v, d.t, new strictCtor().v].join(' | ');
}
var last;
for (var i = 0; i < 200; i++) last = run();
last";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    let expected = "'Plain,,,true,false;run,,run,false,true | Ctor,,,true,false;run,,run,false,true | Base,,,true,false;run,,run,false,true \
        | Derived,,,true,true;run,,run,false,true | Base,,,true,false;Derived,,,true,true | at new Base;at new Derived \
        | strictCtor,,,true,false;run,,run,false,true'";
    assert_eq!(interpreted, expected);
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_message_from_compiled_code_names_the_expression_that_failed() {
    let source = "
function absent(o) { return o.f(); }
function empty() { var e = ''; return e(); }
function template(a) { if (a == 5) { return ````; } else { return 17; } }
function read(o) { return o.x.y; }
var out = '';
for (var i = 0; i < 40; i++) {
  out = '';
  for (var f of [() => absent({}), empty, () => template(5), () => read({})]) {
    try { f(); } catch (e) { out += e.message + ' | ' + e.stack.split('\\n')[1] + '\\n'; }
  }
}
out";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    for message in [
        "o.f is not a function",
        "e is not a function",
        "\"\" is not a function",
        "Cannot read properties of undefined (reading",
    ] {
        assert!(interpreted.contains(message), "{message} in {interpreted}");
    }
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_compiled_push_answers_the_new_length_after_pushing_a_fresh_object() {
    let source = "
function fresh() { var a = [1, 2, 3]; return a.push({}); }
function nested() { var a = [1, 2, 3]; return a.push([]) + ':' + a.push({}, {}); }
function into(a) { return a.push({}); }
var old = [1, 2, 3, 4], out = '';
for (var i = 0; i < 60; i++) out = fresh() + ',' + nested() + ',' + into(old);
out";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert_eq!(interpreted, "'4,4:6,64'");
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_derived_array_fills_its_holes_in_place_until_its_prototype_has_an_element() {
    let source = "
class Matrix extends Array {
  constructor(rows, columns) {
    super(rows);
    for (var i = 0; i < rows; i++) this[i] = new Array(columns);
  }
}
var out = '';
for (var i = 0; i < 400; i++) { var m = new Matrix(3, 2); if (m.length !== 3 || m[2].length !== 2) throw Error('rows'); }
var seen = 0;
Object.defineProperty(Matrix.prototype, 1, { set(v) { seen++; }, get() { return 'proto'; }, configurable: true });
for (var i = 0; i < 400; i++) { var m = new Matrix(3, 2); out = seen + ':' + m[0].length + ':' + m[1] + ':' + m[2].length; }
out";
    let (interpreted, compiled, entered) = both_ways(source);
    assert!(entered > 0);
    assert_eq!(interpreted, "'400:2:proto:2'");
    assert_eq!(compiled, interpreted);
}

#[test]
fn an_error_in_one_function_of_a_large_program_reads_that_function_and_says_what_it_said() {
    use std::fmt::Write;
    // The errors' time is the engine's, but where every few allocations' collection is marked
    // again from the roots, the walks over 40 000 functions are the verifier's.
    let verified =
        collections_stressed() && std::env::var_os("ROCKJUMPER_GC_VERIFY_HEAP").is_some();
    let mut source = format!(
        "var bound = {};\n",
        if verified { "Infinity" } else { "3000" }
    );
    for at in 0..40_000 {
        writeln!(
            source,
            "function filler{at}(a, b) {{ return a + b * {at}; }}"
        )
        .unwrap();
    }
    source.push_str(
        "
var o = {};
class K {
  static s() { return o.stat(); }
  m() { return o.meth(); }
  get g() { return o.getter(); }
  set g(v) { o.setter(v); }
  constructor() { this.made = () => o.arrow(); }
}
var kinds = {
  plain: function () { return o.plain(1, 2); },
  strict: function () { 'use strict'; return o.strict(); },
  shorthand: { f() { return o.short(); } }.f,
  asynchronous: async function () { await 1; return o.later(); },
  generator: function* () { yield 1; return o.gen(); },
  names: function () { var await = o, yield_ = 1; return await.named(yield_); },
  iterating: function () { for (var x of o.items) x; },
  spreading: function () { return [...o.spread]; },
};
var out = [];
function note(f) { try { f(); } catch (e) { out.push(e.message); } }
var k = new K();
note(K.s); note(() => k.m()); note(() => k.g); note(() => { k.g = 1; }); note(k.made);
for (var name of ['plain', 'strict', 'shorthand', 'names', 'iterating', 'spreading']) note(kinds[name]);
note(() => [...kinds.generator()]);
var pending = kinds.asynchronous().catch(e => out.push(e.message));
var started = Date.now();
var repeated = 0;
for (var i = 0; i < 1000; i++) { try { kinds.plain(); } catch (e) { repeated++; } }
if (repeated !== 1000) throw Error('repeated ' + repeated);
if (Date.now() - started > bound) throw Error('1000 errors took ' + (Date.now() - started) + ' ms');
pending.then(() => out.join('|'))
",
    );
    let mut engine = Engine::new();
    let answer = engine.eval_to_string(&source).expect("the program runs");
    drop(answer);
    let text = engine
        .eval_to_string("out.join('|')")
        .expect("the messages");
    assert_eq!(
        text.trim_matches(['"', '\'']),
        "o.stat is not a function|o.meth is not a function|o.getter is not a function|o.setter is not a function|\
         o.arrow is not a function|o.plain is not a function|o.strict is not a function|o.short is not a function|\
         await.named is not a function|o.items is not iterable|o.spread is not iterable|o.gen is not a function|\
         o.later is not a function"
    );
}

#[test]
fn the_records_of_a_watched_namespace_keep_the_layout_they_share() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine.host_function("sameShape", 2, |engine, _, args| {
        Ok(rockjumper::Value::from(
            engine.have_same_shape(args[0], args[1]),
        ))
    });
    let answer = engine
        .eval_to_string(
            "var table = { A: { name: 'a', x: 1 }, B: { name: 'b', x: 2 }, C: { name: 'c', x: 3 } };
             var config = { colors: { red: 1 }, sizes: { big: 2 } };
             function sum(t) { var s = 0; for (var k in t) s += t[k].x; return s; }
             function red() { return config.colors.red; }
             var early = [sum(table), sum(table), red(), red()];
             table.D = { name: 'd', x: 4 };
             function later(t) { return t.D.x; }
             early.push(later(table), later(table), sum(table));
             [early.join(','), sameShape(table.A, table.B), sameShape(table.A, table.C), sameShape(table.A, table.D),
              sameShape(table.A, { name: 'z', x: 0 }), sameShape(config.colors, { red: 9 })].join('|')",
        )
        .expect("it ran");
    assert!(
        engine.jit_counters().compiled >= 3,
        "sum, red and later were compiled: {:?}",
        engine.jit_counters()
    );
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "6,6,1,1,4,4,10|true|true|true|true|false"
    );
}

#[test]
fn dictionaries_share_their_layouts_up_to_the_bound_and_never_past_it() {
    for stress in [None, Some(1)] {
        let mut engine = Engine::new();
        if let Some(calls) = stress {
            engine.stress_jit(calls);
        }
        engine.host_function("sameShape", 2, |engine, _, args| {
            Ok(rockjumper::Value::from(
                engine.have_same_shape(args[0], args[1]),
            ))
        });
        engine.host_function("shared", 1, |engine, _, args| {
            Ok(rockjumper::Value::from(engine.has_shared_layout(args[0])))
        });
        let answer = engine
            .eval_to_string(
                "function build(n) { var d = {}; for (var j = n - 1; j >= 0; j--) d['w' + j.toString(36)] = j; return d; }
                 function sum(d, n) { var s = 0; for (var j = 0; j < n; j++) s += d['w' + j.toString(36)]; return s; }
                 var out = [];
                 for (var n of [2000, 5000]) {
                     var a = build(n), b = build(n), c = build(n);
                     out.push([shared(a), sameShape(a, b), sameShape(b, c), sum(a, n) === n * (n - 1) / 2, sum(c, n) === sum(a, n)].join(','));
                 }
                 out.join('|')",
            )
            .expect("it ran");
        let answer = answer.trim_matches(['"', '\'']);
        // Stressed collections between the three builds free the layouts the later ones would
        // share, so only the sums are asked there.
        if collections_stressed() {
            let sums: Vec<&str> = answer
                .split('|')
                .flat_map(|group| group.split(',').skip(3))
                .collect();
            assert_eq!(sums, ["true"; 4], "stress {stress:?}, {answer}");
            continue;
        }
        assert_eq!(
            answer, "true,true,true,true,true|false,false,false,true,true",
            "stress {stress:?}"
        );
    }
}

/// Makes `count` salted functions of `statements` steps, calling each `calls` times.
///
/// Answers what the answers sum to, as [`made_functions_sum`] says too.
fn make_functions(count: u32, statements: u32, salt: u32, calls: u32) -> String {
    format!(
        r"
        var made = [];
        for (let i = 0; i < {count}; i++) {{
            let body = 'let a = x;';
            for (let k = 0; k < {statements}; k++) body += 'a = (a * ' + (k + 3) + ' + ' + (i + {salt}) + ') % 1000003;';
            made.push(new Function('x', body + 'return a;'));
        }}
        var sum = 0;
        for (let call = 0; call < {calls}; call++) for (const f of made) sum = (sum + f(call)) % 1000003;
        sum
        "
    )
}

/// What [`make_functions`]' program answers, worked out here.
fn made_functions_sum(count: u32, statements: u32, salt: u32, calls: u32) -> u64 {
    let mut sum = 0;
    for call in 0..u64::from(calls) {
        for i in 0..u64::from(count) {
            let mut a = call;
            for k in 0..u64::from(statements) {
                a = (a * (k + 3) + i + u64::from(salt)) % 1_000_003;
            }
            sum = (sum + a) % 1_000_003;
        }
    }
    sum
}

/// A chunk of the code's memory, what the arena maps at a time.
const CHUNK: usize = 4 << 20;

#[test]
fn the_code_of_dropped_functions_goes_back_to_one_chunk() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let got = engine
        .eval_to_string(&make_functions(1000, 100, 0, 2))
        .expect("it runs");
    assert_eq!(got.trim(), made_functions_sum(1000, 100, 0, 2).to_string());
    let compiled = engine.jit_counters().compiled;
    let made = engine.code_memory().javascript;
    assert!(compiled >= 1000, "{compiled}");
    assert!(made.mapped >= 3 * CHUNK, "three chunks at least: {made:?}");
    engine.eval("made = null").expect("dropped");
    engine.collect_major();
    let gone = engine.code_memory().javascript;
    assert!(gone.mapped <= CHUNK, "one chunk left: {gone:?}");
    assert!(gone.used < 64 << 10, "{gone:?}");
    // And the room is taken again, no more chunks than the first thousand took.
    let got = engine
        .eval_to_string(&make_functions(1000, 100, 7, 2))
        .expect("it runs");
    assert_eq!(got.trim(), made_functions_sum(1000, 100, 7, 2).to_string());
    assert!(engine.jit_counters().compiled >= compiled + 1000);
    let again = engine.code_memory().javascript;
    assert!(again.mapped <= made.mapped, "{again:?} against {made:?}");
}

/// The program [`discarded_code_gives_the_same_answers`] runs, and its answers.
const VARIED: &str = r"
    var K = 7;
    function plain(n) { let s = 0; for (let i = 0; i < n; i++) s = (s + i * K) % 1000003; return s; }
    async function never(n) { return plain(n) + 1; }
    function* counting(n) { for (let i = 0; i < n; i++) yield i * K; }
    class Point { constructor(x, y) { this.x = x; this.y = y; } norm() { return this.x * this.x + this.y * this.y; } }
    var settled = 0;
    function work() {
        let generated = 0;
        for (const v of counting(100)) generated += v;
        let norms = 0;
        for (let i = 0; i < 100; i++) norms += new Point(i, i + 1).norm();
        never(10).then(v => { settled += v; });
        return plain(1000) + ':' + generated + ':' + norms;
    }
";

/// What `work()` answers with `K` at `k`.
fn varied_answer(k: u64) -> String {
    let plain = (0..1000_u64).fold(0, |s, i| (s + i * k) % 1_000_003);
    let generated: u64 = (0..100_u64).map(|i| i * k).sum();
    let norms: u64 = (0..100_u64).map(|i| i * i + (i + 1) * (i + 1)).sum();
    format!("'{plain}:{generated}:{norms}'")
}

#[test]
fn discarded_code_gives_the_same_answers() {
    let mut engine = Engine::new();
    engine.stress_jit(3);
    engine.eval(VARIED).expect("the program");
    for _ in 0..5 {
        assert_eq!(
            engine.eval_to_string("work()").expect("it runs"),
            varied_answer(7)
        );
    }
    let before = engine.jit_counters().compiled;
    assert!(before > 0 && engine.code_memory().javascript.used > 0);
    let freed = engine.discard_code();
    assert!(freed > 0, "nothing given back");
    assert_eq!(
        engine.code_memory().javascript.used,
        0,
        "every body's code went"
    );
    for _ in 0..5 {
        assert_eq!(
            engine.eval_to_string("work()").expect("it runs"),
            varied_answer(7)
        );
    }
    assert!(
        engine.jit_counters().compiled > before && engine.code_memory().javascript.used > 0,
        "compiled again"
    );
    // Thrown away again, and the constant written, the old bodies' sites are not patched over what
    // was placed where they were.
    engine.discard_code();
    engine.eval("K = 8").expect("written");
    for _ in 0..5 {
        assert_eq!(
            engine.eval_to_string("work()").expect("it runs"),
            varied_answer(8)
        );
    }
    let settled = engine.eval_to_string("settled").expect("it runs");
    let one = (0..10_u64).fold(0, |s, i| (s + i * 7) % 1_000_003) + 1;
    let eight = (0..10_u64).fold(0, |s, i| (s + i * 8) % 1_000_003) + 1;
    assert_eq!(
        settled.trim(),
        (10 * one + 5 * eight).to_string(),
        "every promise settled with its answer"
    );
}

#[test]
fn a_body_running_when_code_is_discarded_keeps_its_code_until_it_returns() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine.host_function("discard", 0, |engine, _, _| {
        engine.discard_code();
        Ok(rockjumper::Value::UNDEFINED)
    });
    let source = r"
        function hot(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                s = (s + i * 3) % 1000003;
                if (i === 5000) discard();
            }
            return s;
        }
        let total = 0;
        for (let round = 0; round < 20; round++) total += hot(10000);
        total
    ";
    let one = (0..10_000_u64).fold(0, |s, i| (s + i * 3) % 1_000_003);
    assert_eq!(
        engine.eval_to_string(source).expect("it runs").trim(),
        (20 * one).to_string()
    );
    let compiled = engine.jit_counters().compiled;
    assert!(
        compiled >= 20,
        "compiled again after every discard: {compiled}"
    );
    engine.collect_major();
    assert_eq!(
        engine.eval_to_string("hot(10000)").expect("it runs").trim(),
        one.to_string()
    );
}

#[test]
fn discarding_again_and_again_does_not_wear_a_body_out() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine
        .eval("function f(x) { return x * 2 + 1; }")
        .expect("the function");
    for _ in 0..40 {
        assert_eq!(
            engine
                .eval_to_string("f(1) + f(2) + f(3)")
                .expect("it runs")
                .trim(),
            "15"
        );
        engine.discard_code();
    }
    let before = engine.jit_counters().compiled;
    assert_eq!(
        engine
            .eval_to_string("f(1) + f(2) + f(3)")
            .expect("it runs")
            .trim(),
        "15"
    );
    let after = engine.jit_counters();
    assert!(after.compiled > before, "compiled again: {after:?}");
    assert_eq!(after.refused, 0, "{after:?}");
}

#[test]
fn the_code_of_patterns_nothing_names_goes_back() {
    let mut engine = Engine::new();
    let source = |salt: u32| {
        format!(
            r"
            var found = 0;
            var kept = [];
            for (let i = 0; i < 3000; i++) {{
                const pattern = new RegExp('x' + i + '-{salt}(ab|cd|ef)+[0-9]{{2,4}}(?:gh|ij)*k', 'g');
                if (pattern.test('..x' + i + '-{salt}abcd123ghk')) found++;
                pattern.lastIndex = 0;
                if (pattern.test('x' + i + '-{salt}ef99k')) found++;
                kept.push(pattern);
            }}
            found
            "
        )
    };
    assert_eq!(
        engine.eval_to_string(&source(0)).expect("it runs").trim(),
        "6000"
    );
    let made = engine.code_memory().regexp;
    // Both machines compile them (x86-64). Another runs them in the matcher.
    if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        assert_eq!(made, rockjumper::host::CodeSpace::default());
        return;
    }
    assert!(made.used > 1 << 20, "compiled: {made:?}");
    engine.eval("kept.length = 0").expect("dropped");
    engine.collect_major();
    engine.collect_major();
    let gone = engine.code_memory().regexp;
    assert!(gone.used < made.used / 20, "{gone:?} against {made:?}");
    assert_eq!(
        engine.eval_to_string(&source(1)).expect("it runs").trim(),
        "6000"
    );
    let again = engine.code_memory().regexp;
    assert!(again.mapped <= made.mapped, "{again:?} against {made:?}");
}

#[test]
fn a_named_callee_at_a_site_that_never_ran_leaves_and_comes_back_written_out() {
    let source = concat!(include_str!("data/never-called.js"), "\nneverCalledResult");
    let want = "2019:0,2344:0,2047:0,1983:0,2340:515738,2075:728320,2043:22546,2340:665748,2075:306637,2043:315326,2339:113553,2011:753037";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn a_fixed_callee_after_a_loop_is_written_out_and_reads_its_own_scope() {
    let source = concat!(include_str!("data/fixed-callee.js"), "\nfixedCalleeResult");
    let want =
        "14999.5,15003.25,15006.25,15010.25,14999.125:74,15002.875:79,15005.875:81.5,15009.875:85";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn literals_filled_where_they_are_made_answer_as_the_appends_did() {
    let source = concat!(include_str!("data/literal-fill.js"), "\nliteralFillResult");
    let want = "36000,22524000,s2999truenull,NaN,3,x23,1--1,02";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
    assert_eq!(run_in_fast_tier(source), want);
}

#[test]
fn typeof_bet_on_one_kind_leaves_for_another() {
    let source = concat!(include_str!("data/typeof-bets.js"), "\ntypeofBetsResult");
    let want = "430,number,string,object,function,number,number,object,bigint,string,boolean,function,object,true,false,true,true,false,true,false";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
    assert_eq!(run_in_fast_tier(source), want);
}

#[test]
fn a_call_split_on_the_layout_checks_where_an_argument_can_reshape() {
    let source = concat!(include_str!("data/split-by-layout.js"), "\nsplitResult");
    let want = "46768500:1000";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn a_call_split_on_the_layout_answers_the_same_with_its_commonest_arm_first() {
    let source = r"
        class Often { constructor(n) { this.n = n; } step() { return this.n + 1; } }
        class Seldom { constructor(n) { this.n = n; this.extra = 0; } step() { return this.n * 2; } }
        class Last { constructor(n) { this.n = n; this.a = 0; this.b = 0; } step() { return -this.n; } }
        function run(list) { var sum = 0; for (var i = 0; i < list.length; i++) sum += list[i].step(); return sum; }
        var list = [];
        for (var i = 0; i < 300; i++) list.push(i % 100 === 99 ? new Seldom(i) : new Often(i));
        list.push(new Last(7));
        var total = 0;
        for (var round = 0; round < 400; round++) total += run(list);
        total
    ";
    let want = "18294800";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn integer_ranges_wrap_only_what_cannot_overflow() {
    let source = concat!(include_str!("data/ranges.js"), "\nrangesResult");
    let want = "402653180,2147483646,2147483646,300000000,1073725440,4294966647,-1,-Infinity,402653184,-2147483647,-2147483647,-600000000,0,-648,439091199,0.000023262846907204504,146604936,123456790,123456790,300000000,3440653035,2270939789,-782231729,-0.000006180775316455696,706208683,-987654322,-987654322,-900000000,0,1159828679,2147483628:2147483647,-2147483638:-2147483643,6:-2147483646,713826,12:279,-60282,-Infinity,0,-1,-1,0,0,2147483000,1,Infinity,1,0,0,300000000,0,2147483001,16383,Infinity,805306364,0,0,-300000000,65535,2147482999,-1,-0.00392156862745098,19452,16382,16382,900000000,1073659905,2147499383,0,Infinity,19456,16383,16383,1200000000,268419072,2147499384,1,Infinity,805286912,-16383,-16383,-1200000000,805306368,2147466616,-1,-0.00392156862745098,402653180,2147483646,2147483646,300000000,3221176320,4294966647,131071,Infinity,402653184,-2147483647,-2147483647,-600000000,0,-648,-439087851,-0.000023251488095238094,146604936,123456788,123456788,300000000,0,2270939789,44974847,0.00010818998160770312,706208683,-987654320,-987654320,-900000000,2033626235,1159828679,2147483628:2147483647,-2147483638:-2147483643,6:-2147483646,713827,13:288";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn a_product_read_as_a_word_wraps_where_its_double_is_exact() {
    let source = concat!(
        include_str!("data/word-products.js"),
        "\nwordProductsResult"
    );
    let want = "0,Infinity,-2113535,0,1,Infinity,0,Infinity,7,-0.3333333333333333,4210686,250000,4,0.2,1,1,65529,0.3333333333333333,2141192195,-250000,-2,-0.2,-1,-1,49145,-0.000020346293922562004,2143256578,-199217296,49150,0.000012207776353537203,383,0.0026109660574412533,16384,0.000020345052083333332,-1689996565,198967296,-49151,-0.00001220703125,-384,-0.0026041666666666665,65529,-4.656612879582606e-10,612264115,-250000,6442450942,9.313225750491594e-11,647,0.0015455950540958269,0,-4.656612873077393e-10,-2097151000,0,-6442450943,-9.313225746154786e-11,-648,-0.0015432098765432098,39827,-2.7000000245700003e-9,912287191,25390032,370370368,1.620000014742e-9,789,0.0012674271229404308,9001,-7.507483085642485e-10,1232916834,-205370256,-2962962962,-2.0249999999746875e-10,-321,-0.003115264797507788,58536,0.0003333333333333333,100665296,-250000000,-2999,-0.0002,0,-Infinity,65529,-6.35784090266082e-7,-3145727,75247472,1572862,3.814704541596492e-7,287,0.003484320557491289,0,Infinity,-2097151,0,1,-Infinity,0,-Infinity,2141192196,-2147483648";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn an_eval_of_a_text_seen_before_runs_a_copy_of_its_own() {
    let source = concat!(
        include_str!("data/eval-cache-copies.js"),
        "\nevalCacheResult"
    );
    let want = "6,12,18,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,6,false,x,12,false,x,18,false,x,0,3,6,9,12,15";
    assert_eq!(run(source), want);
    assert_eq!(run_under_stress(source), want);
    assert_eq!(run_while_deoptimizing(source), want);
}

#[test]
fn exported_wasm_functions_are_entered_directly_from_compiled_code() {
    let source = concat!(
        include_str!("data/wasm-direct-calls.js"),
        "\nwasmDirectResult"
    );
    assert_eq!(run(source), "wasm direct ok");
    assert_eq!(run_under_stress(source), "wasm direct ok");
    assert_eq!(run_while_deoptimizing(source), "wasm direct ok");
}

#[test]
fn the_code_of_wasm_functions_nothing_names_goes_back() {
    let mut engine = Engine::new();
    let source = r"
        var bytes = new Uint8Array([0,97,115,109,1,0,0,0, 1,6,1,96,1,127,1,127, 3,2,1,0, 7,5,1,1,102,0,0,
            10,9,1,7,0,32,0,65,1,106,11]);
        var kept = [];
        function instances(count) {
            let sum = 0;
            for (let i = 0; i < count; i++) {
                const instance = new WebAssembly.Instance(new WebAssembly.Module(bytes));
                sum += instance.exports.f(i);
                kept.push(instance);
            }
            return sum;
        }
        instances(3000)
    ";
    assert_eq!(
        engine.eval_to_string(source).expect("it runs").trim(),
        "4501500"
    );
    let made = engine.code_memory().wasm;
    assert!(made.used >= 3000 * 16, "compiled: {made:?}");
    engine.eval("kept.length = 0").expect("dropped");
    engine.collect_major();
    let gone = engine.code_memory().wasm;
    assert!(gone.used < made.used / 20, "{gone:?} against {made:?}");
    assert_eq!(
        engine
            .eval_to_string("instances(3000)")
            .expect("it runs")
            .trim(),
        "4501500"
    );
    let again = engine.code_memory().wasm;
    assert!(again.mapped <= made.mapped, "{again:?} against {made:?}");
}

#[test]
fn a_callee_reading_arguments_is_written_out_in_place_only_where_its_arguments_fit() {
    let source = "
let kept;
function keep() { kept = arguments; return arguments.length; }
function call(a, b, c, d, e) { return keep(a, b) + keep(a, b, c, d) + keep(a, b, c, d, e) + kept[4]; }
let total = 0;
for (let i = 0; i < 2000; i++) total += call(1, 2, 3, 4, 5);
total";
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine.eval_to_string(source).expect("the program");
    assert_eq!(answer.trim(), "32000");
    let counters = engine.jit_counters();
    assert!(counters.entered > 0, "nothing was compiled");
    assert_eq!(counters.refused, 0, "a body was refused");
}

#[test]
fn compiled_code_calling_another_realms_function_enters_that_realm() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let frame = engine.create_realm();
    let count = engine
        .in_realm(frame, |engine| engine.eval("function count(n) { for (var j = 0; j < n; j++) counted = j; return counted; } count(3); count"))
        .expect("the frame's function");
    let global = engine.global_object();
    let key = engine.key("count");
    engine
        .define_own_property(
            global,
            key,
            rockjumper::Property::data(count, rockjumper::Attributes::DEFAULT),
        )
        .expect("a global");
    let got = engine.eval("function drive(f) { let last = 0; for (let k = 0; k < 50; k++) last = f(k + 1); return last; } drive(count) + ' ' + drive(count)").expect("it runs");
    assert_eq!(engine.to_rust_string(got).expect("text"), "49 49");
    let parent = engine.eval("typeof counted").expect("typeof");
    assert_eq!(
        engine.to_rust_string(parent).expect("text"),
        "undefined",
        "the parent has no global of the frame's"
    );
    let own = engine
        .in_realm(frame, |engine| engine.eval("counted"))
        .expect("the frame's global");
    assert_eq!(
        engine.to_rust_string(own).expect("text"),
        "49",
        "the frame's global holds the last write"
    );
    // The other way round, the first realm's function called from a compiled loop of the frame, the
    // first realm's number is zero, and a body of it asks with a branch of its own.
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let count = engine.eval("function count(n) { for (var j = 0; j < n; j++) counted = j; return counted; } count(3); count").expect("the parent's function");
    let frame = engine.create_realm();
    let got = engine
        .in_realm(frame, |engine| {
            let global = engine.global_object();
            let key = engine.key("count");
            engine.define_own_property(global, key, rockjumper::Property::data(count, rockjumper::Attributes::DEFAULT)).expect("a global");
            engine.eval("function drive(f) { let last = 0; for (let k = 0; k < 50; k++) last = f(k + 1); return last; } drive(count) + ' ' + drive(count) + ' ' + typeof counted")
        })
        .expect("it runs");
    assert_eq!(
        engine.to_rust_string(got).expect("text"),
        "49 49 undefined",
        "the frame has no global of the parent's"
    );
    let own = engine.eval("counted").expect("the parent's global");
    assert_eq!(
        engine.to_rust_string(own).expect("text"),
        "49",
        "the parent's global holds the last write"
    );
}

#[test]
fn a_call_record_stays_with_the_realm_it_was_learned_in() {
    {
        let mut engine = Engine::new();
        engine
            .eval("var place = 'parent';")
            .expect("the parent's global");
        let frame = engine.create_realm();
        let probe = engine
            .in_realm(frame, |engine| engine.eval("var place = 'frame'; function probe() { return place; } function twice() { return probe() + probe(); } twice(); probe"))
            .expect("the frame's function");
        let global = engine.global_object();
        let key = engine.key("probe");
        engine
            .define_own_property(
                global,
                key,
                rockjumper::Property::data(probe, rockjumper::Attributes::DEFAULT),
            )
            .expect("a global");
        engine
            .eval("function viaParent() { return probe() + probe(); }")
            .expect("the parent's caller");
        for round in 0..20 {
            let inside = engine
                .in_realm(frame, |engine| engine.eval("twice()"))
                .expect("it runs");
            assert_eq!(
                engine.to_rust_string(inside).expect("text"),
                "frameframe",
                "in the frame, round {round}"
            );
            let outside = engine.eval("viaParent()").expect("it runs");
            assert_eq!(
                engine.to_rust_string(outside).expect("text"),
                "frameframe",
                "from the parent, round {round}"
            );
        }
    }
}

#[test]
fn a_bet_lost_in_one_realm_is_not_made_again_in_the_next() {
    use rockjumper::host::Config;
    let source = "function add(a, b) { return a + b }
                  function run(step) { let s = 0; for (let i = 0; i < 3000; i++) s = add(s, step) % 1000; return s }
                  let whole = 0; for (let k = 0; k < 20; k++) whole = run(1);
                  let halves = 0; for (let k = 0; k < 20; k++) halves = run(0.5);
                  whole + ' ' + halves";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let mut answers = Vec::new();
    let mut lost = Vec::new();
    for _ in 0..2 {
        let realm = engine.create_realm();
        let before = engine.jit_counters().deopts;
        let answer = engine
            .in_realm(realm, |engine| engine.eval(source))
            .expect("it runs");
        answers.push(engine.to_rust_string(answer).expect("text"));
        lost.push(engine.jit_counters().deopts - before);
    }
    assert_eq!(answers, ["0 500", "0 500"]);
    assert!(lost[0] > 0, "the first realm lost no bet: {lost:?}");
    assert_eq!(
        lost[1], 0,
        "the second realm lost again what the first had: {lost:?}"
    );
}

#[test]
fn a_function_compiled_in_one_realm_starts_proven_hot_in_the_next() {
    use rockjumper::host::Config;
    // The same text in every realm, as a page loads the same script, the count is set apart.
    let source = "function f(x) { return (x * 3 + 1) % 1000 } let s = 0; for (let i = 0; i < calls; i++) s = f(s); s";
    let run = |engine: &mut Engine, calls: u32| {
        let realm = engine.create_realm();
        engine.in_realm(realm, |engine| {
            engine.eval(&format!("var calls = {calls}"))?;
            engine.eval(source)
        })
    };
    let config = || Config {
        compile_in_line: true,
        ..Config::default()
    };
    // An engine that has not seen `f`, 150 calls are not enough.
    let mut fresh = Engine::with_config(config());
    run(&mut fresh, 150).expect("it runs");
    assert_eq!(
        fresh.jit_counters().compiled,
        0,
        "150 calls compiled a cold body"
    );
    // One that has, the first realm compiles `f`, the next compiles it after 150 calls.
    let mut engine = Engine::with_config(config());
    run(&mut engine, 3000).expect("it runs");
    assert!(
        engine.jit_counters().compiled > 0,
        "3000 calls compiled nothing"
    );
    let before = engine.jit_counters().compiled;
    run(&mut engine, 150).expect("it runs");
    assert!(
        engine.jit_counters().compiled > before,
        "the next realm's body did not start proven hot"
    );
}

#[test]
fn a_loop_whose_back_edge_the_slow_path_takes_is_given_back_in_place() {
    use rockjumper::host::Config;
    let source = "function sum(limit) {
                      const a = { x: 1 }, b = { y: 0, x: 2 };
                      let s = 0, i = 0;
                      do {
                          const o = i < 15000 ? a : b;
                          s += o.x;
                          i++;
                      } while (i < limit);
                      return s;
                  }
                  sum({ valueOf() { return 20000 } }) + 1";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    let answer = engine.eval(source).expect("it runs");
    assert_eq!(engine.to_rust_string(answer).expect("text"), "25001");
    assert!(
        engine.jit_counters().loop_entries > 0,
        "the loop was never entered compiled"
    );
    assert!(
        engine.jit_counters().deopts > 0,
        "the compiled loop never gave its activation back"
    );
}

#[test]
fn a_generator_resumed_into_its_compiled_loop_that_loses_a_bet_answers_what_the_interpreter_does() {
    use rockjumper::host::Config;
    let source = |limit: &str| {
        format!(
            "function* g(limit) {{
                 const a = {{ x: 1 }}, b = {{ y: 0, x: 2 }};
                 let s = 0, i = 0;
                 do {{
                     const o = i < 15000 ? a : b;
                     s += o.x;
                     i++;
                     if (i % 5000 === 0) yield s;
                 }} while (i < limit);
                 return s;
             }}
             const seen = [];
             const it = g({limit});
             let step;
             while (!(step = it.next()).done) seen.push(step.value);
             seen.join(',') + ' ' + (step.value + 1)"
        )
    };
    for limit in ["20000", "{ valueOf() { return 20000 } }"] {
        for compile in [true, false] {
            let mut engine = Engine::with_config(Config {
                jit: compile,
                compile_in_line: true,
                ..Config::default()
            });
            let answer = engine.eval(&source(limit)).expect("it runs");
            assert_eq!(
                engine.to_rust_string(answer).expect("text"),
                "5000,10000,15000,25000 25001",
                "limit {limit}, compiled {compile}"
            );
            if compile {
                assert!(
                    engine.jit_counters().deopts > 0,
                    "limit {limit}: the compiled generator never lost its bet"
                );
            }
        }
    }
}

#[test]
fn a_small_body_written_out_twice_in_one_chain_hands_back_each_frame() {
    let nested = r"
var Inner = Class.create();
Inner.prototype = { initialize: function(v) { this.v = v * 2; } };
var Outer = Class.create();
Outer.prototype = { initialize: function(v) { this.inner = new Inner(v + 1); this.w = v; } };
function makeNested(i) { var o = new Outer(i); return o.inner.v + o.w; }
function warm() { var s = 0; for (var i = 0; i < 50; i++) s += makeNested(i); return s; }";
    let body = format!("{CLASS_CREATE}\n{nested}");
    let ask =
        "[warm(), makeNested(1073741823), makeNested(0.5), makeNested('x'), warm()].join(' ')";
    let expected = "3775 3221225471 3.5 NaNx 3775";
    assert_eq!(hot(&body, ask), expected);
    let source = format!("{body}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
    assert_eq!(run_under_stress(&source), expected);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(&source)
            .unwrap()
            .trim_matches(['"', '\'']),
        expected,
        "interpreter"
    );
}

/// One constructor body forwarding to each class's `initialize`, inlined for `new Point`.
///
/// The object's one layout places the name two prototypes up, on `Base.prototype`.
const CLASS_CREATE: &str = r"
var Class = { create: function() { return function() { this.initialize.apply(this, arguments); }; } };
var kinds = [];
for (var k = 0; k < 10; k++) {
  var C = Class.create();
  C.prototype = { initialize: new Function('v', 'this.f' + k + ' = v;') };
  kinds.push(C);
}
for (var r = 0; r < 20; r++) for (var k = 0; k < 10; k++) new kinds[k](r);
var Base = Class.create();
Base.prototype = { initialize: function(x, y) { this.x = x; this.y = y; } };
var middle = Object.create(Base.prototype);
var Point = Class.create();
Point.prototype = Object.create(middle);
function make(i) { var p = new Point(i, 2 * i); return p.x + p.y; }
function warm() { var s = 0; for (var i = 0; i < 50; i++) s += make(i); return s; }";

#[test]
fn a_method_read_off_the_one_known_layout_follows_the_prototypes_it_was_found_through() {
    let replaced = "var before = warm(); Base.prototype.initialize = function(x, y) { this.x = -x; this.y = -y; }; before + ' ' + warm()";
    assert_eq!(hot(CLASS_CREATE, replaced), "3675 -3675");
    let shadowed = "var before = warm(); middle.initialize = function(x, y) { this.x = x * 10; this.y = y * 10; }; before + ' ' + warm()";
    assert_eq!(hot(CLASS_CREATE, shadowed), "3675 36750");
    for ask in [replaced, shadowed] {
        let source = format!("{CLASS_CREATE}\nfor (var i = 0; i < 200; i++) warm();\n{ask}");
        let answer = if ask == replaced {
            "3675 -3675"
        } else {
            "3675 36750"
        };
        assert_eq!(run_under_stress(&source), answer);
    }
    // And a class whose `initialize` writes nothing, its stores still holding the prototype chain.
    let quiet = r"
var result = 0;
var Quiet = Class.create();
var quietBase = { initialize: function(x) { result = x; } };
var quietMiddle = Object.create(quietBase);
Quiet.prototype = Object.create(quietMiddle);
function makeQuiet(i) { new Quiet(i); return result; }
function warm() { var s = 0; for (var i = 0; i < 50; i++) s += makeQuiet(i); return s; }";
    let source = format!("{CLASS_CREATE}\n{quiet}");
    let ask = "var before = warm(); quietMiddle.initialize = function(x) { result = x * 10; }; before + ' ' + warm()";
    assert_eq!(hot(&source, ask), "1225 12250");
}

#[test]
fn a_getter_on_the_prototype_the_one_known_layout_says_is_called() {
    let getter = r"
var Got = Class.create();
var made = 0;
Object.defineProperty(Got.prototype, 'initialize', { get: function() { made++; return function(x, y) { this.x = x + 1; this.y = y + 1; }; } });
function makeGot(i) { var p = new Got(i, 2 * i); return p.x + p.y; }
function warmGot() { var s = 0; for (var i = 0; i < 50; i++) s += makeGot(i); return s; }
function warm() { return warmGot(); }";
    let source = format!("{CLASS_CREATE}\n{getter}");
    let ask = "made = 0; warmGot() + ' ' + made";
    assert_eq!(hot(&source, ask), "3775 50");
}

/// `ROCKJUMPER_JIT_TRACE_DEOPT` names each deopt, where and why, and what became of the body.
///
/// In a child, since the switch is read once for the process.
#[test]
fn a_deopt_is_traced_with_its_function_its_place_and_its_check() {
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "a_traced_deopt", "--nocapture"])
        .env("ROCKJUMPER_TEST_TRACE_CHILD", "1")
        .env("ROCKJUMPER_JIT_TRACE_DEOPT", "1")
        .env_remove("ROCKJUMPER_JIT_TRACE")
        .env_remove("ROCKJUMPER_GC_STRESS")
        .output()
        .expect("the child runs");
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(
        done.status.success(),
        "{}{said}",
        String::from_utf8_lossy(&done.stdout)
    );
    // The read of `o.x` on the second line, met with a layout it never saw.
    let line = said
        .lines()
        .find(|line| {
            line.starts_with("[deopt ")
                && line.contains("`pick` #")
                && line.contains("/app/trace.js:2:")
        })
        .unwrap_or_else(|| panic!("no deopt of `pick` at its read:\n{said}"));
    assert!(
        line.contains("Shape") && line.contains("gave way"),
        "{line}"
    );
    assert!(
        line.contains("kept: its first loss at this exit; the rest in the interpreter"),
        "{line}"
    );
    let number = &line["[deopt ".len()..line.find(']').expect("the number")];
    let back = format!("[deopt {number}] answered after ");
    assert!(
        said.lines()
            .any(|line| line.starts_with(&back) && line.ends_with("back edges interpreted")),
        "no line after deopt {number}:\n{said}"
    );
}

/// The child of the test above, and nothing in a plain run.
#[test]
fn a_traced_deopt() {
    if std::env::var_os("ROCKJUMPER_TEST_TRACE_CHILD").is_none() {
        return;
    }
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.set_source_name("/app/trace.js");
    let source = "function pick(o) {\n  return o.x;\n}\nvar s = 0;\nfor (var i = 0; i < 50; i++) s += pick({ x: i });\ns += pick({ y: 0, x: 1 });\ns";
    assert_eq!(engine.eval_to_string(source).expect("the program"), "1226");
}

#[test]
fn a_store_older_than_its_field_stores_and_stays() {
    let source = "var held = { k: 2 };
function make() { return { d: undefined, n: 0 }; }
function put(o, v) { o.d = v; o.n++; return o; }
function widen(o) { o.d = held; return o; }
for (var i = 0; i < 50; i++) put(make(), undefined);
widen(make());";
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine.eval(source).expect("the warm-up");
    let (deopts, compiled) = (engine.jit_counters().deopts, engine.jit_counters().compiled);
    let answer = engine.eval_to_string("var s = 0; for (var i = 0; i < 50; i++) { var o = put(make(), held); s += o.d.k + o.n; } s").expect("the stores");
    assert_eq!(answer, "150");
    let counters = engine.jit_counters();
    assert_eq!(
        counters.deopts, deopts,
        "a store older than its field left its body: {counters:?}"
    );
    assert_eq!(
        counters.compiled, compiled,
        "a store older than its field had its body built again: {counters:?}"
    );
}

#[test]
fn a_compiled_arrow_called_from_the_interpreter_enters_directly_with_its_own_this() {
    use rockjumper::host::Config;
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    engine
        .eval(
            "var o = { v: 1, make() { return (k) => this.v + k } };
             var f = o.make();
             var other = { v: 2, f };
             function warm() { let s = 0; for (let i = 0; i < 5000; i++) s += f(0); return s }
             warm();",
        )
        .expect("it warms");
    assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
    let before = engine.jit_counters();
    // Straight-line code of a script of its own, the interpreter makes these calls.
    let answer = engine
        .eval_to_string("other.f(10) + other.f(20) + other.f(30)")
        .expect("it runs");
    let after = engine.jit_counters();
    assert_eq!(answer, "63", "an arrow read the receiver for its `this`");
    assert!(
        after.entered >= before.entered + 3,
        "the arrow ran interpreted: {} -> {}",
        before.entered,
        after.entered
    );
    assert!(
        after.direct_entered >= before.direct_entered + 3,
        "the interpreter's calls of a compiled arrow went the general way: {} -> {}",
        before.direct_entered,
        after.direct_entered
    );
}

#[test]
fn a_remainder_by_a_power_of_two_keeps_its_sign_and_its_negative_zero() {
    let body = "function show(r) { return Object.is(r, -0) ? '-0' : '' + r; }
        function rems(x) { return show(x % 4) + ',' + show(x % 8) + ',' + show(x % 2) + ',' + show(x % 1); }
        function warm() {
            var s = 0;
            for (var r = 1; r < 4; r++) for (var c = 0; c < 4; c++) s += (c + r) % 4;
            return s + ' ' + rems(-5) + ' ' + rems(-4) + ' ' + rems(7) + ' ' + rems(-2147483648) + ' ' + rems(2147483647);
        }";
    assert_eq!(
        hot(body, "warm()"),
        "18 -1,-5,-1,-0 -0,-4,-0,-0 3,7,1,0 -0,-0,-0,-0 3,7,1,0"
    );
}

#[test]
fn a_plain_arrays_primitive_is_its_join_until_something_changes_it() {
    let body = "var a = [1, 2.5, 'x'];
        function show(v) { return '[' + v + ']' + (v + 1) + String(v); }
        function warm() { return show(a); }";
    let ask = "var out = [show(a), show([[1, 2], , null, undefined])];
        var own = [1, 2]; own.toString = function () { return 'own'; }; out.push(show(own));
        var join = Array.prototype.join; Array.prototype.join = function () { return 'J'; }; out.push(show(a)); Array.prototype.join = join;
        var str = Array.prototype.toString; Array.prototype.toString = function () { return 'T'; }; out.push(show(a)); Array.prototype.toString = str;
        Array.prototype.valueOf = function () { return 7; }; out.push(show(a)); delete Array.prototype.valueOf;
        var vo = Object.prototype.valueOf; Object.prototype.valueOf = function () { return 8; }; out.push(show(a)); Object.prototype.valueOf = vo;
        Array.prototype[Symbol.toPrimitive] = function (h) { return h; }; out.push(show(a)); delete Array.prototype[Symbol.toPrimitive];
        Object.prototype[Symbol.toPrimitive] = function (h) { return 'o' + h; }; out.push(show(a)); delete Object.prototype[Symbol.toPrimitive];
        out.push(show(a));
        out.join(' | ')";
    assert_eq!(
        hot(body, ask),
        "[1,2.5,x]1,2.5,x11,2.5,x | [1,2,,,]1,2,,,11,2,,, | [own]own1own | [J]J1J | [T]T1T | [7]81,2.5,x | [8]91,2.5,x | [default]default1string | [odefault]odefault1ostring | [1,2.5,x]1,2.5,x11,2.5,x"
    );
}

#[test]
fn compiled_imul_wraps_and_cuts_as_the_built_in_does() {
    let answer = hot(
        "var imul = Math.imul;
         function mul(a, b) { return imul(a, b); }
         function warm() { return mul(65537, 65537) + mul(-7, 6) + mul(3.9, 2.5) + mul(4294967297, 3); }",
        "[warm(), mul(0x7fffffff, 2), mul(-0x80000000, -1), mul(1e10, 7), mul('6', 7), mul(undefined, 9), mul(NaN, 2)].join()",
    );
    assert_eq!(answer, "131040,-2,-2147483648,1280523264,42,0,0");
}

#[test]
fn a_typeof_of_an_undeclared_global_compiles_and_answers_as_the_engine_would() {
    let source = include_str!("data/typeof-global.js");
    let expected = "undefined:function:undefined=250 number:function:undefined=100 number:function:string=50 | ReferenceError | number";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_slice_made_in_place_copies_as_the_built_in_does() {
    let source = include_str!("data/slice-in-place.js");
    let expected = "4:1,2,3,4 | 3:9,2,3 | 3:2.25,0,NaN | true | 3:1.5,0,NaN | 3:1,a,[object Object] | false | 3 | 0: | true | 2:5,6 | 2:7,8 |  | 2000 | 1999 | 3:1,proto,3 | true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_lexer_cutting_its_lines_down_to_nothing_gets_the_empty_string() {
    // Each cut compiled in place, the empty rest among them, of lines a split of a source with a
    // dash elsewhere made.
    let source = include_str!("data/lexer-cuts.js");
    let expected = " | |va|r |a |= |1;| |//| |a |da|sh| |\u{2013} |he|re#52/ | |le|t |bb| |= |'x|yz|';#31/#0/ | |re|tu|rn| |a |+ |bb|; |\u{2014} #34/#0";
    assert_eq!(run(source), expected);
    assert_eq!(run_in_fast_tier(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn a_lexical_namespace_folds_into_compiled_code_and_its_writes_are_seen() {
    let source = include_str!("data/lexical-namespace.js");
    let expected = "1000,800,400,500,800";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
}

#[test]
fn reads_through_a_constructor_s_base_take_new_kinds_without_a_hand_back() {
    use rockjumper::host::Config;
    let warm = include_str!("data/base-reads.js");
    let later = "var after = 0;
        for (var round = 0; round < 50; round++) after += sum(later);
        after";
    let odd = "var odd = [{ kind: 1, pos: 2, flags: 3 }];
        var deleted = new Node(4, 5); delete deleted.flags; deleted.flags = 9; odd.push(deleted);
        var accessor = new Node(6, 7); Object.defineProperty(accessor, 'pos', { get: function () { return 70; } }); odd.push(accessor);
        warm + ',' + after + ',' + sum(odd)";
    let run = |jit: bool| {
        let flags = if jit { "" } else { "--no-turbofan --no-maglev" };
        let mut engine = Engine::with_config(
            Config {
                compile_in_line: true,
                ..Config::default()
            }
            .with_js_flags(flags)
            .0,
        );
        engine.eval(warm).expect("it warms");
        let compiled = engine.jit_counters().compiled;
        let before = engine.jit_counters().deopts;
        engine.eval(later).expect("it reads new kinds");
        let lost = engine.jit_counters().deopts - before;
        let answer = engine.eval_to_string(odd).expect("it reads the odd ones");
        (answer, compiled, lost)
    };
    let (interpreted, _, _) = run(false);
    let (answer, compiled, lost) = run(true);
    assert_eq!(answer, interpreted);
    assert!(compiled > 0, "nothing was compiled");
    assert_eq!(lost, 0, "new kinds of the constructors' nodes lost bets");
}

#[test]
fn compiled_bigint_bitwise_operators_and_shifts_answer_as_the_interpreter_does() {
    let source = r"
        function mix(a, b, n) {
            return [a / b, a & b, a | b, a ^ b, a << n, a >> n].map(String).join(',');
        }
        var values = [1n, -1n, 7n, -255n, 0x1234567890abcdef1234567890abcdefn, -(2n ** 130n) + 5n, 2n ** 192n];
        var out = [];
        for (var round = 0; round < 40; round++) {
            for (var i = 0; i < values.length; i++) {
                var a = values[i], b = values[(i + 3) % values.length];
                out.push(mix(a, b, BigInt((round * 7 + i) % 140)));
            }
        }
        var tooLarge, mixed;
        try { mix(1n, 1n, 2n ** 40n); } catch (e) { tooLarge = e.constructor.name; }
        try { mix(1n, 1, 1n); } catch (e) { mixed = e.constructor.name; }
        out.length + ':' + out[out.length - 1] + ':' + out.join(';').length + ':' + tooLarge + ':' + mixed
    ";
    let interpreted = {
        let mut engine = Engine::with_config(
            rockjumper::host::Config::default()
                .with_js_flags("--no-turbofan --no-maglev")
                .0,
        );
        engine
            .eval_to_string(source)
            .expect("the source runs")
            .trim_matches(['"', '\''])
            .to_string()
    };
    assert!(
        interpreted.starts_with("280:") && interpreted.ends_with(":RangeError:TypeError"),
        "{interpreted}"
    );
    collecting_calls(source, &interpreted);
    assert_eq!(run_while_deoptimizing(source), interpreted);
}

#[test]
fn a_site_that_met_one_kind_of_a_wide_constructor_reads_the_others_without_a_hand_back() {
    use rockjumper::host::Config;
    let warm = "function Node(kind) { this.kind = kind; this.pos = kind * 2; }
        var kinds = [];
        for (var k = 0; k < 20; k++) { var node = new Node(k); node['own' + k] = k; kinds.push(node); }
        function weigh(node) { return node.kind + node.pos; }
        var warm = 0;
        for (var round = 0; round < 3000; round++) warm += weigh(kinds[0]);
        warm";
    let later = "var after = 0; for (var round = 0; round < 50; round++) for (var k = 1; k < 20; k++) after += weigh(kinds[k]); after";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(warm).unwrap(), "0");
    assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
    let deopts = engine.jit_counters().deopts;
    assert_eq!(engine.eval_to_string(later).unwrap(), "28500");
    assert_eq!(
        engine.jit_counters().deopts,
        deopts,
        "another kind of a wide constructor's nodes handed back"
    );
}

#[test]
fn numbers_and_oddballs_add_as_numbers_and_anything_else_leaves() {
    let source = r"
        var values = [true, false, null, 1, 2.5, true];
        function sum(list, n) { var s = 0; for (var i = 0; i < n; i++) s += list[i % list.length]; return s; }
        function bools(n) { var s = 0; for (var i = 0; i < n; i++) s += (i & 1) === 0; return s; }
        var warm = 0; for (var r = 0; r < 50; r++) warm = sum(values, 600);
        [warm, sum([true, undefined], 2), sum([1, { valueOf() { return 2; } }], 2), sum([1, 'x', true], 3), bools(1000)].join(' ')
    ";
    let expected = "550 NaN 3 1xtrue 500";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn compiled_draws_continue_the_engines_own_generator() {
    let mut compiled = Engine::new();
    compiled.stress_jit(7);
    compiled.seed_random(42);
    let drawn = compiled
        .eval_to_string("function draw(n) { var a = []; for (var i = 0; i < n; i++) a.push(Math.random()); return a; } for (var r = 0; r < 50; r++) draw(10); draw(10).join()")
        .expect("drawn");
    let mut interpreted = Engine::new();
    interpreted.seed_random(42);
    let mut expected = Vec::new();
    for at in 0..510 {
        let one = interpreted.eval_to_string("Math.random()").expect("drawn");
        if at >= 500 {
            expected.push(one.trim_matches(['"', '\'']).to_string());
        }
    }
    assert_eq!(drawn.trim_matches(['"', '\'']), expected.join(","));
}

#[test]
fn a_sets_add_of_a_held_member_answers_the_set_and_adds_only_new_ones() {
    let source = r"
        var held = {}, other = {};
        function add(s, k) { return s.add(k); }
        var s = new Set([held]), same = 0;
        for (var i = 0; i < 400; i++) if (add(s, held) === s) same++;
        add(s, other); add(s, -0); add(s, 0); add(s, NaN); add(s, NaN); add(s, 'k');
        var chained = new Set(); for (var j = 0; j < 300; j++) add(add(chained, j % 3), 'x');
        [same, s.size, s.has(0), Object.is([...s][2], 0), chained.size, [...chained].join()].join(' ')
    ";
    let expected = "400 5 true true 4 0,x,1,2";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn instanceof_answers_compiled_for_a_layout_stay_its_own_after_a_collection() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine
        .eval(
            r"
            var isMap = (v) => v instanceof Map;
            (function () {
                class Gone extends Map {}
                var gone = new Gone(), map = new Map();
                for (var i = 0; i < 50; i++) { isMap(gone); isMap(map); isMap([]); }
            })();
            ",
        )
        .unwrap();
    engine.collect_major();
    let answer = engine
        .eval_to_string(
            r"
            var wrong = 0;
            for (var r = 0; r < 300; r++) {
                class Sub extends Array {}
                class Other extends Set {}
                if (isMap(Sub.from([1])) || isMap(new Other()) || !isMap(new Map())) wrong++;
            }
            wrong
            ",
        )
        .unwrap();
    assert_eq!(answer, "0");
}

#[test]
fn a_keyed_read_past_a_plain_array_is_what_its_prototypes_hold_there() {
    let source = r"
        function walk(e) { var n, o = 0, c = 0; for (; void 0 !== (n = e[o]); o++) c += n; return c; }
        var likes = [[1], [1, 2], { 0: 1, length: 1 }, (function () { var a = [1, 2, 3]; a.extra = 1; return a; })(), [1, , 3]];
        var total = 0;
        for (var i = 0; i < 3000; i++) total += walk(likes[i % likes.length]);
        Array.prototype[1] = 100;
        var after = walk([1]) + walk([1, , 3]);
        delete Array.prototype[1];
        Array.prototype[-1] = 'neg';
        function at(e, k) { return e[k]; }
        for (var i = 0; i < 3000; i++) at(likes[i % likes.length], i % 3);
        var answer = [total, after, at([1], -1), String(at([1], 5))].join(' ');
        delete Array.prototype[-1];
        answer
    ";
    for answer in [
        run(source),
        run_under_stress(source),
        run_while_deoptimizing(source),
    ] {
        assert_eq!(answer, "7200 205 neg undefined");
    }
}

#[test]
fn a_field_read_after_a_template_part_that_changed_it_reads_the_new_value() {
    let source = r"
        function f(o, xs, i) { var a = o.v; var s = `${xs[i]}`; var b = o.v; return a === b ? 0 : b; }
        var o = { v: 1 }, xs = ['str', 7, { toString() { return 't'; } }], out = 0;
        for (var i = 0; i < 3000; i++) out += f(o, xs, i % 3);
        xs[2] = { toString() { o.v = 100; return 'evil'; } };
        [out, f(o, xs, 2)].join(' ')
    ";
    let expected = "0 100";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_template_part_is_itself_where_it_is_a_string_and_converted_where_not() {
    let source = r"
        var parts = ['a', 'bb', 7, null, undefined, true, { toString() { return 'o'; } }, 2.5];
        function t(v) { return `<${v}>`; }
        var line = '';
        for (var r = 0; r < 300; r++) {
            var l = '';
            for (var i = 0; i < parts.length; i++) l += t(parts[i]);
            if (r === 0) line = l; else if (l !== line) throw new Error(l);
        }
        var symbol = '';
        try { t(Symbol('s')); } catch (e) { symbol = e.constructor.name; }
        line + ' ' + symbol
    ";
    let expected = "<a><bb><7><null><undefined><true><o><2.5> TypeError";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_name_an_eval_gave_one_closures_chain_is_not_the_global_its_sibling_reads() {
    let source = r#"
var b = "global", c = "global";
function f(s) { eval(s); return () => b; }
function g(s) { var read = () => c; eval(s); return read; }
var plain = f(""), shadow = f("var b = 'eval'"), later = g("");
var n = 0, seen = [];
for (var i = 0; i < 30000; i++) n += plain().length + later().length;
seen.push(shadow());
for (var i = 0; i < 30000; i++) n += shadow().length;
var after = g("var c = 'eval'");
seen.push(n, shadow(), plain(), later(), after());
seen.join(" ")
"#;
    let expected = "eval 480000 eval global global eval";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_name_read_by_name_from_a_scope_around_is_the_binding_the_chain_holds() {
    let source = r#"
var seen = [];
function outer() {
  var local = 1;
  let later = 10;
  function helper(a) { return a + local; }
  var read = eval("(function (m) { return helper(m) + local + later; })");
  return { read, bump() { local++; later += 10; helper = function (a) { return a * 100; }; } };
}
var o = outer(), n = 0;
for (var i = 0; i < 30000; i++) n += o.read(i & 3);
o.bump();
seen.push(n, o.read(1));
for (var i = 0; i < 30000; i++) n += o.read(i & 3);
seen.push(n);
function zoned(early) {
  function mid() { eval(""); return () => tdz; }
  var read = mid();
  if (early) { try { return read(); } catch (error) { return error instanceof ReferenceError ? "dead" : String(error); } }
  let tdz = 5;
  var s = 0;
  for (var i = 0; i < 300; i++) s += read();
  return s;
}
var z = 0;
for (var i = 0; i < 200; i++) z += zoned(false);
seen.push(z, zoned(true), zoned(false));
var stash, k = 0, shadowed = "global", twin = "global";
function hot() { for (var i = 0; i < 30000; i++) k += stash().length; }
function host(s) {
  var shadowed = "outer";
  function mid(s) { var read = () => shadowed; stash = read; hot(); eval(s); return read; }
  return mid(s);
}
var plain = host("");
var added = host("var shadowed = 'in'");
seen.push(k, plain(), added());
function siblings() { var twin = "outer"; return function mid(s) { eval(s); return () => twin; }; }
var make = siblings(), first = make("var twin = 'in'"), second = make("");
for (var i = 0; i < 30000; i++) k += second().length;
seen.push(k, first(), second());
function through(object) {
  var held = "scope";
  with (object) { return eval("(function () { return held; })"); }
}
var bag = {}, w = through(bag), q = 0;
for (var i = 0; i < 30000; i++) q += w().length;
bag.held = "with";
seen.push(q, w());
delete bag.held;
seen.push(w());
function caller() {
  "use strict";
  var f = function () { return this === undefined ? 1 : 100; };
  var call = eval("(function () { return f(); })");
  return { call, swap() { f = function () { return 7; }; } };
}
var c = caller(), t = 0;
for (var i = 0; i < 30000; i++) t += c.call();
c.swap();
seen.push(t, c.call());
seen.join(" | ")
"#;
    let expected = "405000 | 122 | 5565000 | 300000 | dead | 1500 | 300000 | outer | in | 450000 | in | outer | 150000 | with | scope | 30000 | 7";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn the_engines_walks_of_a_programs_own_iterator_answer_as_d8_does() {
    let source = r#"
var log = [];
function make(n, how) {
  return { [Symbol.iterator]() { var i = 0; return {
    next() {
      if (how === "getter" && i === 1) { i++; return { get done() { log.push("done?"); return false; }, get value() { log.push("value?"); return "g"; } }; }
      if (how === "notobject" && i === 1) return 3;
      if (how === "flip" && i & 1) return { done: false, value: -(i++) };
      if (how === "throws" && i === 2) throw new RangeError("step");
      return i < n ? { value: i++, done: false } : { done: true, value: "ignored" };
    },
    return() { log.push("return"); return {}; } }; } };
}
var seen = [], total = 0;
for (var k = 0; k < 3000; k++) total += Array.from(make(5, "plain")).length + [...make(4, "plain")].length + new Set(make(3, "plain")).size;
seen.push(total, Array.from(make(4, "flip")).join(), [...make(3, "getter")].join(), Array.from(make(3, "plain"), function (v) { return v * 2; }).join());
for (var how of ["notobject", "throws"]) { try { seen.push(Array.from(make(4, how)).join()); } catch (error) { seen.push(error.constructor.name + ":" + error.message); } }
try { Array.from(make(4, "plain"), function (v) { if (v === 2) throw new Error("mapper"); return v; }); } catch (error) { seen.push(error.message); }
var [a, b, ...rest] = make(5, "plain"); seen.push(a, b, rest.join());
var [first] = make(5, "plain"); seen.push(first);
seen.push(Object.fromEntries(new Map(make(2, "plain").__proto__ === Object.prototype ? [["k", 1]] : [])).k, Math.max(...make(4, "plain")));
function* gen() { yield 1; yield 2; return 3; }
seen.push(Array.from(gen()).join(), [...gen()].length, new Map([[1, 2]].values()).get(1));
seen.join(" | ") + " || " + log.join(",")
"#;
    let expected = "36000 | 0,-1,2,-3 | 0,g,2 | 0,2,4 | TypeError:Iterator result 3 is not an object | RangeError:step | mapper | 0 | 1 | 2,3,4 | 0 | 1 | 3 | 1,2 | 2 | 2 || done?,value?,return,return";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_sum_read_as_words_wraps_past_a_check_that_names_it_and_nowhere_it_is_read_whole() {
    let source = r#"
var seen = [];
function show(v) { return Object.is(v, -0) ? "-0" : String(v); }
// A sum only words are read of, with a check between that names it, it may wrap, and the frame's
// word is all the interpreter reads of it too.
function mix(a, b, arr, j) { var m = a * 3 + b; var w = arr[j]; return (m & 0xffff) + (m >> 16) + w; }
// Two products that may be -0, added, and only words read of the sum.
function prod(a, b, c, d, arr, j) { var p = a * b; var w = arr[j]; var q = c * d; var m = p + q; return (m & 255) + (m >> 8) + w; }
// The same values where something does see them, returned, boxed, divided by.
function whole(a, b, arr, j) { var m = a * 3 + b; var w = arr[j]; return m + w; }
function zero(a, b, arr, j) { var p = a * b; var w = arr[j]; return [p, w]; }
function zeros(a, b, c, d) { var m = a * b + c * d; return m; }
function under(a, b, k) { return 1 / ((k >> 31) * 0 + a * b); }
function beside(a, b, k) { return (k >> 1) + a * b; }
// A way never taken while it warmed reads the sum whole, a cold exit names it.
function cold(a, b, rare) { var m = a + b; if (rare) return rare.keep(m); return (m & 0xffff) ^ (m >>> 16); }
// A handler reads it whole, what the interpreter throws after a hand-back lands there.
function caught(a, b, arr, j) { var m = a + b; try { var w = arr[j].x; return (m | 0) + w; } catch (error) { return m; } }
var ints = [1, 2, 3, 4, 5, 6, 7, 8], objects = [{ x: 1 }, { x: 2 }, { x: 3 }, { x: 4 }];
var t = 0;
for (var i = 0; i < 40000; i++) {
  t = (t + mix(i, i * 7, ints, i & 7) + prod(i & 15, 3, i & 7, 5, ints, i & 7) + whole(i, 2, ints, i & 7) + zeros(i, 2, 3, i) + beside(i, 2, i) + cold(i, i, null) + caught(i, 1, objects, i & 3)) | 0;
  t = (t + zero(i, 2, ints, i & 7)[0] + (under(i + 1, 2, i) > 0 ? 1 : 0)) | 0;
}
seen.push(t);
// Past thirty-two bits, and at -0, with every check passing.
seen.push(mix(0x7fffffff, 0x7fffffff, ints, 1), mix(-0x80000000, -0x7fffffff, ints, 2), prod(-1, 0, -3, 0, ints, 3), prod(0x10000, 0x10000, 0x7fff, 0x10000, ints, 4));
seen.push(show(whole(0x7fffffff, 0x7fffffff, ints, 1)), show(zero(-4, 0, ints, 2)[0]), show(zeros(-1, 0, 0, -5)), show(zeros(-1, 0, 2, 3)), show(under(-1, 0, 5)), show(under(1, 0, -5)), show(beside(-2, 0, 0)), show(beside(-2, 0, 6)));
// And with the check between leaving, an index past the array, an element that is no number.
seen.push(mix(0x7fffffff, 0x7fffffff, ints, 9), mix(0x7ffffff0, 0x7ffffff0, [1.5, "s", {}], 1), show(prod(-1, 0, -3, 0, ints, 12)), prod(0x10000, 0x10000, 0x7fff, 0x10000, [0.25], 0));
seen.push(show(zero(-4, 0, ints, 22)[0]), show(whole(0x7fffffff, 0x7fffffff, ints, 31)), show(whole(-0x80000000, -0x80000000, [0.5], 0)));
// The rare way and the handler, past thirty-two bits.
seen.push(cold(0x7fffffff, 0x7fffffff, { keep: function (v) { return v; } }), cold(0x7fffffff, 0x7fffffff, null), caught(0x7fffffff, 0x7fffffff, objects, 9), caught(0x7fffffff, 0x7fffffff, objects, 1), caught(-0x80000000, -0x80000000, [null], 0));
// The rare way reached from compiled code, on the one round whose sum is past thirty-two bits.
function rarely(n, keeper) { var s = 0; for (var k = 0; k < n; k++) { var last = k === n - 1; s += cold(last ? 0x7fffffff : k, last ? 0x7fffffff : k, last ? keeper : null); } return s; }
seen.push(rarely(30000, { keep: function (v) { return v; } }));
seen.join(" | ")
"#;
    let expected = "334079972 | 65533 | 4 | 4 | 8388357 | 8589934590 | -0 | -0 | 6 | Infinity | Infinity | 0 | 3 | NaN | 65471s | NaN | 8388352.25 | -0 | NaN | -8589934591.5 | 4294967294 | 1 | 4294967294 | 0 | -4294967296 | 5194877296";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_modules_view_is_known_in_a_function_of_the_module_written_out_in_place() {
    let source = r"
var module = (function (buffer) {
  var a = new Int8Array(buffer), c = new Int32Array(buffer);
  function fill(b, d, e) { b = b | 0; d = d | 0; e = e | 0; var f = 0; f = b + e | 0;
    if ((e | 0) >= 20) { while ((b | 0) < (f & ~3)) { c[b >> 2] = d; b = b + 4 | 0; } }
    while ((b | 0) < (f | 0)) { a[b] = d; b = b + 1 | 0; } }
  function run(n, length) { n = n | 0; var s = 0, i = 0;
    for (i = 0; (i | 0) < (n | 0); i = i + 1 | 0) { fill(64, i & 7, length); s = s + (a[64 + (i & 15)] | 0) + (a[64 + length - 1 | 0] | 0) | 0; }
    return s | 0; }
  return { run: run };
})(new ArrayBuffer(4096));
[module.run(3000, 32), module.run(3000, 35), module.run(10, 3)].join()
";
    for after in [7, 100] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert_eq!(
            engine
                .eval_to_string(source)
                .expect("the source runs")
                .trim_matches(['"', '\'']),
            "1500,12000,46",
            "compiled after {after}"
        );
        assert_eq!(
            engine.jit_counters().deopts,
            0,
            "compiled after {after}: the store bet on an array"
        );
    }
}

#[test]
fn a_plain_object_frozen_in_one_step_answers_as_d8_does() {
    let source = r#"
var seen = [], sym = Symbol("s");
function make(i) { return { a: i, b: "two", get c() { return this.a + 1; }, [sym]: 4 }; }
function tryIt(f) { "use strict"; try { f(); return "ok"; } catch (error) { return error.constructor.name; } }
function strictly(f) { "use strict"; return tryIt(f); }
var total = 0;
for (var k = 0; k < 30000; k++) { var o = Object.freeze(make(k)); total += o.a + o.c + (Object.isFrozen(o) ? 1 : 0); }
var frozen = Object.freeze(make(1)), sealed = Object.seal(make(2)), open = make(3);
seen.push(total, Object.isFrozen(frozen), Object.isSealed(frozen), Object.isExtensible(frozen), Object.isFrozen(sealed), Object.isSealed(sealed), Object.isFrozen(open), Object.isExtensible(open));
seen.push(Reflect.set(frozen, "a", 9), Reflect.set(frozen, "z", 1), Reflect.deleteProperty(frozen, "b"), Reflect.defineProperty(frozen, "a", { value: 5 }), frozen.a, frozen.c);
seen.push(Reflect.set(sealed, "a", 9), sealed.a, Reflect.set(sealed, "z", 1), Reflect.deleteProperty(sealed, "b"), Reflect.defineProperty(sealed, "a", { enumerable: false }));
open.a = 7; open.z = 1; delete open.b;
seen.push(open.a, open.z, "b" in open, Object.keys(frozen).join(), JSON.stringify(Object.getOwnPropertyDescriptor(frozen, "a")), JSON.stringify(Object.getOwnPropertyDescriptor(frozen, "c")), JSON.stringify(Object.getOwnPropertyDescriptor(sealed, "b")), Object.getOwnPropertyDescriptor(frozen, sym).writable);
// A compiled write to objects of the layout, one of which is frozen later.
function bump(x) { "use strict"; x.a = x.a + 1; return x.a; }
var plain = make(0), n = 0;
for (var k = 0; k < 30000; k++) n += bump(plain);
var late = Object.freeze(make(10));
seen.push(n, tryIt(() => bump(late)), late.a, bump(plain));
// A private name is no property, a frozen instance's is written still, and its accessor called.
class Counter { #n = 0; shown = 1; bump() { this.#n += 1; return this.#n; } get #twice() { return this.#n * 2; } twice() { return this.#twice; } static has(o) { return #n in o; } }
var counts = 0;
for (var k = 0; k < 30000; k++) { var c = Object.freeze(new Counter()); counts += c.bump() + c.bump() + c.twice() + (Counter.has(c) ? 1 : 0); }
var counter = Object.seal(new Counter());
seen.push(counts, counter.bump(), Reflect.set(counter, "shown", 5), counter.shown, Reflect.set(Object.freeze(counter), "shown", 6), counter.bump(), Object.isFrozen(counter));
// Fields that hold more after the layout's frozen one was worked out, a number, a string, an
// object.
function pair(a, b) { return { a: a, b: b }; }
function sum(p) { return p.a + p.b; }
var mixed = [];
for (var k = 0; k < 30000; k++) mixed.push(sum(Object.freeze(pair(k, 1))));
var wide = [Object.freeze(pair(1.5, 2)), Object.freeze(pair("x", 2)), Object.freeze(pair({ valueOf() { return 40; } }, 2)), Object.freeze(pair(3, 4))];
for (var k = 0; k < 30000; k++) mixed[k % 4] = sum(wide[k % 4]);
seen.push(mixed.slice(0, 5).join(), mixed[29999]);
// The engine's own with names waiting to be made, and a prototype a store site has learned to add
// under.
var math = Object.freeze(Math);
seen.push(typeof math.atan2, Object.isFrozen(Math), Reflect.set(Math, "extra", 1), Object.getOwnPropertyNames(Math).length > 30);
function Base() {} Base.prototype.m = function () { return 1; };
function shadow(o) { "use strict"; o.m = 5; return o.m; }
var shadowed = 0;
for (var k = 0; k < 30000; k++) shadowed += shadow(new Base());
Object.freeze(Base.prototype);
var based = new Base();
seen.push(shadowed, tryIt(() => shadow(based)), typeof based.m, Reflect.set(Base.prototype, "m", 2));
// Sealed, then frozen, after a property was deleted and one made an accessor, no prototype,
// elements and arrays, the long way.
var steps = { a: 1, b: 2, c: 3 };
delete steps.b; Object.defineProperty(steps, "c", { get() { return 30; }, configurable: true }); steps.d = 4;
Object.seal(steps); steps.a = 10; Object.freeze(steps);
seen.push(Reflect.set(steps, "a", 11), steps.a + steps.c + steps.d, Object.keys(steps).join(), Object.isFrozen(steps), JSON.stringify(Object.getOwnPropertyDescriptors(steps)));
var nulled = Object.freeze(Object.assign(Object.create(null), { p: 1 }));
var arr = Object.freeze([1, 2, 3]), twice = Object.freeze(Object.freeze({ q: 1 })), empty = Object.freeze({}), keyed = Object.freeze({ x: 1, 0: "e" });
seen.push(Object.isFrozen(nulled), Reflect.set(nulled, "p", 2), nulled.p, tryIt(() => { arr[0] = 9; }), tryIt(() => { arr.push(4); }), arr.length, Object.isFrozen(twice), Object.isFrozen(empty), Reflect.set(keyed, 0, "x"), Reflect.set(keyed, "x", 2), keyed[0] + keyed.x);
// Two layouts frozen to one chain whose slots differ, an accessor's two slots made one leaving a
// gap. The second goes the long way, and its values move.
var gapped = {}; Object.defineProperty(gapped, "a", { get() { return 0; }, enumerable: true, configurable: true }); gapped.b = 3;
Object.defineProperty(gapped, "a", { value: 1, writable: false, enumerable: true, configurable: true });
Object.freeze(gapped);
var dense = {}; dense.a = 4; dense.b = 5; Object.freeze(dense);
seen.push(gapped.a + gapped.b, dense.a + dense.b, Object.isFrozen(dense), Object.isFrozen(gapped));
// A thousand names and more, a layout of the object's own, as a property at a time makes it.
var big = {}; for (var k = 0; k < 1100; k++) big["n" + k] = k;
Object.freeze(big);
seen.push(Object.isFrozen(big), big.n1099, Reflect.set(big, "n5", 0), Object.keys(big).length);
// A prototype of a shared layout frozen, a store site that learned to add under it asks again.
function proto() { return { m: function () { return 1; }, tag: 1 }; }
var protoA = proto(), protoB = proto();
function retag(o) { "use strict"; o.tag = 5; return o.tag; }
var tagged = 0;
for (var k = 0; k < 30000; k++) tagged += retag(Object.create(k & 1 ? protoA : protoB));
Object.freeze(protoA);
seen.push(tagged, tryIt(() => retag(Object.create(protoA))), retag(Object.create(protoB)), Object.isFrozen(protoA));
// An object compiled code holds a slot of as a constant, sealed, a write through a site that
// learned a sealed sibling is seen.
function settings() { return { limit: 1, name: "c" }; }
var config = settings();
function limit() { return config.limit; }
var limits = 0;
for (var k = 0; k < 30000; k++) limits += limit();
var sibling = Object.seal(settings());
function setLimit(o, v) { o.limit = v; }
for (var k = 0; k < 30000; k++) setLimit(sibling, k);
Object.seal(config); setLimit(config, 77);
seen.push(limits, limit(), sibling.limit);
// A field whose objects are all of one layout, and one of them frozen, the write that trusted the
// layout asks again.
function Holder(p) { this.p = p; }
var holders = [];
for (var k = 0; k < 4; k++) holders.push(new Holder({ a: k, b: 2 }));
function poke(h, v) { "use strict"; h.p.a = v; return h.p.a; }
var poked = 0;
for (var k = 0; k < 30000; k++) poked += poke(holders[k & 3], k & 7);
Object.freeze(holders[2].p);
seen.push(poked, tryIt(() => poke(holders[2], 99)), holders[2].p.a, poke(holders[1], 8));
seen.join(" | ")
"#;
    let expected = "900030000 | true | true | false | false | true | false | true | false | false | false | false | 1 | 2 | true | 9 | false | false | false | 7 | 1 | false | a,b,c | {\"value\":1,\"writable\":false,\"enumerable\":true,\"configurable\":false} | {\"enumerable\":true,\"configurable\":false} | {\"value\":\"two\",\"writable\":true,\"enumerable\":true,\"configurable\":false} | false | 450015000 | TypeError | 10 | 30001 | 240000 | 1 | true | 5 | false | 2 | true | 3.5,x2,42,7,5 | 30000 | function | true | false | true | 150000 | TypeError | function | false | false | 44 | a,c,d | true | {\"a\":{\"value\":10,\"writable\":false,\"enumerable\":true,\"configurable\":false},\"c\":{\"enumerable\":true,\"configurable\":false},\"d\":{\"value\":4,\"writable\":false,\"enumerable\":true,\"configurable\":false}} | true | false | 1 | ok | TypeError | 3 | true | true | false | false | e1 | 4 | 9 | true | true | true | 1099 | false | 1100 | 150000 | TypeError | 5 | true | 30000 | 77 | 29999 | 105000 | TypeError | 6 | 8";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_for_of_reads_results_of_two_layouts_as_each_was_made() {
    // A `next` answering `{value, done: false}` and `{done: true}`, read on each way into the join.
    // A name a result does not hold is the chain's, and a result given a field after it was made is
    // read as it is when returned.
    let source = r#"
var seen = [];
function plain(list) { var n = 0; return { next: function () { return n < list.length ? { value: list[n++], done: false } : { done: true }; }, [Symbol.iterator]() { return this; } }; }
function bare(list) { var n = 0; return { next: function () { if (n >= list.length) return { done: true }; return n++ & 1 ? { done: false } : { value: list[n - 1], done: false }; }, [Symbol.iterator]() { return this; } }; }
function grown(list) { var n = 0; return { next: function () { if (n >= list.length) return { done: true }; if (n & 1) { var r = { done: false }; r.value = list[n++]; return r; } return { value: list[n++], done: false }; }, [Symbol.iterator]() { return this; } }; }
function sumPlain(it) { var s = 0; for (var v of it) s += v === undefined ? 1000 : v; return s; }
function sumBare(it) { var s = 0; for (var v of it) s += v === undefined ? 1000 : v; return s; }
function sumGrown(it) { var s = 0; for (var v of it) s += v === undefined ? 1000 : v; return s; }
var list = [1, 2, 3], a = 0, b = 0, c = 0;
for (var k = 0; k < 20000; k++) { a += sumPlain(plain(list)); b += sumBare(bare(list)); c += sumGrown(grown(list)); }
seen.push(a, b, c);
Object.prototype.value = 5;
var d = 0;
for (var k = 0; k < 20000; k++) d += sumBare(bare(list));
delete Object.prototype.value;
seen.push(d, sumBare(bare(list)));
seen.join(" | ")
"#;
    let expected = "120000 | 20080000 | 120000 | 180000 | 1004";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_for_of_over_a_programs_own_iterable_is_opened_and_stepped_as_the_engine_does() {
    let source = r#"
var log = [], seen = [], returns = 0;
class Range {
  constructor(n, how) { this.n = n; this.how = how; }
  [Symbol.iterator]() { log.length < 40 && log.push("open"); return this.how === "number" ? 7 : this.how === "bare" ? {} : new Steps(this.n, this.how); }
}
class Steps {
  constructor(n, how) { this.i = 0; this.n = n; this.how = how; }
  next() {
    if (this.how === "flip" && this.i & 1) { this.i++; return { done: false, value: -1 }; }
    if (this.how === "getter" && this.i === 2) { this.i++; return { get done() { log.push("done?"); return false; }, get value() { log.push("value?"); return 100; } }; }
    if (this.how === "wide") { var r = { value: this.i, done: this.i >= this.n }; r.extra = 1; this.i++; return r; }
    if (this.how === "notobject" && this.i === 1) return 5;
    if (this.how === "reshaped") { var joined = this.i < this.n ? { value: this.i++, done: false } : { value: undefined, done: true }; if (!joined.done) { delete joined.value; joined.value = 40 + this.i; } return joined; }
    return this.i < this.n ? { value: this.i++, done: false } : { value: undefined, done: true };
  }
  return() { returns++; return {}; }
}
function sum(iterable) { var s = 0; for (var v of iterable) s += v; return s; }
function first(iterable, limit) { var s = 0; for (var v of iterable) { if (v >= limit) break; s += v; } return s; }
var plain = new Range(8, "plain"), n = 0;
for (var k = 0; k < 20000; k++) n += sum(plain) + first(plain, 3);
seen.push(n, sum(new Range(5, "flip")), sum(new Range(4, "getter")), sum(new Range(6, "wide")), sum(new Range(0, "plain")));
for (var how of ["number", "bare", "notobject"]) { try { seen.push(sum(new Range(3, how))); } catch (error) { seen.push(error.constructor.name); } }
// The method replaced, on the class and on one object, an iterable of another class.
Range.prototype[Symbol.iterator] = function () { return [10, 20][Symbol.iterator](); };
seen.push(sum(plain));
var own = new Range(2, "plain"); own[Symbol.iterator] = function* () { yield 1; yield 2; yield 3; };
seen.push(sum(own), sum([1, 2, 3]), sum(new Set([4, 5])), sum("12").length, first(new Range(9, "plain"), 100));
// `next` read once, when the loop opens, after the method has answered.
var order = [];
var watched = { [Symbol.iterator]() { order.push("method"); return { get next() { order.push("next read"); var i = 0; return function () { order.push("step"); return { done: i++ > 0, value: i }; }; } }; } };
seen.push(sum(watched), order.join(","));
class Watched { [Symbol.iterator]() { order.push("class method"); return { get next() { order.push("class next read"); var i = 0; return function () { return { done: i++ > 1, value: i }; }; } }; } }
var counted = new Watched(), w = 0;
for (var k = 0; k < 20000; k++) w += sum(counted);
seen.push(w, order.length, order.slice(-2).join(","));
var reshaped = new Range(3, "reshaped"), r = 0;
for (var k = 0; k < 20000; k++) r += sum(reshaped);
seen.push(r);
// A `next` small enough to be written out in the loop, whose result is another layout by the
// time it is returned than the two literals it joins were made with.
class Reshaped {
  constructor(n) { this.i = 0; this.n = n; }
  [Symbol.iterator]() { this.i = 0; return this; }
  next() { var joined = this.i < this.n ? { value: this.i++, done: false } : { value: 0, done: true }; delete joined.value; joined.other = 7; joined.value = 40; return joined; }
}
// Summed by a loop of its own, `sum`'s step has lost its bet on a layout by now and asks the
// engine.
function total(iterable) { var s = 0; for (var v of iterable) s += v; return s; }
var small = new Reshaped(3), q = 0;
for (var k = 0; k < 20000; k++) q += total(small);
seen.push(q);
seen.push(returns, log.filter(function (entry) { return entry !== "open"; }).join(","));
seen.join(" | ")
"#;
    let expected = "620000 | 3 | 104 | 15 | 0 | TypeError | TypeError | TypeError | 30 | 6 | 6 | 9 | 3 | 30 | 1 | method,next read,step,step | 60000 | 40004 | class method,class next read | 600000 | 2400000 | 20000 | done?,value?";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_chain_of_additions_joined_in_one_converts_its_operands_in_the_order_written() {
    let source = r#"
var log = [];
function o(name) { return { valueOf() { log.push("v" + name); return name; }, toString() { log.push("s" + name); return "S" + name; } }; }
function e(name, v) { log.push("e" + name); return v; }
function all() {
  log = [];
  var r1 = e(1, o(1)) + "-" + e(2, o(2)) + "-" + e(3, 3) + e(4, o(4));
  var r2 = "x" + e(5, o(5)) + e(6, null) + e(7, undefined) + e(8, 8n);
  var r3 = e(9, 1) + e(10, 2) + "y" + e(11, o(11)) + "z" + e(12, [1, 2]);
  var r4 = `t${e(13, o(13))}` + e(14, o(14)) + "!" + e(15, 1.5) + e(16, true);
  var s = "acc"; s = s + "<" + e(17, o(17)) + ">" + e(18, -0);
  var thrown = "none";
  try { var r5 = "a" + e(19, o(19)) + e(20, Symbol("q")) + e(21, o(21)) + "b"; } catch (error) { thrown = error instanceof TypeError ? "TypeError" : String(error); }
  return [r1, r2, r3, r4, s, thrown, log.join(",")].join(" | ");
}
var first = all(), same = 0;
for (var k = 0; k < 3000; k++) same += all() === first;
function fmt(d, m, y, h, mi, s) { return y + "-" + (m < 10 ? "0" : "") + m + "-" + (d < 10 ? "0" : "") + d + " " + h + ":" + mi + ":" + s; }
var n = 0; for (var k = 0; k < 50000; k++) n += fmt(k % 28 + 1, k % 12 + 1, 2000 + k % 30, k % 24, k % 60, k % 60).length;
[first, same, n, fmt(3, 4, 2005, 6, 7, 8), fmt("d", {}, null, undefined, 1.5, -0)].join(" || ")
"#;
    let expected = "1-2-34 | x5nullundefined8 | 3y11z1,2 | tS1314!1.5true | acc<17>0 | TypeError | e1,v1,e2,v2,e3,e4,v4,e5,v5,e6,e7,e8,e9,e10,e11,v11,e12,e13,s13,e14,v14,e15,e16,e17,v17,e18,e19,v19,e20 || 3000 || 912482 || 2005-04-03 6:7:8 || null-[object Object]-d undefined:1.5:0";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn an_addition_with_the_empty_string_is_the_other_side_as_a_string() {
    let source = r#"
function right(v) { return v + ""; }
function left(v) { return "" + v; }
function rightNumber(v) { return v + ""; }
function leftNumber(v) { return "" + v; }
var seen = [], n = 0, strings = ["a", "", "bc"], numbers = [0, 7, -3, 12345, 1.5, -0, 1e21, 0.1];
for (var k = 0; k < 30000; k++) n += right(strings[k % 3]).length + left(strings[k % 3]).length + rightNumber(numbers[k & 7]).length + leftNumber(numbers[k & 7]).length;
seen.push(n, right(-0), left(NaN), right(1e21), left(null), right(undefined), left({ toString() { return "o"; } }), right({ valueOf() { return 4; }, toString() { return "t"; } }), right([1, 2]), typeof right(5), right("s") === "s", left(true));
seen.push(rightNumber("text"), leftNumber(-0), rightNumber(1 / 3), leftNumber(2 ** 53), rightNumber(null), leftNumber(10n));
try { left(Symbol("x")); } catch (error) { seen.push(error instanceof TypeError); }
try { rightNumber(Symbol("y")); } catch (error) { seen.push(error instanceof TypeError); }
seen.join(" | ")
"#;
    let expected = "217500 | 0 | NaN | 1e+21 | null | undefined | o | 4 | 1,2 | string | true | true | text | 0 | 0.3333333333333333 | 9007199254740992 | null | 10 | true | true";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_template_of_many_strings_is_the_string_its_parts_spell() {
    let source = r#"
function five(a, b, c) { return `${a}-${b}-${c}`; }
function four(a, b, c, d) { return `${a}${b}${c}${d}`; }
function many(a, b, c, d) { return `<${a}|${b}|${c}|${d}|${a}${b}${c}${d}>`; }
function seventeen(s, t) { return `${s}${t}${s}${t}${s}${t}${s}${t}${s}${t}${s}${t}${s}${t}${s}${t}${s}`; }
function counted(k, o) { return `${k}: ${o.x} of ${k * 2} (${o.x}${k})`; }
var wide = "\u017c\u00f3\u0142w", rope = "x".repeat(40) + "y".repeat(40), mixed = wide.repeat(8) + "z".repeat(30);
var pieces = ["", "a", "bc", "alpha", wide, rope, "q".repeat(100), "y".repeat(251)];
var bad = 0, units = 0, truthy = 0;
for (var k = 0; k < 40000; k++) {
  var a = pieces[k & 7], b = pieces[(k >> 3) & 7], c = pieces[(k >> 6) & 7], d = pieces[(k >> 9) & 7];
  var one = five(a, b, c), two = four(a, b, c, d), three = many(a, b, c, d), all = seventeen(a, b);
  bad += (one !== [a, "-", b, "-", c].join("")) + (two !== a + b + c + d) + (three !== ["<", a, "|", b, "|", c, "|", d, "|", a, b, c, d, ">"].join(""));
  bad += all !== [a, b, a, b, a, b, a, b, a, b, a, b, a, b, a, b, a].join("");
  truthy += two ? 1 : 0;
  units += one.length + two.length + three.length + all.length + counted(k, { x: k & 3 }).length;
}
var seen = [bad, units, truthy, five("y".repeat(251), "a", "bc").length, five("y".repeat(251), "a", "bcd").length, four("", "", "", "") === "", four("", "", "z", ""), four(mixed, "", "", rope).length];
seen.push(five(wide, rope, 7), counted(3, { y: 0, x: "late" }), counted("k", { get x() { return [1, 2]; } }), many(1, null, undefined, {}).length);
seen.join(" | ")
"#;
    let expected = "0 | 71837593 | 39990 | 256 | 257 | true | z | 142 | \u{17c}\u{f3}\u{142}w-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy-7 | 3: late of 6 (late3) | k: 1,2 of NaN (1,2k) | 64";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_template_longer_than_a_string_may_be_throws_where_its_lengths_would_wrap() {
    let source = r#"
function sixteen(s) { return `${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}${s}`; }
var units = 0;
for (var k = 0; k < 30000; k++) units += sixteen("ab").length;
var threw = "nothing";
try { units += sixteen("x".repeat(Math.pow(2, 28) + 1)).length; } catch (error) { threw = error instanceof RangeError ? "RangeError" : String(error); }
units + " " + threw
"#;
    assert_eq!(run(source), "960000 RangeError");
}

#[test]
fn is_nan_and_is_finite_of_anything_test_numbers_and_ask_the_rest() {
    let source = r"
        var calls = 0;
        var counted = { valueOf() { calls++; return 3; } };
        var values = [1, 2.5, NaN, Infinity, -Infinity, undefined, null, true, '12', 'x', '', [], [7], counted, -0];
        function nan(v) { return isNaN(v); }
        function finite(v) { return isFinite(v); }
        var seen = '';
        for (var round = 0; round < 300; round++) {
            var line = '';
            for (var i = 0; i < values.length; i++) line += (nan(values[i]) ? 'n' : '-') + (finite(values[i]) ? 'f' : '-');
            if (round === 0) seen = line; else if (line !== seen) throw new Error('round ' + round + ': ' + line);
        }
        var thrown = '';
        try { nan({ valueOf() { throw new Error('valueOf'); } }); } catch (e) { thrown = e.message; }
        var symbol = '';
        try { finite(Symbol()); } catch (e) { symbol = e.constructor.name; }
        seen + ' ' + calls + ' ' + thrown + ' ' + symbol
    ";
    let expected = "-f-fn-----n--f-f-fn--f-f-f-f-f 600 valueOf TypeError";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_hole_of_an_array_that_may_not_grow_reads_undefined_and_is_not_filled() {
    let source = r"
        function read(a, i) { return a[i]; }
        function fill(a, i, v) { a[i] = v; return a[i]; }
        var open = [1, , 3], closed = [1, , 3];
        Object.preventExtensions(closed);
        var holes = 0;
        for (var k = 0; k < 3000; k++) {
            if (read(open, 1) === undefined) holes++;
            if (read(closed, k & 1) === undefined) holes++;
            if (read(closed, 5) === undefined) holes++;
        }
        var spare = new Array(4), shut = new Array(4);
        for (var k = 0; k < 3000; k++) fill(spare, k & 3, k);
        Object.preventExtensions(shut);
        [holes, fill(shut, 2, 7), Object.hasOwn(shut, 2), spare.join(',')].join('|')
    ";
    let expected = "7500||false|2996,2997,2998,2999";
    assert_eq!(run(source), expected);
    collecting_calls(source, expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_short_literal_is_compared_with_a_string_s_units_in_compiled_code() {
    let source = r#"
        function eqs(x) {
            var n = 0;
            if (x === "a") n += 1;
            if (x === "ab") n += 2;
            if (x === "abc") n += 4;
            if (x === "abcd") n += 8;
            if (x === "abcde") n += 16;
            if (x === "abcdefg") n += 32;
            if (x === "abcdefgh") n += 64;
            if (x === "abcdefghi") n += 128;
            if (x === "abcdefghijklmnop") n += 256;
            if (x === "été") n += 512;
            return n;
        }
        var consts = ["a", "ab", "abc", "abcd", "abcde", "abcdefg", "abcdefgh", "abcdefghi", "abcdefghijklmnop", "été"];
        var src = "xxabcdefghijklmnopqété€", sum = 0;
        for (var round = 0; round < 3000; round++) {
            for (var i = 0; i < consts.length; i++) {
                var c = consts[i];
                sum += eqs(src.substr(2, c.length));
                sum += eqs((c + "!").slice(0, c.length));
                sum += eqs([c.slice(0, 1), c.slice(1)].join(""));
                sum += eqs(c.slice(0, -1) + "z");
                sum += eqs("z" + c.slice(1));
                sum += eqs(("€" + c).slice(1));
            }
            sum += eqs(42) + eqs(undefined) + eqs("abd") + eqs("abcdefghijklmnoq");
        }
        sum
    "#;
    let expected = "10752000";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_product_s_negative_zero_is_tested_only_where_it_could_be_seen() {
    let source = r"
        function f(a, b, c) {
            var h = a >> 14, xl = b & 0x3fff, xh = c >> 14, l = c & 0x3fff;
            var p = h * xl, q = xh * l;
            var s = p + 5, t = p + q, u = p - 0, v = 7 - p;
            var r = 0;
            if (1 / t < 0) r += 1;
            if (1 / u < 0) r += 2;
            if (p < 1) r += 4;
            return s + v + (p ^ q) * 8 + r * 1000003;
        }
        function g(a, b) {
            var p = (a >> 14) * (b & 0x3fff);
            return (p + 5) + (p < 1 ? 100 : 0) + (p ^ 3) + (9 - p);
        }
        var acc = 0;
        for (var round = 0; round < 4000; round++) {
            var a = (round * 7919) % 2097152 - 1048576;
            var b = round % 5 === 0 ? 16384 * (round % 7) : round * 31;
            var c = round % 3 === 0 ? -16384 * (round % 11) : round * 4099 - 3000000;
            acc = (acc + f(a, b, c) + g(a, b)) % 1000000007;
        }
        acc
    ";
    let expected = "378676342";
    assert_eq!(run(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_negation_that_made_minus_zero_is_no_integer_bet() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    engine
        .eval_to_string(
            r"
        function negate(x) { return -x; }
        var sum = 0;
        var firsts = [3, 2, 1, 0, 4, 5];
        for (var i = 0; i < firsts.length; i++) sum += negate(firsts[i]);
        for (var i = 1; i < 600; i++) sum += negate(i);
    ",
        )
        .unwrap();
    assert!(engine.jit_counters().entered > 0);
    let deopts = engine.jit_counters().deopts;
    assert_eq!(engine.eval_to_string("1 / negate(0)").unwrap(), "-Infinity");
    assert_eq!(
        engine.eval_to_string("negate(-2147483648)").unwrap(),
        "2147483648"
    );
    assert_eq!(
        engine.jit_counters().deopts,
        deopts,
        "an integer bet at a negation that made -0"
    );
}

#[test]
fn a_method_written_out_by_identity_reads_another_class_evaluation_by_its_own_names() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine
        .eval_to_string(
            r"
        function run(V, n) {
            let s = 0;
            const a = new V(n), b = new V(1);
            for (let i = 0; i < n; i++) s += V.sub(a, b).x;
            return s;
        }
        const out = [];
        for (let k = 0; k < 2; k++) {
            class V {
                #x;
                constructor(x) { this.#x = x + k; }
                static sub(a, b) { return new V(a.#x - b.#x - k); }
                get x() { return this.#x; }
            }
            out.push(run(V, 400), run(V, 3));
        }
        out.join()
    ",
        )
        .unwrap();
    assert_eq!(answer, "'159600,6,159600,6'");
    assert!(engine.jit_counters().entered > 0);
}

#[test]
fn a_constant_of_a_stable_layout_that_changes_is_read_where_its_property_went() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine
        .eval_to_string(
            r"
        class Base { static a = 1; static b = 2; constructor(v) { this.v = v * Base.b; } }
        function make(n) { let s = 0; for (let i = 0; i < n; i++) s += new Base(i).v; return s; }
        const before = make(600);
        delete Base.a;
        Base.c = 7;
        [before, make(600)].join()
    ",
        )
        .unwrap();
    assert_eq!(answer, "'359400,359400'");
    assert!(engine.jit_counters().entered > 0);
}

#[test]
fn a_layout_known_across_a_call_that_changes_it_is_read_again() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let answer = engine
        .eval_to_string(
            r"
        class P { constructor() { this.a = 1; this.b = 2; } }
        const noops = [o => 0, o => 1, o => 2, o => 3, o => 4];
        let callees = noops;
        function f(o, i) { const x = o.b; callees[i % 5](o); return x + o.b; }
        let s = 0;
        for (let i = 0; i < 3000; i++) s += f(new P(), i);
        callees = [o => { delete o.a; o.c = 3; return 0; }, ...noops.slice(1)];
        const p = new P();
        const after = f(p, 0);
        [s, after, p.b, f(new P(), 1)].join()
    ",
        )
        .unwrap();
    assert_eq!(answer, "'12000,4,2,4'");
    assert!(engine.jit_counters().entered > 0);
}

#[test]
fn a_for_await_opens_an_async_generator_by_the_method_it_has() {
    let source = r"
async function* agen() { yield 1; yield 2; }
async function* other() { yield 3; }
other.prototype[Symbol.asyncIterator] = function () { let n = 0; return { next() { return Promise.resolve({ value: 100 + n, done: n++ >= 1 }); } }; };
const out = [];
(async () => {
  for (let r = 0; r < 300; r++) { let s = 0; for await (const x of agen()) s += x; for await (const x of other()) s += x; out.push(s); }
  globalThis.answer = [out[0], out[299], out.length].join();
})();
";
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'103,103,300'",
            "compiled after {after}"
        );
    }
}

#[test]
fn an_async_callee_written_out_in_place_answers_the_promise_its_call_would() {
    // Each inlined callee answers a promise, rejected where it throws, its reaction queued as the
    // call's.
    let source = r#"
async function nothing() {}
async function value(x) { return x * 2; }
async function thrower(x) { if (x > 250) throw new Error("e" + x); return x; }
function inner(x) { if (x > 250) throw new Error("i" + x); return x; }
async function wraps(x) { return inner(x); }
async function parse(s) { return JSON.parse(s)[0]; }
async function thenable(x) { return x > 250 ? { then(r) { r(x + 1000); } } : x; }
const p0 = Promise.resolve(7);
async function promised() { return p0; }
const shared = { name: "shared" };
async function object() { return shared; }
let plain = 0;
const promise = (p) => (plain += !(p instanceof Promise), p);
async function caller(i) {
  const a = await promise(nothing());
  const pb = value(i > 250 ? "s" : i);
  const b = (pb instanceof Promise) + ":" + await promise(pb);
  let c;
  try { const p = promise(thrower(i)); c = "kept"; p.catch(() => {}); } catch (e) { c = "sync " + e.message; }
  let w;
  try { w = await promise(wraps(i)); } catch (e) { w = e.message; }
  let j;
  let pj;
  try { pj = promise(parse(i % 50 === 49 ? "{" : "[" + i + "]")); } catch (e) { j = "sync"; }
  try { j = (pj instanceof Promise) + ":" + await pj; } catch (e) { j = (j || "") + e.name; }
  // Outside any `try`, only the promise knows of the throw.
  const pk = promise(parse(i % 50 === 49 ? "[" : "[1]"));
  let k;
  try { k = await pk; } catch (e) { k = e.name; }
  const d = await promise(thenable(i));
  const p = promised();
  const e = await p;
  // Awaited at once, where no promise is made, an object, a thenable, a promise, a deopt inside.
  const direct = [(await object()) === shared, await thenable(i), await promised(), await value(i > 250 ? "s" : i)].join("/");
  return [a, b, c, w, j, k, d, p === p0, e, direct].join("|");
}
const out = [];
(async () => {
  for (let i = 0; i < 300; i++) out.push(await caller(i));
  const seen = [];
  async function quick() { seen.push("q"); return 1; }
  for (let i = 0; i < 300; i++) {
    seen.length = 0;
    Promise.resolve().then(() => seen.push("t1"));
    const r = quick().then(() => seen.push("r"));
    Promise.resolve().then(() => seen.push("t2"));
    await r; await null;
  }
  const order = [];
  async function late() { order.push("q"); return 2; }
  async function waits() { order.push("w"); const x = await late(); order.push("x" + x); }
  for (let i = 0; i < 300; i++) {
    order.length = 0;
    Promise.resolve().then(() => order.push("t1"));
    const r = waits();
    Promise.resolve().then(() => order.push("t2")).then(() => order.push("t3"));
    await r; await null; await null;
  }
  const sync = out.filter((line) => line.includes("sync")).length;
  globalThis.answer = [out[0], out[49], out[100], out[299], seen.join(""), order.join(""), plain, sync].join(" ; ");
})();
"#;
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        engine.run_jobs();
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'|true:0|kept|0|true:0|1|0|false|7|true/0/7/0 ; |true:98|kept|49|SyntaxError|SyntaxError|49|false|7|true/49/7/98 ; \
             |true:200|kept|100|true:100|1|100|false|7|true/100/7/200 ; |true:NaN|kept|i299|SyntaxError|SyntaxError|1299|false|7|true/1299/7/NaN ; \
             qt1rt2 ; wqt1x2t2t3 ; 0 ; 0'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_call_caught_in_place_is_caught_in_every_copy_of_its_loop() {
    // A caught throw in a copied loop still reaches the program's own `catch`.
    let source = r"
function g() {
  let thrown = 'none', caught = 0;
  const notfn = {};
  for (let n = 0; n < 3000; n++) {
    try { notfn(); } catch (error) { thrown = error.constructor.name; caught++; }
  }
  return thrown + ' ' + caught;
}
globalThis.answer = g();
";
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert!(
            engine.eval(source).is_ok(),
            "the program runs, compiled after {after}"
        );
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'TypeError 3000'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_throw_out_of_a_compiled_for_of_closes_its_iterator_and_keeps_its_error() {
    // A throw out of a compiled `for…of` closes the iterator quietly and reaches the caller's
    // `catch`.
    let source = r#"
function inner(x, stop) { if (x === stop) throw new Error("stop " + x); return x; }
function loop(list, stop) { let sum = 0; for (const x of list) sum += inner(x, stop); return sum; }
function outer(list, stop) { try { return "sum " + loop(list, stop); } catch (e) { return e.message; } }
let closed = 0;
function counting(n) {
  return { [Symbol.iterator]() {
    let i = 0;
    return { next() { return { value: i, done: i++ >= n }; }, return() { closed++; throw new Error("from return"); } };
  } };
}
const array = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
const out = [];
for (let round = 0; round < 600; round++) {
  const a = outer(array, round % 12), b = outer(counting(10), round % 12);
  if (round >= 597) out.push(a, b);
}
globalThis.answer = out.join(",") + " closed " + closed;
"#;
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'stop 9,stop 9,sum 45,sum 45,sum 45,sum 45 closed 500'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_scripts_let_held_as_a_constant_follows_every_way_it_is_written() {
    // A script's never-written `let` or `class` is a constant, every way of writing it invalidating
    // readers first.
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        let declared = "let a = { v: 1 }; let b = 10; let c = 100; let d = 1000; let e = 5; const f = 7; \
                        class K { static v() { return 1; } } \
                        function setB(x) { b = x; } function own() { return e * 2; }";
        assert!(engine.eval(declared).is_ok(), "the declarations run");
        assert!(
            engine
                .eval("function read() { return a.v + b + c + d + e + f + K.v(); }")
                .is_ok(),
            "another script reads them"
        );
        let warm = "for (let i = 0; i < 400; i++) { read(); own(); } globalThis.answer = read() + ' ' + own();";
        let mut answers = Vec::new();
        for write in [
            "",
            "a = { v: 2 };",
            "setB(20);",
            "eval('c = 200');",
            "d++;",
            "K = class { static v() { return 3; } };",
            "e = 6;",
            "a = { v: 4 };",
        ] {
            assert!(engine.eval(write).is_ok(), "{write} runs");
            assert!(engine.eval(warm).is_ok(), "the reads run after {write}");
            answers.push(engine.eval_to_string("answer").unwrap());
        }
        assert_eq!(
            answers.join(" | "),
            "'1124 10' | '1125 10' | '1135 10' | '1235 10' | '1236 10' | '1238 10' | '1239 12' | '1241 12'",
            "compiled after {after}"
        );
    }
}

#[test]
fn a_compiled_filter_makes_room_for_what_it_keeps() {
    // `filter`'s result made in place with its source's room, species and array-likes taking the
    // native's way.
    let source = r#"
class Sub extends Array {}
const big = Array.from({ length: 2500 }, (_, i) => i);
const doubles = [0.5, 1.5, 2.5, 3.5, 4.5];
const objects = [{ a: 1 }, { a: 2 }, { a: 3 }];
const holey = [1, , 3, , 5];
const out = [];
for (let round = 0; round < 300; round++) {
  const evens = big.filter(x => (x & 1) === 0);
  const all = big.filter(() => true);
  const halves = doubles.filter(x => x > 1);
  const objs = objects.filter(o => o.a !== 2);
  const kept = holey.filter(() => true);
  const none = big.filter(() => false);
  const sub = Sub.from([1, 2, 3]).filter(x => x > 1);
  const like = Array.prototype.filter.call({ length: 3, 0: "a", 1: "b", 2: "c" }, s => s !== "b");
  if (round === 299) out.push(evens.length, evens[1249], all.length, all[2499], halves.join("|"), objs.map(o => o.a).join("|"),
    kept.join("|"), kept.length, none.length, sub instanceof Sub, sub.join("|"), like.join("|"));
}
globalThis.answer = out.join(" ");
"#;
    for after in [7, 1] {
        let mut engine = Engine::new();
        engine.stress_jit(after);
        assert!(engine.eval(source).is_ok(), "the program runs");
        assert_eq!(
            engine.eval_to_string("answer").unwrap(),
            "'1250 2498 2500 2499 1.5|2.5|3.5|4.5 1|3 1|3|5 3 0 true 2|3 a|c'",
            "compiled after {after}"
        );
    }
}

#[test]
fn the_answer_of_a_new_is_chosen_by_whoever_constructs() {
    let source = concat!(
        include_str!("data/construct-answer.js"),
        "\nconstructAnswerResult"
    );
    let right = "abcdefghijklmnopqrstu 300";
    assert_eq!(run(source), right);
    assert_eq!(run_in_fast_tier(source), right);
    assert_eq!(run_under_stress(source), right);
    assert_eq!(run_while_deoptimizing(source), right);
    let mut engine = Engine::new();
    engine.set_compiling(false);
    assert_eq!(
        engine
            .eval_to_string(source)
            .expect("the interpreter alone")
            .trim_matches(['"', '\'']),
        right
    );
}

#[test]
fn index_of_compiled_on_nothing_names_itself_as_the_interpreter_does() {
    let source = "const indexOf = Array.prototype.indexOf;\n\
        function find(a, x) { return indexOf.call(a, x); }\n\
        for (let i = 0; i < 200; i++) find([1, 2, 3], 2);\n\
        let message = '';\n\
        try { find(undefined, 1); } catch (e) { message = e.message; }\n\
        message";
    let expected = "Array.prototype.indexOf called on null or undefined";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn a_function_made_from_compiled_code_names_its_maker_as_its_eval_origin() {
    // `create` is compiled, perhaps into its caller, and the made function's eval origin is still
    // `create`, as in V8.
    let source = "class Factory { args() { return 'a'; }\n\
        create(n) { return new Function(this.args(), 'if (a > ' + n + ') throw new Error(a); return a;'); } }\n\
        var factory = new Factory();\n\
        var COMPILE = function (n) { return factory.create(n); };\n\
        for (var i = 0; i < 3000; i++) COMPILE(i % 7);\n\
        var stack = ''; try { COMPILE(0)(5); } catch (e) { stack = e.stack; }\n\
        var direct = (function viaEval() { return eval('new Error(1).stack'); })();\n\
        /eval at (\\S+)/.exec(stack)[1] + ' ' + /eval at (\\S+)/.exec(direct)[1]";
    let expected = "create viaEval";
    assert_eq!(run(source), expected);
    assert_eq!(run_under_stress(source), expected);
    assert_eq!(run_while_deoptimizing(source), expected);
}

#[test]
fn every_job_runs_in_the_context_it_was_made_in_compiled_or_not() {
    let source = include_str!("data/continuation-data.js");
    let expected = "a:90000 a-walk:780 b:90000 b-walk:780 c:90000 c-walk:780 then:done";
    for mode in 0..3 {
        let mut engine = Engine::new();
        if mode > 0 {
            engine.stress_jit(1);
        }
        if mode == 2 {
            engine.stress_gc(16);
        }
        engine.host_function("ctx", 0, |engine, _, _| Ok(engine.continuation_data()));
        engine.host_function("setCtx", 1, |engine, _, args| {
            let value = args
                .first()
                .copied()
                .unwrap_or(rockjumper::Value::UNDEFINED);
            engine.set_continuation_data(value);
            Ok(rockjumper::Value::UNDEFINED)
        });
        engine.eval(source).expect("the source runs");
        engine.run_microtasks();
        let held = engine.continuation_data();
        assert_eq!(
            engine.to_rust_string(held).expect("a string"),
            "outside",
            "the checkpoint gives back the context it began with, mode {mode}"
        );
        assert_eq!(
            engine
                .eval_to_string("continuationDataResult")
                .expect("the result")
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn a_programs_own_iterator_is_closed_only_where_its_loop_is_left_early() {
    let source = concat!(
        include_str!("data/own-iterator-close.js"),
        "\nownIteratorCloseResult"
    );
    assert_eq!(run(source), "own iterator close ok");
    assert_eq!(run_under_stress(source), "own iterator close ok");
    assert_eq!(run_while_deoptimizing(source), "own iterator close ok");
}

#[test]
fn a_double_kept_as_its_bits_in_a_field_of_numbers_reads_as_the_number_it_is() {
    // A field that has held a double takes compiled doubles as their bits, an integral one too.
    // Every reader takes it as the number it is, a NaN is the one NaN, `-0` stays itself, and a
    // field of integers is still given integers.
    let source = r"
function V(x, y) { this.x = x; this.y = y; this.n = 0; }
function step(v, a, b) { v.x = a * b; v.y = v.x - a; v.n = (a | 0) + 1; return v; }
function scaled(v, f) { v.y = f[0] * 2; return v; }
const v = new V(0.5, 1.5), f = new Float64Array(1);
for (let i = 0; i < 4000; i++) { step(v, i + 0.25, 2); f[0] = i + 0.5; scaled(v, f); }
const seen = [];
step(v, 1.5, 2);
const m = new Map([[3, 'three']]);
seen.push(v.x === 3, Object.is(v.x, 3), m.get(v.x), [10, 20, 30, 40][v.x], JSON.stringify(v), v.n === 2);
step(v, 0, Infinity);
seen.push(v.x !== v.x, Object.is(v.x, NaN), typeof v.x, String(v.x));
step(v, -0, 1);
seen.push(Object.is(v.x, -0), 1 / v.x);
// A NaN of other bits, negative and with a payload, which a product keeps.
new Uint32Array(f.buffer).set([1, 0xfff80000]);
scaled(v, f);
seen.push(v.y !== v.y, Object.is(v.y, NaN), typeof v.y, String(v.y));
seen.join();
";
    let mut engine = Engine::with_config(rockjumper::host::Config {
        compile_in_line: true,
        ..rockjumper::host::Config::default()
    });
    assert_eq!(
        engine.eval_to_string(source).expect("it runs"),
        "'true,true,three,40,{\"x\":3,\"y\":1.5,\"n\":2},true,true,true,number,NaN,true,-Infinity,true,true,number,NaN'"
    );
    assert!(engine.jit_counters().compiled > 0, "nothing was compiled");
}

#[test]
fn an_arguments_object_built_at_a_deopt_names_the_closure_built_with_it() {
    // An inlined closure that recurses through `arguments.callee` leaves at a cold call. The
    // `arguments` object built there names the closure built with it.
    let source = "function F0(a2, a3) {
             const v4 = this.constructor;
             try { new v4(F0, v4); } catch (e) {}
             for (let v6 = 0; v6 < 5; v6++) {
               function f8(a9, a10, a11, ...a12) {
                 function f13() { return arguments.callee(); }
                 f13();
                 return a9;
               }
               new f8(F0, f8, v4, F0, v6, v6, f8);
             }
           }
           let out;
           try { new F0(); out = 'none'; } catch (e) { out = e.constructor.name; }
           out";
    // On a thread with the stack the engine's budget assumes, the recursion runs out of it.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            for synchronous in [false, true] {
                let mut engine = Engine::new();
                engine.stress_jit(1);
                engine.set_compiling_in_line(synchronous);
                // A shallow stack, as each frame of the outer recursion recurses to its end.
                engine.set_stack_budget(1 << 20);
                assert_eq!(
                    engine.eval_to_string(source).expect("it runs"),
                    "'RangeError'"
                );
            }
        })
        .expect("a thread")
        .join()
        .expect("the run");
}

#[test]
fn compiled_stores_pops_and_shifts_meet_a_sparse_arrays_map_as_no_run() {
    use rockjumper::host::Config;
    // A sparse array keeps its elements in a map. A compiled store at index 0, a pop and a shift
    // answer as the engine does.
    let warm = "
        function put(a, i, v) { a[i] = v; return a.length; }
        function last(a) { return a.pop(); }
        function first(a) { return a.shift(); }
        var n = 0;
        for (var r = 0; r < 3000; r++) {
            var a = [1, 2];
            n += put(a, 2, r) + last(a) + first(a);
        }
        n
    ";
    let mut engine = Engine::with_config(Config {
        compile_in_line: true,
        ..Config::default()
    });
    assert_eq!(engine.eval_to_string(warm).expect("it runs"), "4510500");
    let sparse = engine
        .eval_to_string(
            "var s = []; s[1000000] = 'far'; var l = put(s, 0, 'near'); \
             var seen = [l, s[0], s[1000000], s.length, Object.keys(s).join(' ')]; \
             seen.push(last(s), s.length, first(s), s.length, s[0]); \
             seen.join()",
        )
        .expect("it runs");
    assert_eq!(
        sparse.trim_matches(['"', '\'']),
        "1000001,near,far,1000001,0 1000000,far,1000000,near,999999,"
    );
}

#[test]
fn bodies_compiled_for_functions_made_in_a_loop_bring_a_collection() {
    // Each fresh function is compiled and dies. Its body lies outside the heap, so the compiled
    // bodies must bring the collection that frees them.
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine.set_memory_budget(64 << 20);
    assert!(
        engine
            .eval(
                "let s = 0;
             for (let i = 0; i < 6000; i++) {
               const f = new Function('x', 'let s = ' + i + '; for (let k = 0; k < 4; k++) s = (s * 31 + x + k) | 0; return s;');
               for (let k = 0; k < 3; k++) s ^= f(k);
             }
             s",
            )
            .is_ok(),
        "the loop runs"
    );
    assert!(
        engine.jit_counters().compiled > 4000,
        "the functions were not compiled"
    );
    assert!(
        engine.gc_stats().majors > 0,
        "the bodies compiled never brought a major"
    );
}

#[test]
fn bodies_taken_out_past_a_budget_while_they_run_answer_as_before() {
    // A recursion through many compiled functions, allocating at each level, so collections past
    // the host's budget come while the bodies are on the stack and take out the older half.
    let source = "
const n = 600;
const fs = [];
for (let i = 0; i < n; i++) {
  fs.push(new Function('next', 'depth', 'keep',
    'let s = ' + i + '; for (let k = 0; k < 50; k++) s = (s * 31 + k) | 0;' +
    'if (depth > 0) { keep.push(new Array(64).fill(s)); s ^= next[(depth * 7) % next.length](next, depth - 1, keep); }' +
    'return s;'));
}
let total = 0;
for (let round = 0; round < 6; round++) {
  for (let i = 0; i < n; i++) total ^= fs[i](fs, 0, []);
  const keep = [];
  for (let i = 0; i < 40; i++) total ^= fs[(round * 13 + i) % n](fs, 120, keep);
}
total";
    let mut free = Engine::new();
    let expected = free.eval_to_string(source).expect("it runs unbounded");
    let mut bounded = Engine::new();
    bounded.stress_jit(1);
    bounded.set_memory_budget(6 << 20);
    assert_eq!(
        bounded
            .eval_to_string(source)
            .expect("it runs under the budget"),
        expected
    );
    assert!(
        bounded.jit_counters().dropped > 0,
        "no body was taken out past the budget"
    );
}

#[test]
fn a_for_of_step_over_a_generator_checked_after_its_call_resumes_past_the_step() {
    // The check after the step's call hands back with the element already taken. The interpreter
    // goes on past the step, not into it with the element read as the step's result.
    let program = "
        class D {
            constructor(kids) { this.kids = kids; }
            * ls() { for (const e of this.kids) yield { e, dir: Array.isArray(e.kids) }; }
            * all() {
                for (const item of this.ls()) { if (item.dir) yield* item.e.all(); else yield item; }
            }
        }
        let n = 0;
        for (let round = 0; round < 20; round++) {
            for (const item of new D([new D([1]), new D([]), new D([new D([2, 3])])]).all()) n += 1;
        }
        n";
    for calls in [1, 2, 3, 5] {
        let mut engine = Engine::new();
        engine.stress_jit(calls);
        assert_eq!(
            engine.eval_to_string(program).expect("it runs"),
            "60",
            "{calls}"
        );
    }
}

#[test]
fn a_slice_of_an_unmade_arguments_answers_as_the_object_would() {
    // `slice.call(arguments, k)` in its usual forms, also in an inlined callee. Another callee gets
    // the `arguments` object itself. After `Array.prototype.slice` is patched, the patch is called,
    // and a local still holding the old one calls that.
    let program = "
        'use strict';
        function all() { return Array.prototype.slice.call(arguments); }
        function one() { return [].slice.call(arguments, 1); }
        const slice = Array.prototype.slice;
        function local() { return slice.call(arguments, 2); }
        function past() { return Array.prototype.slice.call(arguments, 5); }
        function same() { return [].concat.call(arguments)[0] === arguments; }
        function inner() { return Array.prototype.slice.call(arguments, 1); }
        function outer(a, b, c) { return inner(a, b, c).join('-') + inner(c).length; }
        function sloppy() { return Array.prototype.slice.call(arguments, 1); }
        // Sloppy, their parameters mapped to the elements.
        const mappedFrom = new Function('a',
            \"a = 'A'; return Array.prototype.slice.call(arguments, 1).join();\");
        const mappedAll = new Function('a',
            \"a = 'A'; return Array.prototype.slice.call(arguments).join();\");
        const mappedIn = new Function('a', 'b',
            \"b = 'B'; return [].slice.call(arguments, 1).join();\");
        function self() { return this; }
        function selfOf() { return self.call(arguments); }
        // A built-in handed in, of the layout `slice` has, which nothing but the check tells apart.
        function viaField(callee) { return String(callee.call(arguments, 1)); }
        const out = [];
        for (let i = 0; i < 400; i++) {
            out.push([all(1, i, 3).join(), one(1, 2, 3).join(), local(1, 2, 3, 4).join(),
                past(1, 2).length, same(1), outer(i, 2, 3), sloppy.call(null, 7, 8).join(),
                selfOf(1, 2).length, viaField(Array.prototype.slice, 3), mappedFrom(1, 2, 3),
                mappedAll(1, 2), mappedIn(1, 2, 3)].join('|'));
        }
        const steady = out.every((said, i) => said === out[0].replace('1,0,3', '1,' + i + ',3')
            .replace('true|0-2-3', 'true|' + i + '-2-3'));
        Array.prototype.slice = function () { return ['patched']; };
        const patched = [all(1).join(), one(1, 2).join(), local(1, 2, 3).join(),
            viaField(Array.prototype.includes, 2)].join('|');
        [out[0], steady, patched].join(';')";
    for calls in [None, Some(1), Some(2)] {
        let mut engine = Engine::new();
        if let Some(calls) = calls {
            engine.stress_jit(calls);
        }
        let said = engine.eval_to_string(program).expect("it runs");
        assert_eq!(
            said, "'1,0,3|2,3|3,4|0|true|2-30|8|2|3|2,3|A,2|B,3;true;patched|patched|3|false'",
            "{calls:?}"
        );
    }
    // A site that called something else compiles the object at its next try, not again and again.
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine
        .eval(
            "'use strict';
            function same() { return [].concat.call(arguments)[0] === arguments; }
            let n = 0;
            for (let i = 0; i < 5000; i++) if (same(i)) n++;",
        )
        .expect("it runs");
    assert!(
        engine.jit_counters().deopts < 20,
        "{}",
        engine.jit_counters().deopts
    );
}

#[test]
fn a_closure_bound_and_called_where_it_is_made_answers_as_the_engine_would() {
    // `function () {…}.bind(o)` called in place and kept, with up to two arguments and more, with
    // `new`, on an arrow, with a patched `bind`, and after a deopt.
    let program = "\"use strict\";
const obj = { x: 10 };
function local(i) {
  const f = function (a) { return this.x + a + i; }.bind(obj);
  return f(1) + f(2);
}
function kept(i) {
  const g = function named(a, b) { return this.x * a + b; }.bind(obj, 2);
  return g;
}
function bounded(i) {
  const h = function (a, b, c) { return a + b + c + this.x; }.bind(obj, 1, 2);
  const k = function (a, b, c, d) { return a + b + c + d; }.bind(null, 1, 2, 3);
  return h(i) + k(i);
}
function made(i) { return new (function F(a, b) { this.v = a + b; }.bind(null, 5))(i).v; }
function arrow(i) { return (() => typeof this).bind(obj)() + (function () { return this === obj; }).bind(obj)(); }
let flip = 0;
function handed(i) {
  const f = function (a) { return this.x + a; }.bind(obj);
  // A value of another kind once in a while, which hands the body back with `f` unmade.
  const n = (i % 97 === 96) ? \"s\" : i;
  const said = f(n);
  return [said, f.name, f.length, typeof f].join(\":\");
}
function rebuilt(i) {
  const f = function (a) { return this.x + a; }.bind(obj, 1);
  const first = f();
  // Never taken while the body warms, so compiled code only calls `f` and a hand-back makes it.
  if (i === 399) return [first, f(), f.name, f.length, typeof f, f.call(null) ].join(\":\");
  return first + f();
}
const out = [];
for (let i = 0; i < 400; i++) {
  const g = kept(i);
  out.push([local(i), g(3), g.name, g.length, bounded(i), made(i), arrow(i), handed(i), rebuilt(i)].join(\"|\"));
}
const steady = out.every((said, i) => {
  const want = [2 * 10 + 3 + 2 * i, 23, \"bound named\", 1, i + 13 + i + 6, 5 + i, \"undefinedtrue\",
    (i % 97 === 96 ? \"10s\" : 10 + i) + \":bound :1:function\", i === 399 ? \"11:11:bound :0:function:11\" : 22].join(\"|\");
  return said === want;
});
const realBind = Function.prototype.bind;
Function.prototype.bind = function () { return () => \"patched\"; };
const patched = local(1);
Function.prototype.bind = realBind;
[out[0], out[96], out[399], steady, patched].join(';')
";
    let expected = "'23|23|bound named|1|19|5|undefinedtrue|10:bound :1:function|22;215|23|bound named|1|211|101|undefinedtrue|10s:bound :1:function|22;821|23|bound named|1|817|404|undefinedtrue|409:bound :1:function|11:11:bound :0:function:11;true;patchedpatched'";
    let rebuilt = "\"use strict\";
const obj = { x: 10 };
function rebuilt(i, last) {
  const f = function (a) { return this.x + a; }.bind(obj, 1);
  const first = f();
  if (i === last) return [first, f(), f.name, f.length, typeof f, f.call(null)].join(\":\");
  return first + f();
}
let s = 0;
for (let i = 0; i < 30000; i++) s += rebuilt(i, -1);
s + \" \" + rebuilt(5, 5)
";
    // A built-in of `bind`'s layout handed in, which only the check tells apart, a generator's
    // closure of a layout of its own, and one kept where nothing checks it.
    let more = "
        'use strict';
        const obj = { x: 10 };
        function viaParam(binder) {
            const r = binder.call(function (a) { return this.x + (a || 0); }, obj, 2);
            return typeof r === 'function' ? 'f' + r() : 'v' + r;
        }
        function generated() {
            const gen = function* () { yield this.x; }.bind(obj);
            return gen().next().value;
        }
        const held = [];
        function escapes() {
            const f = function () { return this.x; }.bind(obj);
            held.push(f);
            return f();
        }
        const out = [];
        for (let i = 0; i < 400; i++) out.push(viaParam(Function.prototype.bind) + generated() + escapes());
        const steady = out.every(said => said === 'f121010');
        const all = held.every(f => typeof f === 'function' && f() === 10 && f.name === 'bound ');
        [out[0], steady, viaParam(Array.prototype.includes), generated(), all, held.length].join(';')";
    for calls in [None, Some(1), Some(2)] {
        let mut engine = Engine::new();
        if let Some(calls) = calls {
            engine.stress_jit(calls);
        }
        assert_eq!(
            engine.eval_to_string(program).expect("it runs"),
            expected,
            "{calls:?}"
        );
        let mut engine = Engine::new();
        assert_eq!(
            engine.eval_to_string(rebuilt).expect("it runs"),
            "'660000 11:11:bound :0:function:11'"
        );
        let mut engine = Engine::new();
        if let Some(calls) = calls {
            engine.stress_jit(calls);
        }
        assert_eq!(
            engine.eval_to_string(more).expect("it runs"),
            "'f121010;true;vfalse;10;true;400'",
            "{calls:?}"
        );
    }
}

#[test]
fn a_recursion_throwing_into_its_own_catch_at_every_level_goes_as_deep_as_v8() {
    // Each level throws into its own `catch` in compiled code, so the recursion goes as deep as in
    // V8. A body whose callee only throws compiles too.
    let deepest = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            let mut engine = Engine::new();
            engine.stress_jit(1);
            engine.set_stack_budget(8 << 20);
            engine
                .eval_to_string(
                    "function direct(d) { if (d === 0) return 0; try { throw 1; } catch (e) { return direct(d - 1) + 1; } }
                     function thrower() { throw 1; }
                     function viaCall(d) { if (d === 0) return 0; try { thrower(); } catch (e) { return viaCall(d - 1) + 1; } }
                     function thrown(d) { if (d === 0) return 0; try { throw new Error('x'); } catch (e) { return thrown(d - 1) + e.message.length; } }
                     function most(f) {
                       let lo = 0, hi = 1 << 16;
                       while (lo < hi) { const mid = (lo + hi + 1) >> 1; try { f(mid); lo = mid; } catch (e) { hi = mid - 1; } }
                       return lo;
                     }
                     Math.min(most(direct), most(thrown), most(viaCall))",
                )
                .expect("it runs")
        })
        .expect("a thread")
        .join()
        .expect("it ends");
    let deepest: u32 = deepest.parse().expect("a count");
    assert!(deepest >= 12_288, "{deepest}");
}

#[test]
fn a_string_a_compiled_loop_grows_at_both_ends_grows_in_linear_time() {
    // Each piece put after a string the loop had put something before copied the whole string out
    // into a fresh buffer, the square of the length until the buffers' limit.
    let mut engine = Engine::new();
    engine
        .eval(
            "function grow(n) { let s = 'x'; for (let i = 0; i < n; i++) s = (i & 1) ? s + 'c' : 'd' + s; return s; }
             grow(400000); 0",
        )
        .expect("it warms");
    let started = std::time::Instant::now();
    let answer = engine
        .eval_to_string(
            "const s = grow(400000);
             s.length + ' ' + s[0] + s[200000] + s[399999] + s[400000]",
        )
        .expect("it runs");
    let took = started.elapsed();
    assert_eq!(answer.trim_matches(['"', '\'']), "400001 dxcc");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 500 });
    assert!(took < most, "{took:?}");
}

#[test]
fn node_s_type_tests_answer_in_compiled_code_as_node_does() {
    use rockjumper::host::TypeTest;
    let source = concat!(
        include_str!("data/type-tests-inline.js"),
        "\ntypeTestsResult"
    );
    // node 26's util.types over the same values, a check a row and a value a bit.
    let rows = [
        "0000000000000000110000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000000000011000000",
        "0000000000000000000000000000000000000000000000000000000010000000",
        "0000000000000101000000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000010000000000000000000000000000",
        "0000000000000000000000011000000000000000000000000000000000000000",
        "0000000000000000000000011111111111110000000000000000000000000010",
        "0000000000000000001000000000000000000000000000000000000000000100",
        "0000000000000011000000000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000000001100000000",
        "0000000000000000000000000000000000001000100000000000000000001000",
        "0000000000000000000000000000000000000000001110010000000000000000",
        "0000000000000000000000000000000000000000000000000000000000000000",
        "0000000000000000000011000000000000000000000000000000000000000000",
        "0000000000000000000000000111111100000000000000000000000000000000",
        "0000000000000000000000000000000000000000000000000001100000000000",
        "0000000000000000000000000000000000000000000000001110000000000000",
        "0000000000000000000100000000000000000000000000000000000000000000",
        "0000000000000000000000000000000000000100000000000000000000000000",
        "0000000000000000000000000000000000000000000001100000000000000001",
        "0000000000000000000000000000000000000000000000000000000001000000",
        "0000000000000000000000000000000011000000000000000000000000000010",
        "0000000000000000000000000000000000100000000000000000000000000000",
        "0000000000000000000000000000000000000010000000000000000000000000",
        "0000000000000000000000000000000000000001000000000000000000000000",
    ];
    let wanted = format!(" | 1001111111010111011100000 | {}", rows.join(" "));
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.stress_jit(if mode == 2 { 1 } else { 7 });
        if mode == 1 {
            engine.stress_gc(1);
        }
        let global = engine.global_object();
        for (name, test) in [
            ("isArgumentsObject", TypeTest::ArgumentsObject),
            ("isAnyArrayBuffer", TypeTest::AnyArrayBuffer),
            ("isArrayBuffer", TypeTest::ArrayBuffer),
            ("isAsyncFunction", TypeTest::AsyncFunction),
            ("isBigIntObject", TypeTest::BigIntObject),
            ("isBooleanObject", TypeTest::BooleanObject),
            ("isBoxedPrimitive", TypeTest::BoxedPrimitive),
            ("isDate", TypeTest::Date),
            ("isGeneratorFunction", TypeTest::GeneratorFunction),
            ("isGeneratorObject", TypeTest::GeneratorObject),
            ("isMap", TypeTest::Map),
            ("isMapIterator", TypeTest::MapIterator),
            ("isModuleNamespaceObject", TypeTest::ModuleNamespaceObject),
            ("isNativeError", TypeTest::NativeError),
            ("isNumberObject", TypeTest::NumberObject),
            ("isPromise", TypeTest::Promise),
            ("isProxy", TypeTest::Proxy),
            ("isRegExp", TypeTest::RegExp),
            ("isSet", TypeTest::Set),
            ("isSetIterator", TypeTest::SetIterator),
            ("isSharedArrayBuffer", TypeTest::SharedArrayBuffer),
            ("isStringObject", TypeTest::StringObject),
            ("isSymbolObject", TypeTest::SymbolObject),
            ("isWeakMap", TypeTest::WeakMap),
            ("isWeakSet", TypeTest::WeakSet),
        ] {
            let function = rockjumper::Value::from_object(engine.make_type_test(test));
            let key = engine.key(name);
            engine.set(global, key, function).expect("a write");
        }
        let handle = engine.create_realm_handle();
        let other = engine.in_realm(handle.index(), |engine| {
            engine
                .eval("({ map: new Map(), date: new Date(0), boxed: Object('x'), iterator: new Set().values() })")
                .expect("another realm's values")
        });
        let key = engine.key("otherRealm");
        engine.set(global, key, other).expect("a write");
        let answer = engine.eval_to_string(source).expect("answers");
        assert_eq!(answer.trim_matches(['"', '\'']), wanted, "mode {mode}");
    }
}

#[test]
fn function_prototype_has_instance_keeps_instanceof_asking_a_constructor_s_own_hook() {
    // node's isError calls Function.prototype[Symbol.hasInstance] directly, and its answers must
    // never stand in for a hook of the constructor's own, before or after the hook is defined.
    let source = "var hi = Function.prototype[Symbol.hasInstance], out = [];
        class C {} var c = new C();
        for (var i = 0; i < 300; i++) hi.call(C, c);
        Object.defineProperty(C, Symbol.hasInstance, { value: function () { return false; } });
        function ofC(x) { return x instanceof C; }
        for (var i = 0; i < 300; i++) ofC(c);
        out.push(ofC(c), hi.call(C, c));
        class D { static [Symbol.hasInstance]() { return false; } } var d = new D();
        for (var i = 0; i < 300; i++) hi.call(D, d);
        function ofD(x) { return x instanceof D; }
        for (var i = 0; i < 300; i++) ofD(d);
        out.push(ofD(d), hi.call(D, d));
        var base = Object.create(Function.prototype);
        Object.defineProperty(base, Symbol.hasInstance, { value: function () { return false; } });
        function E() {} Object.setPrototypeOf(E, base); var e = new E();
        for (var i = 0; i < 300; i++) hi.call(E, e);
        function ofE(x) { return x instanceof E; }
        for (var i = 0; i < 300; i++) ofE(e);
        out.push(ofE(e), hi.call(E, e), hi.call(E, {}), hi.call(Object, e));
        class F {} var f = new F();
        for (var i = 0; i < 300; i++) hi.call(F, f);
        Object.setPrototypeOf(f, null);
        out.push(hi.call(F, f), f instanceof F);
        out.join()";
    let wanted = "false,true,false,true,false,true,false,true,false,false";
    assert_eq!(run(source), wanted);
    assert_eq!(run_while_deoptimizing(source), wanted);
    assert_eq!(run_under_stress(source), wanted);
}

#[test]
fn an_uncurried_exec_searches_in_place_and_leaves_for_what_is_no_plain_pattern() {
    // node's primordials call `exec` with the pattern as an argument, whose layout is bet on, and
    // any other receiver, a `lastIndex` kept elsewhere in the record and a throw answer as before.
    let source = "var exec = Function.prototype.call.bind(RegExp.prototype.exec);
var re = /^[a-z_][a-z_0-9]*$/i, g = /a(b)?/g;
function one(r, s) { var m = exec(r, s); return m === null ? 'null' : m.join('|') + '@' + m.index + ':' + r.lastIndex; }
var out = [];
for (var i = 0; i < 300; i++) { one(re, 'abc'); one(g, 'xabab'); }
out.push(one(re, 'abc'), one(re, '1x'), one(g, 'xabab'), one(g, 'xabab'), one(g, 'xabab'));
var extra = /a/; extra.note = 1; out.push(one(extra, 'cat'));
class Sub extends RegExp { constructor(p, f) { super(p, f); this.x = 1; this.y = 2; } }
out.push(one(new Sub('b+'), 'abbc'));
var sg = new Sub('b', 'g'); sg.lastIndex = 2; out.push(one(sg, 'abcb'), one(sg, 'abcb'));
var many = /c/g; for (var k = 0; k < 20; k++) many['p' + k] = k; many.lastIndex = 3;
out.push(one(many, 'cacac'), one(many, 'cacac'));
var sticky = /b/y; sticky.lastIndex = 1; out.push(one(sticky, 'abc'), one(sticky, 'abc'));
try { exec({}, 'x'); } catch (e) { out.push(e.constructor.name); }
try { exec(Object.create(RegExp.prototype), 'x'); } catch (e) { out.push(e.constructor.name); }
out.push(one(re, 'zz9'));
out.join(' ')";
    let wanted = "abc@0:0 null ab|b@1:3 ab|b@3:5 null a@1:0 bb@1:0 b@3:4 null c@4:5 null b@1:2 null \
        TypeError TypeError zz9@0:0";
    assert_eq!(run(source), wanted);
    assert_eq!(run_while_deoptimizing(source), wanted);
    assert_eq!(run_under_stress(source), wanted);
}
