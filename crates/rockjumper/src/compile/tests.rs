// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the compiler emits, on the cases where emitting the wrong thing would still run.

use crate::bytecode::Instr;
use crate::engine::Engine;

#[test]
fn trimming_by_search_cuts_where_the_walk_over_each_region_did() {
    use crate::bytecode::Handler;
    // The walk the search replaced, every place of every region asked.
    let walked = |handlers: &[Handler], depths: &[Option<u32>]| {
        let shallow = |at: u32, depth: u32| {
            depths
                .get(at as usize)
                .copied()
                .flatten()
                .is_some_and(|real| real < depth)
        };
        // Untouched where no region holds a place too shallow for it.
        if !handlers
            .iter()
            .any(|handler| (handler.start..handler.end).any(|at| shallow(at, handler.stack_depth)))
        {
            return handlers.to_vec();
        }
        let mut out = Vec::new();
        for &handler in handlers {
            let mut open = None;
            for at in handler.start..handler.end {
                match (shallow(at, handler.stack_depth), open) {
                    (false, None) => open = Some(at),
                    (true, Some(start)) => {
                        out.push(Handler {
                            start,
                            end: at,
                            ..handler
                        });
                        open = None;
                    }
                    _ => {}
                }
            }
            if let Some(start) = open {
                out.push(Handler {
                    start,
                    end: handler.end,
                    ..handler
                });
            }
        }
        out
    };
    let mut seed = 0x9e37_79b9_u32;
    let mut next = |below: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed % below
    };
    for _ in 0..2000 {
        let len = 1 + next(60);
        let depths: Vec<Option<u32>> = (0..len).map(|_| (next(6) != 0).then(|| next(5))).collect();
        let handlers: Vec<Handler> = (0..next(6))
            .map(|priority| {
                let start = next(len + 1);
                Handler {
                    start,
                    end: start + next(len + 1 - start),
                    catch: 1000 + priority,
                    priority,
                    stack_depth: next(5),
                    scope_depth: next(3),
                }
            })
            .collect();
        let parts = |list: &[Handler]| -> Vec<(u32, u32, u32, u32, u32, u32)> {
            list.iter()
                .map(|h| {
                    (
                        h.start,
                        h.end,
                        h.catch,
                        h.priority,
                        h.stack_depth,
                        h.scope_depth,
                    )
                })
                .collect()
        };
        let reference = walked(&handlers, &depths);
        let searched =
            super::compiler::trimmed(&handlers, &depths).unwrap_or_else(|| handlers.clone());
        assert_eq!(
            parts(&searched),
            parts(&reference),
            "{handlers:?} over {depths:?}"
        );
    }
}

#[test]
fn stack_trim_preserves_logical_priority_in_equal_and_unequal_fragments() {
    use crate::bytecode::{CodeFlags, Handler};
    use crate::heap::string::StringId;
    let mut ctx = super::FunctionCtx::new(
        StringId::from_raw(0),
        StringId::from_raw(0),
        CodeFlags::empty(),
    );
    let outer = Handler {
        start: 0,
        end: 8,
        catch: 30,
        priority: 0,
        stack_depth: 1,
        scope_depth: 0,
    };
    let inner = Handler {
        catch: 40,
        priority: 1,
        stack_depth: 2,
        ..outer
    };
    // Existing finally cuts leave equal early fragments and unequal late ones.
    ctx.code.handlers = vec![
        outer,
        inner,
        Handler {
            start: 12,
            end: 24,
            ..outer
        },
        Handler {
            start: 12,
            end: 22,
            ..inner
        },
    ];
    let mut depths = vec![Some(2); 24];
    depths[3..6].fill(Some(0));
    depths[15..19].fill(Some(1));
    ctx.trim_handlers(&depths);
    for handler in &ctx.code.handlers {
        assert_eq!(
            (handler.catch, handler.stack_depth, handler.scope_depth),
            if handler.priority == 0 {
                (30, 1, 0)
            } else {
                (40, 2, 0)
            }
        );
    }
    let count = ctx.code.handlers.len();
    for _ in 0..count {
        ctx.code.handlers.rotate_left(1);
        assert_eq!(
            ctx.code.handler_at(1).map(|handler| handler.catch),
            Some(40)
        );
        assert!(ctx.code.handler_at(4).is_none());
        assert_eq!(
            ctx.code.handler_at(7).map(|handler| handler.catch),
            Some(40)
        );
        assert_eq!(
            ctx.code.handler_at(13).map(|handler| handler.catch),
            Some(40)
        );
        assert_eq!(
            ctx.code.handler_at(17).map(|handler| handler.catch),
            Some(30)
        );
        assert_eq!(
            ctx.code.handler_at(20).map(|handler| handler.catch),
            Some(40)
        );
        assert_eq!(
            ctx.code.handler_at(23).map(|handler| handler.catch),
            Some(30)
        );
    }
}

#[test]
fn split_finally_regions_preserve_catch_priority_after_early_returns() {
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        if mode == 2 {
            engine.stress_jit(1);
        }
        engine.eval(r"
            function f(a) {
                var before = arguments[0]; arguments[0] += 1;
                try { switch (a) { case 2: return before + 10; case 4: throw a; default: return a; } }
                catch (e) { return e + 20; }
                finally { globalThis.finished += 1; }
            }
        ").unwrap();
        for round in 0..64 {
            let actual = engine
                .eval_to_string("finished = 0; [f(1), f(3), f(8), finished].join('|')")
                .unwrap();
            assert_eq!(actual, "'11|24|9|3'", "mode {mode}, round {round}");
        }
        let actual = engine.eval_to_string(r"
            var log = [];
            function nested(v) {
                try {
                    try { switch (v) { case 0: return 'early'; case 1: throw 'inner'; default: throw 'tail'; } }
                    catch (e) { log.push('inner:' + e); if (v === 1) return 'caught'; throw 'caught:' + e; }
                    finally { log.push('inner-finally'); }
                } catch (e) { log.push('outer:' + e); return 'outer'; }
                finally { log.push('outer-finally'); }
            }
            function override() { try { try { return 1; } finally { throw 'fin'; } } catch (e) { return e; } }
            [nested(0), nested(1), nested(2), override(), log.join(',')].join('|')
        ").unwrap();
        assert_eq!(
            actual,
            "'early|caught|outer|fin|inner-finally,outer-finally,inner:inner,inner-finally,outer-finally,inner:tail,inner-finally,outer:caught:tail,outer-finally'",
            "mode {mode}"
        );
    }
}

#[test]
fn independent_functions_release_parent_scopes_without_losing_real_captures() {
    use crate::bytecode::CodeFlags;
    use crate::function::FunctionKind;
    use crate::heap::object::{ObjectData, ObjectId};
    for interpreted in [false, true] {
        let mut engine = Engine::new();
        // The ballast is asked for after one minor collection, but under `ROCKJUMPER_GC_STRESS` it
        // may already be old, which only a major one frees.
        if engine.stressing_gc() {
            return;
        }
        engine.set_compiling(!interpreted);
        engine.stress_jit(1);
        // What a body's compile proves is what is asked, of closures made after it, a closure of a
        // body not compiled yet keeps its scope.
        engine.set_lazy_compile(false);
        engine
            .eval(
                r"
            globalThis.detached = (function factory() {
                let ballast = {stamp: 71};
                globalThis.ballastRef = new WeakRef(ballast);
                function forcesScope() { return ballast; }
                return function isolated(value) { return value + 1; };
            })();
            globalThis.detachedArrow = (function factory() {
                let ballast = {stamp: 73};
                globalThis.arrowBallastRef = new WeakRef(ballast);
                function make() {
                    if (ballast.stamp !== 73) throw new Error('ballast');
                    return value => value + 2;
                }
                return make();
            })();
            globalThis.scopeCases = (function (outer) {
                return [
                    function own(value) { arguments[0]++; return value; },
                    function captured() { return outer; },
                    function transitive() { return function () { return outer; }; },
                    function defaults(value = outer) { return value; },
                    function dynamic() { return eval('outer'); },
                    () => outer,
                    function ownDefault(value = 13) { var value; return value; }
                ];
            })(11);
        ",
            )
            .unwrap();
        engine.collect();
        assert_eq!(
            engine
                .eval_to_string("ballastRef.deref() === undefined")
                .unwrap(),
            "true"
        );
        assert_eq!(
            engine
                .eval_to_string("arrowBallastRef.deref() === undefined")
                .unwrap(),
            "true"
        );
        let isolated = engine.eval("detached").unwrap();
        let ObjectData::Function { state, scope, .. } = *engine
            .objects
            .get(ObjectId::from_raw(isolated.as_handle()))
            .data()
        else {
            panic!("function")
        };
        let FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
            panic!("JS")
        };
        assert!(scope.is_none());
        assert!(
            engine
                .codes
                .get(code)
                .flags
                .contains(CodeFlags::INDEPENDENT_SCOPE)
        );
        let arrow = engine.eval("detachedArrow").unwrap();
        let ObjectData::Function { state, scope, .. } = *engine
            .objects
            .get(ObjectId::from_raw(arrow.as_handle()))
            .data()
        else {
            panic!("arrow")
        };
        let state = engine.functions.get(state);
        let FunctionKind::Js { code, home } = state.kind else {
            panic!("JS")
        };
        // An arrow that takes nothing from where it was made keeps nothing of it, no scope, no
        // home.
        assert!(scope.is_none() && home.is_none());
        assert!(
            engine
                .codes
                .get(code)
                .flags
                .contains(CodeFlags::INDEPENDENT_SCOPE)
        );
        for round in 0..640 {
            let actual = engine.eval_to_string(
                "[detached(3), scopeCases[0](5), scopeCases[1](), scopeCases[2]()(), scopeCases[3](), scopeCases[4](), scopeCases[5](), scopeCases[6]()].join(',')"
            ).unwrap();
            assert_eq!(actual, "'4,6,11,11,11,11,11,13'", "round {round}");
        }
        engine.collect();
        assert_eq!(engine.eval_to_string("detached('x')").unwrap(), "'x1'");
        assert_eq!(engine.eval_to_string("detachedArrow('x')").unwrap(), "'x2'");
        if !interpreted {
            assert!(engine.jit_counters().entered > 0);
        }
    }
}

#[test]
fn arrow_context_dependencies_survive_collection_and_suspension() {
    for interpreted in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(!interpreted);
        engine.stress_jit(1);
        engine.stress_gc(17);
        engine
            .eval(include_str!("../../tests/data/arrow-context.js"))
            .unwrap();
        engine.collect();
        assert_eq!(engine.eval_to_string(
            "for (var round = 0; round < 640; round++) checkArrowContexts(); checkArrowContexts()"
        ).unwrap(), "'arrow contexts ok'");
    }
}

#[test]
#[cfg_attr(miri, ignore = "Miri runs no generated code")]
fn free_name_captures_survive_frames_collection_and_compiled_calls() {
    for interpreted in [false, true] {
        for collecting in [false, true] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            if collecting {
                engine.stress_gc(1);
            }
            engine
                .eval(include_str!("../../tests/data/capture-free.js"))
                .unwrap();
            engine.collect();
            let result = engine
                .eval_to_string(
                    "for (var round = 0; round < 320; ++round) captureScopeChecks(); captureScopeChecks()",
                )
                .unwrap();
            assert_eq!(result, "'capture scopes ok'");
            if !interpreted {
                assert!(engine.jit_counters().entered > 0);
            }
        }
    }
}

#[test]
fn bigint_literals_survive_collection_before_nested_code_runs() {
    let mut engine = Engine::new();
    engine.stress_gc(1);
    engine
        .eval_to_string(
            r"
        globalThis.literals = () => [0x123456789abcdef0123456789n, 0b1010n, 0o71n, 1_000_000_001n];
        globalThis.later = () => () => 0xabcden;
        'ready';
    ",
        )
        .unwrap();
    engine.collect();
    let result = engine
        .eval_to_string(
            r"
        const expected = BigInt('0x123456789abcdef0123456789');
        for (let i = 0; i < 12; i++) {
            const values = literals();
            if (values[0] !== expected || values[1] !== 10n || values[2] !== 57n || values[3] !== 1000000001n)
                throw new Error('literal value changed');
            values[0] += 1n;
            if (literals()[0] !== expected) throw new Error('shared primitive was mutated');
            if (later()() !== 703710n) throw new Error('unreached nested literal was lost');
        }
        if (new Function('return 0xff_ffn;')() !== 65535n || eval('0o77n') !== 63n)
            throw new Error('dynamic code lost its literal');
        if (({0xffn: 'hex', 1_000n: 'separated'})[255] !== 'hex') throw new Error('literal property key');
        if (-0n !== 0n || -literals()[2] !== -57n) throw new Error('literal sign');
        'ok';
    ",
        )
        .unwrap();
    assert_eq!(result, "'ok'");
}

#[test]
fn bigint_literal_storage_is_reclaimed_with_its_code() {
    let mut engine = Engine::new();
    // The literal is the compiled body's constant, which a body not compiled yet has none of.
    engine.set_lazy_compile(false);
    engine.collect_major();
    let before = engine.bigints.len();
    engine
        .eval_to_string("globalThis.keepLiteral = () => 123456789012345678901234567890n; 0")
        .unwrap();
    engine.collect_major();
    assert_eq!(engine.bigints.len(), before + 1);
    engine.eval_to_string("keepLiteral = null; 0").unwrap();
    engine.collect_major();
    assert_eq!(engine.bigints.len(), before);
}

#[test]
fn primitive_field_values_survive_the_defining_script_and_collection() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    engine.stress_gc(1);
    engine
        .eval(
            r"
        globalThis.Keep = class {
            #big = 123456789012345678901234567890n;
            #text = 'a\uD800b\uDC00c';
            value = 123456789012345678901234567890n;
            text = 'a\uD800b\uDC00c';
            read() { return [this.#big, this.#text]; }
            change() { this.#big += 1n; this.#text += '!'; }
        };
        0
    ",
        )
        .unwrap();
    engine.collect_major();
    let result = engine
        .eval_to_string(
            r"
        for (var i = 0; i < 40; i++) {
            var a = new Keep(), b = new Keep();
            a.change();
            a.value += 1n;
            if (a.read()[0] !== b.read()[0] + 1n || a.value !== b.value + 1n ||
                b.read()[0] !== 123456789012345678901234567890n ||
                b.read()[1] !== b.text || a.read()[1] !== b.text + '!' ||
                b.text.charCodeAt(1) !== 0xD800 || b.text.charCodeAt(3) !== 0xDC00)
                throw new Error('class literal storage changed');
        }
        'ok'
    ",
        )
        .unwrap();
    assert_eq!(result, "'ok'");
}

#[test]
fn function_source_preserves_byte_spans_comments_and_unicode_after_collection() {
    let cases = [
        (
            "(function alpha(a) /* comment */ {\r\n return a + 1;\r\n})",
            "function alpha(a) /* comment */ {\r\n return a + 1;\r\n}",
        ),
        ("((a) => /* kept */ a + 1)", "(a) => /* kept */ a + 1"),
        (
            "(function* generate() { yield 'é😀'; })",
            "function* generate() { yield 'é😀'; }",
        ),
        (
            "(async function later() { return 1; })",
            "async function later() { return 1; }",
        ),
        (
            "({méthode(x) { return x; }}).méthode",
            "méthode(x) { return x; }",
        ),
        (
            "Object.getOwnPropertyDescriptor({get x() { return 1; }}, 'x').get",
            "get x() { return 1; }",
        ),
        (
            "(class Explicit { constructor(x) { this.x = x; } method() {} })",
            "class Explicit { constructor(x) { this.x = x; } method() {} }",
        ),
        (
            "(class Implicit { method() {} })",
            "class Implicit { method() {} }",
        ),
    ];
    for prefix in ["/* ascii */\n", "/* é */\n", "/* 😀\u{2028} */\n"] {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine.stress_gc(1);
        for (expression, expected) in cases {
            engine
                .eval(&format!("{prefix}globalThis.subject = {expression}; 0"))
                .unwrap();
            for _ in 0..3 {
                engine.collect_major();
                let text = engine
                    .eval("Function.prototype.toString.call(subject)")
                    .unwrap();
                assert_eq!(engine.to_rust_string(text).unwrap(), expected);
            }
        }
    }
}

#[test]
fn function_source_cache_is_shared_rooted_and_reclaimed_with_its_body() {
    use crate::function::FunctionKind;
    use crate::heap::object::{ObjectData, ObjectId};

    let mut engine = Engine::new();
    engine.set_compiling(false);
    // The requested function is a tiny fraction of this source. Retaining its text must not
    // require an eager copy of the bundle on every call or one copy per captured closure.
    let source = format!(
        "/*{}*/\nfunction make() {{ return function shared(x) {{ return x + 1; }}; }}\n\
        globalThis.a = make(); globalThis.b = make(); a",
        "padding ".repeat(4096)
    );
    let function = engine.eval(&source).unwrap();
    let ObjectData::Function { state, .. } = *engine
        .objects
        .get(ObjectId::from_raw(function.as_handle()))
        .data()
    else {
        panic!("function")
    };
    let FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
        panic!("JS body")
    };
    assert!(
        engine.codes.get(code).source_text.get().is_none(),
        "source extraction must be lazy"
    );
    let cached = engine
        .source_text_of(ObjectId::from_raw(function.as_handle()))
        .unwrap();
    assert_eq!(
        engine.strings.to_rust_string(cached),
        "function shared(x) { return x + 1; }"
    );
    engine.eval("a = null; 0").unwrap();
    engine.collect_major();
    assert!(
        engine.strings.is_live(cached),
        "the other closure still owns this body's source"
    );
    let other = engine.eval("b").unwrap();
    assert_eq!(
        engine.source_text_of(ObjectId::from_raw(other.as_handle())),
        Some(cached)
    );
    engine.eval("b = null; make = null; 0").unwrap();
    engine.collect_major();
    assert!(
        !engine.strings.is_live(cached),
        "a source cache must not keep a dead body alive"
    );
}

/// The instructions of a script's first function, where these tests put their code.
fn instructions(source: &str) -> Vec<Instr> {
    let mut engine = Engine::new();
    let parsed = rockjumper_syntax::parse_script(source.as_bytes(), &mut engine.interner);
    assert!(parsed.errors.is_empty(), "{source} did not parse");
    let script = super::compile_script_whole(&mut engine, parsed.ast, source.as_bytes())
        .expect("this program compiles");
    let body = std::rc::Rc::clone(engine.codes.get(script));
    let nested = body
        .constants
        .iter()
        .find_map(|constant| match constant {
            crate::bytecode::Constant::Function(id) => Some(*id),
            _ => None,
        })
        .expect("the script defines a function");
    engine.codes.get(nested).instrs.clone()
}

#[test]
fn a_property_sites_line_names_its_key_before_it_runs() {
    let mut engine = Engine::new();
    // Called until it has its lines (`Code::FEED_AT`), on a path that does not reach the read.
    let source = "function f(o) { if (o) return o.pos; } for (let i = 0; i < 8; i++) f(0);";
    engine.eval(source).expect("it runs");
    let function = engine.eval("f").expect("f");
    let code = engine.code_of_function(function).expect("a body");
    let pos = engine.key("pos");
    let named = |engine: &Engine, code| {
        engine
            .codes
            .get(code)
            .caches
            .iter()
            .any(|line| line.get().key == pos)
    };
    assert!(named(&engine, code), "named before f ever ran");
    let realm = engine.create_realm_handle();
    let copied = engine.in_realm(realm.index(), |engine| {
        engine.eval(source).expect("it runs");
        let function = engine.eval("f").expect("f");
        engine.code_of_function(function).expect("a body")
    });
    assert_ne!(code, copied);
    assert!(named(&engine, copied), "and in another realm's copy");
}

// A sloppy body's `apply` of its `arguments` hands the caller's words on where the program writes
// none of its parameters, and makes the object where one is written, inside a closure, by a name
// another function shares, or where an `eval` could.
#[test]
fn a_sloppy_apply_of_arguments_forwards_only_while_no_parameter_is_written() {
    let forwards = |source: &str| {
        instructions(source)
            .iter()
            .any(|op| matches!(op, Instr::CallArguments | Instr::ReflectArguments))
    };
    assert!(forwards(
        "function f(p, q) { return g.apply(this, arguments); }"
    ));
    assert!(forwards(
        "function f(p) { return Reflect.apply(g, this, arguments); }"
    ));
    assert!(forwards(
        "function f(p) { arguments[0] = 1; return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { p = 1; return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { (function () { p++; }); return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { return g.apply(this, arguments); } function h(p) { [p] = [1]; }"
    ));
    assert!(!forwards(
        "function f(p) { eval(''); return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p, arguments) { return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { function p() {} return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { var p = 1; return g.apply(this, arguments); }"
    ));
    assert!(!forwards(
        "function f(p) { for (var p in {}) {} return g.apply(this, arguments); }"
    ));
    assert!(forwards(
        "function f(p) { { function p() {} } return g.apply(this, arguments); }"
    ));
}

#[test]
#[cfg_attr(miri, ignore = "Miri runs no generated code")]
fn earlier_script_lexicals_do_not_force_parameter_aliases() {
    use crate::function::FunctionKind;
    use crate::heap::object::{ObjectData, ObjectId};
    use crate::value::Value;

    for interpreted in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(!interpreted);
        engine.stress_jit(1);
        engine.eval("let earlierScale = 3;").unwrap();
        let callee = engine
            .eval("function scaled(value) { value += earlierScale; return value; } scaled")
            .unwrap();
        let ObjectData::Function { state, .. } = *engine
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        else {
            panic!("function")
        };
        let FunctionKind::Js { code, .. } = engine.functions.get(state).kind else {
            panic!("JS body")
        };
        let body = engine.codes.get(code);
        assert!(
            body.mapped_params.is_empty(),
            "global names cannot expose local arguments"
        );
        assert!(
            !body
                .instrs
                .iter()
                .any(|op| matches!(op, Instr::PushScope(_))),
            "{body:?}"
        );

        // Call from Rust so the compiled-call evidence must belong to this parameterized body.
        for n in 0..640 {
            assert_eq!(
                engine
                    .call(callee, Value::UNDEFINED, &[Value::int(n)])
                    .unwrap(),
                Value::int(n + 3)
            );
        }
        if !interpreted {
            assert!(
                engine.jit_counters().entered > 0,
                "the cross-script function never reached the JIT"
            );
        }
        engine.eval("earlierScale = 5;").unwrap();
        engine.collect_major();
        assert_eq!(engine.eval_to_string("scaled(10)").unwrap(), "15");
        assert_eq!(engine.eval_to_string("scaled('x')").unwrap(), "'x5'");
        assert_eq!(
            engine
                .eval_to_string("scaled({valueOf() { earlierScale = 9; return 7; }})")
                .unwrap(),
            "12"
        );
        assert_eq!(engine.eval_to_string("scaled(1)").unwrap(), "10");
    }
}

#[test]
fn arguments_aliases_survive_direct_eval_and_escaping_arrows_across_scripts() {
    let source = r"
        function mapped(a) { a = 7; arguments[0]++; return a; }
        function duplicate(a, a) { arguments[0] = 8; a = 9; return arguments[0] + arguments[1]; }
        function strict(a) { 'use strict'; a = 7; return arguments[0]; }
        function defaulted(a = 1) { a = 7; return arguments[0]; }
        function direct(a) { eval('arguments[0] = 11'); return a; }
        function arrow(a) { var get = () => arguments[0]; a = 13; return get; }
        function indirectName(a) { var get = () => eval('arguments[0]'); a = 17; return get; }
        function nestedEval(a) {
            var update = () => () => eval('arguments[0] = 19');
            update()();
            return a;
        }
        function withObject(a, o) { with (o) { a = 23; return arguments[0]; } }
        function observes() {
            return [mapped(1), duplicate(1, 2), strict(2), defaulted(3), direct(4),
                    arrow(5)(), indirectName(6)(), nestedEval(7), withObject(8, {})].join(',');
        }
        var escaped = indirectName(20);
        for (var iteration = 0; iteration < 40; iteration++) {
            if (observes() !== '8,17,2,3,11,13,17,19,23') throw new Error(observes());
        }
        escaped();
    ";
    for earlier in [false, true] {
        for mode in 0..4 {
            let mut engine = Engine::new();
            engine.set_compiling(mode != 1);
            if mode == 2 {
                engine.stress_gc(1);
                engine.stress_jit(1);
            }
            if mode == 3 {
                engine.stress_jit(1);
            }
            if earlier {
                engine.eval("const earlierLexical = 1;").unwrap();
            }
            assert_eq!(
                engine.eval_to_string(source).unwrap(),
                "17",
                "earlier={earlier}, mode={mode}"
            );
            engine.collect();
            assert_eq!(engine.eval_to_string("escaped()").unwrap(), "17");
        }
    }
}

#[test]
fn step_local_keeps_fitting_integers_and_preserves_widening_and_coercion() {
    use crate::value::Value;

    const SOURCE: &str =
        "function stepLocalOnly(value, up) { if (up) value++; else value--; return value; }";
    let code = instructions(SOURCE);
    assert_eq!(
        code.iter()
            .filter(|op| matches!(op, Instr::StepLocal { up: 1, .. }))
            .count(),
        1,
        "{code:?}"
    );
    assert_eq!(
        code.iter()
            .filter(|op| matches!(op, Instr::StepLocal { up: 0, .. }))
            .count(),
        1,
        "{code:?}"
    );
    let mut engine = Engine::new();
    engine.set_compiling(false);
    engine.stress_gc(1);
    let global = engine.realm.global;
    engine.method(global, "gc", 0, |engine, _, _| {
        engine.collect();
        Ok(Value::UNDEFINED)
    });
    engine.eval(SOURCE).unwrap();
    // The global declaration roots this callee across every collecting call entry.
    let callee = engine.eval("stepLocalOnly").unwrap();
    let int = Value::int;
    let double = Value::double;
    let cases = [
        (int(0), int(1), int(-1)),
        (int(-1), int(0), int(-2)),
        (int(1), int(2), int(0)),
        (int(i32::MAX - 1), int(i32::MAX), int(i32::MAX - 2)),
        (int(i32::MIN + 1), int(i32::MIN + 2), int(i32::MIN)),
        (int(i32::MAX), double(2_147_483_648.0), int(i32::MAX - 1)),
        (int(i32::MIN), int(i32::MIN + 1), double(-2_147_483_649.0)),
        (
            double(2_147_483_648.0),
            double(2_147_483_649.0),
            int(i32::MAX),
        ),
        (
            double(-2_147_483_649.0),
            int(i32::MIN),
            double(-2_147_483_650.0),
        ),
        // These integral doubles deliberately bypass Value::number canonicalization.
        (double(41.0), int(42), int(40)),
        (double(0.0), int(1), int(-1)),
        (double(-0.0), int(1), int(-1)),
        (double(1.5), double(2.5), double(0.5)),
        (double(-1.5), double(-0.5), double(-2.5)),
        (double(f64::NAN), double(f64::NAN), double(f64::NAN)),
        (
            double(f64::INFINITY),
            double(f64::INFINITY),
            double(f64::INFINITY),
        ),
        (
            double(f64::NEG_INFINITY),
            double(f64::NEG_INFINITY),
            double(f64::NEG_INFINITY),
        ),
        (
            double(9_007_199_254_740_992.0),
            double(9_007_199_254_740_992.0),
            double(9_007_199_254_740_991.0),
        ),
    ];
    let stack = engine.stack_top;
    let frames = engine.frames.len();
    let roots = engine.roots.len();
    for (input, increased, decreased) in cases {
        for (up, expected) in [(true, increased), (false, decreased)] {
            let result = engine
                .call(callee, Value::UNDEFINED, &[input, Value::bool(up)])
                .unwrap();
            // Exact Values also check +0, canonical NaN, widening, and fitting result tags.
            assert_eq!(result, expected, "{input:?}, up={up}");
            assert_eq!(
                (engine.stack_top, engine.frames.len(), engine.roots.len()),
                (stack, frames, roots)
            );
            assert_eq!(engine.realm.global, global);
        }
    }
    let fallback = engine.eval_to_string(r"
function check(ok, message) { if (!ok) throw new Error(message); }
var seen = [];
check(stepLocalOnly({valueOf() { seen.push('number'); gc(); return 5; }}, true) === 6, 'object Number');
check(stepLocalOnly({[Symbol.toPrimitive](hint) { seen.push(hint); gc(); return 5n; }}, false) === 4n, 'object BigInt');
check(seen.join(',') === 'number,number', 'one conversion each');
check(stepLocalOnly('41', true) === 42, 'string');
check(stepLocalOnly(7n, true) === 8n && stepLocalOnly(7n, false) === 6n, 'primitive BigInt');
try { stepLocalOnly(Symbol('bad'), true); throw new Error('missing Symbol error'); }
catch (error) { check(error instanceof TypeError, 'Symbol TypeError'); }
var marker = {};
function throwingLocal(value) {
    var original = value;
    try { value++; throw new Error('missing conversion throw'); }
    catch (error) { gc(); check(value === original && error === marker, 'throw preserves local and identity'); }
}
throwingLocal({valueOf() { gc(); throw marker; }});
// Prefix and postfix expressions with used results retain their original result rules.
function usedResults() {
    var x = 2147483647;
    var old = x++;
    var restored = --x;
    return old === 2147483647 && restored === 2147483647 && x === 2147483647;
}
check(usedResults(), 'used update values');
'ok';
").unwrap();
    assert_eq!(fallback, "'ok'");
    assert_eq!(
        (
            engine.jit_counters().entered,
            engine.jit_counters().loop_entries
        ),
        (0, 0)
    );
    assert_eq!(
        (engine.stack_top, engine.frames.len(), engine.roots.len()),
        (stack, frames, roots)
    );
    assert_eq!(engine.realm.global, global);
}

#[test]
fn a_power_of_two_numbers_written_in_the_source_is_worked_out_once() {
    let instrs =
        instructions("function f(b) { return b[0] * 2 ** 8 + b[1] * 2 ** 0.5 + 10 ** 21; }");
    assert!(
        !instrs.iter().any(|instr| matches!(instr, Instr::Pow)),
        "no power is left to work out: {instrs:?}"
    );
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r#"const folded = [2 ** 8, 2 ** 0.5, 0 ** -1, 1 ** 1e400, 2 ** -1074, 10 ** 21, 0 ** 0,
    1.5 ** 2.5, 4 ** 0.5, 1e400 ** -0.5, 0.5 ** 1e400];
const pairs = [[2, 8], [2, 0.5], [0, -1], [1, 1e400], [2, -1074], [10, 21], [0, 0], [1.5, 2.5],
    [4, 0.5], [1e400, -0.5], [0.5, 1e400]];
const worked = pairs.map(([x, y]) => x ** y);
folded.every((value, i) => Object.is(value, worked[i])) + " " + folded[3] + " " + folded[2]"#,
        )
        .expect("the program completes");
    assert_eq!(answer.trim_matches(['"', '\'']), "true NaN Infinity");
}

#[test]
fn a_key_written_as_a_string_is_read_as_the_name_it_spells() {
    let keyed = |instrs: &[Instr]| {
        instrs
            .iter()
            .filter(|instr| matches!(instr, Instr::GetElem | Instr::SetElem | Instr::SetElemDrop))
            .count()
    };
    let named = instructions("function f(o) { o['p1'] = 1; o['p 1'] += o['q']; o[''] = 2; }");
    assert_eq!(keyed(&named), 0, "every key is a name: {named:?}");
    let numbers = instructions("function f(o) { o['0'] = 1; o['1.5'] = 2; o['NaN'] = 3; }");
    assert_eq!(
        keyed(&numbers),
        3,
        "a key starting as a number stays: {numbers:?}"
    );
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(include_str!("../../tests/data/string-member-keys.js"))
        .expect("the program completes");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "1|getter|2|empty|nan|zero-one|1|true|7|set|true|false|7|8|proto-x|undefined|undefined|2|\
         undefined|A.m+B|7|undefined|3|3|s|6|6|Cannot assign to read only property 'k' of object \
         '#<Object>'|Cannot read properties of undefined (reading 'p1')|string:p1|string:0|ab1|7|2"
    );
}

#[test]
fn a_store_is_folded_into_what_it_stores() {
    let instrs = instructions("function f(a, b) { var c = a + b; return c; }");
    assert!(
        instrs
            .iter()
            .any(|instr| matches!(instr, Instr::AddLocalsToLocal { .. })),
        "the add and the store are one instruction: {instrs:?}"
    );
    assert!(
        !instrs
            .iter()
            .any(|instr| matches!(instr, Instr::AddLocals { .. })),
        "the two-instruction form is gone: {instrs:?}"
    );
}

#[test]
fn compound_statements_reach_the_existing_arithmetic_store() {
    let instrs = instructions("function f(a, b) { var sum = a; sum += b; return sum; }");
    assert!(
        instrs
            .iter()
            .any(|instr| matches!(instr, Instr::AddLocalsToLocal { .. })),
        "{instrs:?}"
    );
    assert!(
        !instrs
            .iter()
            .any(|instr| matches!(instr, Instr::Dup | Instr::StoreLocal(_))),
        "{instrs:?}"
    );
}

#[test]
fn compound_expressions_keep_their_result_without_a_stack_copy() {
    let instrs = instructions("function f(a, b) { return (a += b); }");
    assert!(
        instrs
            .iter()
            .any(|instr| matches!(instr, Instr::StoreLocal(_))),
        "{instrs:?}"
    );
    assert!(
        !instrs.iter().any(|instr| matches!(instr, Instr::Dup)),
        "{instrs:?}"
    );
}

#[test]
fn a_store_something_jumps_to_is_left_alone() {
    // Both arms of the conditional end at the store, so folding it into the second arm would make
    // the first jump straight past it.
    let instrs = instructions("function f(c, a, b) { var v = c ? a + 1 : b; return v; }");
    assert!(
        instrs
            .iter()
            .any(|instr| matches!(instr, Instr::SetLocal(_))),
        "the store is still its own instruction: {instrs:?}"
    );
}

#[test]
fn folding_moves_the_jumps_with_it() {
    // A loop whose body folds, the jump back has to land on the body and not one past it.
    let instrs = instructions(
        "function f(n) { var t = 0; for (var i = 0; i < n; i++) { t = t + i; } return t; }",
    );
    let landing = instrs
        .iter()
        .find_map(|instr| match instr {
            Instr::JumpIfLt(target) => Some(*target as usize),
            _ => None,
        })
        .expect("the loop tests with a jump");
    assert!(
        matches!(instrs[landing], Instr::AddLocalsToLocal { .. }),
        "the jump lands on the folded body: {instrs:?}"
    );
}

#[test]
fn folded_assignments_preserve_values_checks_and_exception_edges() {
    let source = r"
var seen = [];
var globalSum = 0;
function make() {
    var captured = 0;
    return function test(flag, value) {
        let scoped = 1;
        var local = 2;
        var result = (local += value) + (captured += value);
        scoped += value;
        globalSum += value;
        if (flag) {
            try { const fixed = 3; fixed += (seen.push('rhs'), 1); }
            catch (error) { seen.push(error.name); }
            finally { local += 4; }
        }
        return [local, captured, scoped, result].join(',');
    };
}
function tdz() {
    try { later += (seen.push('late'), 1); let later = 0; }
    catch (error) { return error.name; }
}
function nested(flag) {
    var total = 0;
    outer: for (var i = 0; i < 8; i++) {
        try { if (i === 3 && flag) break outer; if (i & 1) continue; total += i; }
        finally { total += 0.25; }
    }
    return total;
}
function choices(flag) {
    var a = 0;
    var value = flag ? (a += 2) : (a += 5);
    a ||= (seen.push('bad'), 7);
    return a + value;
}
var f = make();
for (var warm = 0; warm < 800; warm++) { f(false, 0.5); nested(false); choices(true); }
var first = f(true, 2);
var second = f(false, 'x');
[first, second, globalSum, tdz(), nested(true), nested(false), choices(false), seen.join(',')].join('|')
";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        let answer = engine
            .eval_to_string(source)
            .expect("the checked program completes");
        assert_eq!(
            answer.trim_matches('"'),
            "'8,402,3,406|2x,402x,1x,2x402x|402x|ReferenceError|3|14|10|rhs,TypeError'",
            "mode {mode}"
        );
        if mode != 0 {
            assert!(
                engine.jit_counters().entered > 0,
                "the test must reach compiled code"
            );
        }
    }
}

fn check_computed_reference(source: &str) {
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        let global = engine.realm.global;
        engine.method(global, "gc", 0, |engine, _, _| {
            engine.collect();
            Ok(crate::value::Value::UNDEFINED)
        });
        let answer = engine
            .eval_to_string(source)
            .expect("computed references preserve their effects");
        assert_eq!(answer, "'ok'", "mode {mode}");
    }
}

#[test]
fn computed_read_modify_write_converts_the_reference_key_once_in_bytecode() {
    let code = instructions(
        "function f(o, k, v) { o[k] += v; ++o[k]; o[k]--; o[k] &&= v; o[k] ||= v; return o[k] ??= v; }",
    );
    assert_eq!(
        code.iter()
            .filter(|op| matches!(op, Instr::ToPropertyKey))
            .count(),
        6,
        "{code:?}"
    );
    assert!(
        code.iter().any(|op| matches!(op, Instr::GetElem)),
        "{code:?}"
    );
    assert!(
        code.iter()
            .any(|op| matches!(op, Instr::SetElem | Instr::SetElemDrop)),
        "{code:?}"
    );
}

#[test]
fn computed_compound_assignment_reuses_the_key_across_rhs_effects_and_errors() {
    check_computed_reference(
        r"
function check(ok, message) { if (!ok) throw new Error(message); }
function exercise(failure) {
    var events = [], conversions = 0, stored, result;
    var property = Symbol('property'), marker = {};
    var target = {};
    Object.defineProperty(target, property, {
        get() {
            events.push('get');
            return { valueOf() { events.push('left'); gc(); if (failure === 'left') throw marker; return 7; } };
        },
        set(value) { events.push('set:' + value); stored = value; }
    });
    var key = { [Symbol.toPrimitive](hint) {
        events.push('key' + (++conversions) + ':' + hint);
        gc();
        check(conversions === 1, 'repeated key conversion');
        return property;
    } };
    function receiver() { events.push('base'); return target; }
    function index() { events.push('index'); return key; }
    function rhs() {
        events.push('rhs'); gc();
        key[Symbol.toPrimitive] = function() { throw new Error('write must use the saved key'); };
        // Rebinding both source variables must not change the already evaluated reference.
        target = {}; key = {};
        if (failure === 'rhs') throw marker;
        return { valueOf() { events.push('right'); gc(); if (failure === 'right') throw marker; return 3; } };
    }
    try { result = (receiver()[index()] %= rhs()); check(!failure, 'missing abrupt completion'); }
    catch (error) { check(failure && error === marker, 'wrong error'); }
    var expected = 'base,index,key1:string,get,rhs';
    if (failure !== 'rhs') expected += ',left';
    if (failure !== 'rhs' && failure !== 'left') expected += ',right';
    if (!failure) expected += ',set:1';
    check(events.join(',') === expected, events.join(','));
    check(conversions === 1, 'one conversion');
    check(failure ? stored === undefined : stored === 1 && result === 1, 'write/result');
}
exercise(''); exercise('rhs'); exercise('left'); exercise('right');
'ok';
",
    );
}

#[test]
fn computed_updates_keep_numeric_postfix_results_and_the_converted_key() {
    check_computed_reference(
        r"
function check(ok, message) { if (!ok) throw new Error(message); }
function exercise(kind, big) {
    var events = [], conversions = 0, stored, answer;
    var initial = big ? 5n : 5;
    var target = {
        get read() { events.push('get'); return { valueOf() { events.push('numeric'); gc(); return initial; } }; },
        set read(value) { events.push('set'); stored = value; }
    };
    var key = { [Symbol.toPrimitive]() { events.push('key' + (++conversions)); gc(); check(conversions === 1, 'repeated key conversion'); return 'read'; } };
    if (kind === 0) answer = ++target[key];
    if (kind === 1) answer = target[key]++;
    if (kind === 2) answer = --target[key];
    if (kind === 3) answer = target[key]--;
    if (kind === 4) ++target[key];
    if (kind === 5) target[key]++;
    if (kind === 6) --target[key];
    if (kind === 7) target[key]--;
    var step = big ? 1n : 1;
    var next = kind % 4 < 2 ? initial + step : initial - step;
    var expected = kind >= 4 ? undefined : kind % 2 ? initial : next;
    check(answer === expected && stored === next, 'update result ' + kind + ':' + big);
    check(events.join(',') === 'key1,get,numeric,set', events.join(','));
}
for (var kind = 0; kind < 8; kind++) { exercise(kind, false); exercise(kind, true); }
// ToNumeric accepts a BigInt produced by ToPrimitive, unary plus must still reject it.
var numericCalls = 0;
var boxed = { valueOf() { numericCalls++; gc(); return 5n; } };
try { +boxed; throw new Error('unary plus accepted object-to-BigInt'); }
catch (error) { check(error instanceof TypeError && numericCalls === 1, 'unary plus conversion'); }
'ok';
",
    );
}

#[test]
fn computed_logical_assignment_reuses_the_key_and_skips_rhs_on_short_circuit() {
    check_computed_reference(
        r"
function check(ok, message) { if (!ok) throw new Error(message); }
function exercise(kind, initial, writes) {
    var events = [], conversions = 0, stored, result;
    var replacement = {};
    var target = {
        get read() { events.push('get'); return initial; },
        set read(value) { events.push('set'); stored = value; }
    };
    var key = { [Symbol.toPrimitive]() { events.push('key' + (++conversions)); gc(); check(conversions === 1, 'repeated key conversion'); return 'read'; } };
    function receiver() { events.push('base'); return target; }
    function index() { events.push('index'); return key; }
    function rhs() {
        events.push('rhs'); gc();
        key[Symbol.toPrimitive] = function() { throw new Error('write must use the saved key'); };
        target = {}; key = {};
        return replacement;
    }
    if (kind === 0) result = (receiver()[index()] &&= rhs());
    if (kind === 1) result = (receiver()[index()] ||= rhs());
    if (kind === 2) result = (receiver()[index()] ??= rhs());
    var expected = 'base,index,key1,get' + (writes ? ',rhs,set' : '');
    check(events.join(',') === expected, events.join(','));
    check(result === (writes ? replacement : initial), 'logical result');
    check(writes ? stored === replacement : stored === undefined, 'logical write');
}
exercise(0, 0, false); exercise(0, 1, true);
exercise(1, 0, true); exercise(1, 1, false);
exercise(2, null, true); exercise(2, undefined, true); exercise(2, 0, false);
'ok';
",
    );
}

#[test]
fn a_member_logical_assignment_keeps_the_tracked_depth_on_its_short_circuit_path() {
    // The short-circuit path after an assignment's own jump is tracked from the depth the code has,
    // or a `return` out of a `switch` would panic.
    check_computed_reference(
        r"
function check(ok, message) { if (!ok) throw new Error(message); }
class B { get y() { return this._y; } set y(v) { this._y = v; } }
class C extends B {
    #x;
    constructor(x) { super(); this.#x = x; this._y = x; }
    own(e) { switch (e) { case 1: return this.#x ??= 2; } }
    up(e) { switch (e) { case 1: return super.y ||= 3; } }
}
function dot(o, e) { switch (e) { case 1: return o.x ??= 2; } }
function key(o, k, e) { switch (e) { case 1: return o[k] &&= 4; } }
function after(o, e) { switch (e) { case 1: o.x ||= 5; return o.x; } }
function loop(o) {
    var n = 0;
    for (const q of [1, 2, 3]) { o.x ??= q; try { throw q; } catch { n += q; } }
    return n + ',' + o.x;
}
check(dot({}, 1) === 2 && dot({ x: 7 }, 1) === 7, 'dot');
check(key({ a: 1 }, 'a', 1) === 4 && key({ a: 0 }, 'a', 1) === 0, 'key');
check(after({}, 1) === 5 && after({ x: 6 }, 1) === 6, 'after');
check(new C(undefined).own(1) === 2 && new C(8).own(1) === 8, 'private');
check(new C(0).up(1) === 3 && new C(9).up(1) === 9, 'super');
check(loop({}) === '6,1' && loop({ x: 0 }) === '6,0', 'loop');
'ok';
",
    );
}

#[test]
fn super_assignments_keep_the_receiver_and_converted_key_across_read_and_write() {
    check_computed_reference(
        r"
function check(ok, message) { if (!ok) throw new Error(message); }
var events = [], conversions, initial, stored, instance;
class Parent {}
Object.defineProperties(Parent.prototype, {
    read: {
        get() { check(this === instance, 'read receiver'); events.push('get'); return initial; },
        set(value) { check(this === instance, 'write receiver'); events.push('set'); stored = value; }
    },
    named: {
        get() { check(this === instance, 'named read receiver'); events.push('get'); return initial; },
        set(value) { check(this === instance, 'named write receiver'); events.push('set'); stored = value; }
    }
});
class Child extends Parent {
    compound(key, rhs) { return super[key] += rhs(); }
    postfix(key) { return super[key]++; }
    prefix(key) { return --super[key]; }
    and(key, rhs) { return super[key] &&= rhs(); }
    or(key, rhs) { return super[key] ||= rhs(); }
    nullish(key, rhs) { return super[key] ??= rhs(); }
    named(rhs) { return super.named ||= rhs(); }
}
instance = new Child();
var originalBase = Parent.prototype;
var alienBase = { get read() { throw new Error('base changed during conversion'); }, set read(value) { throw new Error('write base changed'); } };
function exercise(method, value, writes, expectedResult) {
    events = []; conversions = 0; stored = undefined; initial = value;
    var key = { [Symbol.toPrimitive]() {
        events.push('key' + (++conversions));
        check(conversions === 1, 'repeated key conversion');
        // The base has already been captured before key conversion starts.
        Object.setPrototypeOf(Child.prototype, alienBase);
        gc(); return 'read';
    } };
    function rhs() { events.push('rhs'); gc(); return 3; }
    var result = instance[method](key, rhs);
    Object.setPrototypeOf(Child.prototype, originalBase);
    var usesRhs = method !== 'postfix' && method !== 'prefix';
    var expected = 'key1,get' + (writes ? (usesRhs ? ',rhs' : '') + ',set' : '');
    check(events.join(',') === expected, method + ':' + events.join(','));
    check(result === expectedResult, method + ':result');
    check(writes ? stored === (method === 'postfix' ? value + 1 : expectedResult) : stored === undefined, method + ':write');
}
exercise('compound', 4, true, 7);
exercise('postfix', 4, true, 4);
exercise('prefix', 4, true, 3);
exercise('and', 0, false, 0); exercise('and', 4, true, 3);
exercise('or', 0, true, 3); exercise('or', 4, false, 4);
exercise('nullish', null, true, 3); exercise('nullish', 0, false, 0);
events = []; initial = 0; stored = undefined;
check(instance.named(() => { events.push('rhs'); return 3; }) === 3 && stored === 3, 'named result');
check(events.join(',') === 'get,rhs,set', 'named effects');
var reached = false;
class BeforeThis extends Parent {
    constructor() { super[(reached = true, 'read')] ||= 1; }
}
try { new BeforeThis(); throw new Error('missing this check'); }
catch (error) { check(error instanceof ReferenceError && !reached, 'this checked before key expression'); }
'ok';
",
    );
}

#[test]
fn a_jump_out_leaves_everything_it_passes_from_the_inside_out() {
    let source = r"
var log = [];
function it(name, n) {
  let i = 0;
  return { [Symbol.iterator]() { return this; }, next() { log.push(name + '.next'); return { value: i++, done: i > n }; }, return() { log.push(name + '.return'); return {}; } };
}
function a() { for (const x of it('a', 3)) { try { return x; } finally { log.push('a.finally'); } } }
function c() { let n = 0; for (const x of it('c', 3)) { try { if (n++ < 2) return x; } finally { log.push('c.finally'); if (n < 2) continue; } } return 'end'; }
function d() { outer: for (let k = 0; k < 2; k++) { for (const x of it('d', 3)) { try { break outer; } finally { log.push('d.finally'); } } } return 'd'; }
function e() { outer: for (let k = 0; k < 2; k++) { let x = k * 10; const f = () => x; try { if (k === 0) continue outer; break outer; } finally { log.push('e.finally ' + x + ' ' + f()); } } return 'e'; }
function g() { let n = 0; do { try { return 42; } finally { if (++n < 200000) continue; } } while (true); }
function shadow() { let x = 'outer'; try { let x = 'inner'; (() => x)(); return 1; } finally { log.push('shadow ' + x); } }
function sw(v) { for (const q of it('sw', 2)) { switch (v) { case 1: try { break; } finally { log.push('sw.finally'); } case 2: return 'two'; } } return 'sw-end'; }
function forin() { const o = { a: 1, b: 2 }; for (const k in o) { try { if (k === 'a') continue; return k; } finally { log.push('forin ' + k); } } }
function override() { try { return 'first'; } finally { return 'second'; } }
function labeled() { blk: { try { break blk; } finally { log.push('labeled'); } } return 'after'; }
function* gen() { for (const x of it('g', 5)) { try { yield x; } finally { log.push('g.finally ' + x); } } }
function genret() { const i = gen(); i.next(); i.next(); return JSON.stringify(i.return(7)); }
function* inner() { try { yield 1; yield 2; } finally { log.push('inner.finally'); } }
function* outer() { for (const x of it('o', 3)) { yield* inner(); } }
function star() { const i = outer(); i.next(); return JSON.stringify(i.return(5)); }
function deep() { let s = 0; for (const a of it('A', 3)) { for (const b of it('B', 3)) { try { if (b === 1) continue; if (a === 1) break; s += a * 10 + b; } finally { s += 1000; } } } return s; }
[a(), c(), d(), e(), g(), shadow(), sw(1), sw(2), forin(), override(), labeled(), genret(), star(), deep()].join(' ') + ' / ' + log.join(',');
";
    let expected = concat!(
        r#"0 1 d e 42 1 sw-end two b second after {"value":7,"done":true} {"value":5,"done":true} 7044 / "#,
        "a.next,a.finally,a.return,c.next,c.finally,c.next,c.finally,c.return,d.next,d.finally,d.return,",
        "e.finally 0 0,e.finally 10 10,shadow outer,sw.next,sw.finally,sw.next,sw.finally,sw.next,sw.next,",
        "sw.return,forin a,forin b,labeled,g.next,g.finally 0,g.next,g.finally 1,g.return,o.next,",
        "inner.finally,o.return,A.next,B.next,B.next,B.next,B.next,A.next,B.next,B.return,A.next,B.next,",
        "B.next,B.next,B.next,A.next",
    );
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(if mode == 1 { 7 } else { 1 });
        assert_eq!(
            engine
                .eval_to_string(source)
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn every_label_written_in_front_of_a_loop_names_that_loop() {
    let source = r"
function viaOuter() { var s = ''; a: b: for (var i = 1; i < 10; i++) { if (i == 4) continue a; s += i; } return s; }
function viaInner() { var s = ''; a: b: for (var i = 1; i < 10; i++) { if (i == 4) continue b; s += i; } return s; }
function breakOuter() { var s = ''; a: b: for (var i = 1; i < 10; i++) { if (i == 4) break a; s += i; } return s; }
function whileLoop() { var s = ''; a: b: c: while (s.length < 9) { s += 'x'; if (s.length == 4) continue a; } return s; }
function nested() { var s = ''; a: b: for (var i = 0; i < 3; i++) { c: d: for (var j = 0; j < 3; j++) { if (j == 1) continue c; if (i == 1) continue a; s += i + '' + j + ' '; } } return s; }
[viaOuter(), viaInner(), breakOuter(), whileLoop(), nested()].join('|');
";
    let expected = "12356789|12356789|123|xxxxxxxxx|00 02 20 22 ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(if mode == 1 { 7 } else { 1 });
        assert_eq!(
            engine
                .eval_to_string(source)
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

#[test]
fn code_built_for_a_closure_lets_its_constant_objects_go_with_it() {
    let mut engine = Engine::new();
    // As `independent_functions_release_parent_scopes_…`, the two collections below are minor ones,
    // and under `ROCKJUMPER_GC_STRESS` one inside the factory has made the object old.
    if engine.stressing_gc() {
        return;
    }
    engine.stress_jit(7);
    engine.eval(r"
        globalThis.bigRef = (function factory() {
            const big = {stamp: 9};
            const held = new WeakRef(big);
            const user = function (x) { return big.stamp + x; };
            const run = function () { let sum = 0; for (let i = 0; i < 200; i++) sum += user(i); return sum; };
            if (run() !== 200 * 9 + 199 * 100) throw new Error('sum');
            return held;
        })();
    ").unwrap();
    engine.collect();
    engine.collect();
    assert_eq!(
        engine
            .eval_to_string("bigRef.deref() === undefined")
            .unwrap(),
        "true"
    );
}

#[test]
fn a_scope_past_its_slots_is_a_syntax_error() {
    // Past sixteen bits a scope still holds its bindings, to the bound, which a test build keeps
    // low, and one more is refused.
    let most = u64::from(crate::compile::compiler::MOST_SCOPE_SLOTS);
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(&format!(
            r#"
function source(n) {{
  var vars = "", refs = [];
  for (var i = 0; i < n; i++) {{ vars += "var v" + i + "=" + i + ";"; refs.push("v" + i); }}
  return "(function () {{ " + vars + "return function () {{ return " + refs.join("+") + "; }}; }})";
}}
var fits = eval(source(65537))()();
var most = eval(source({most}))()();
var refused; try {{ eval(source({past})); }} catch (e) {{ refused = e.name + ": " + e.message; }}
fits + "|" + most + "|" + refused"#,
            past = most + 1
        ))
        .expect("the program completes");
    assert_eq!(
        answer.trim_matches('"'),
        format!(
            "'2147516416|{}|SyntaxError: Too many variables in one scope (only {most} allowed)'",
            most * (most - 1) / 2
        )
    );
}

#[test]
fn a_body_past_the_instruction_bound_is_a_syntax_error() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r#"
var out = [];
for (var body of ["x=a.b;", "if(a)x++;"]) {
  try { new Function("a", "var x=0;" + body.repeat(2200000) + "return x")({b: 5}); out.push("ran"); }
  catch (e) { out.push(e.name + ": " + e.message); }
}
out.join("|")"#,
        )
        .expect("the program completes");
    let refused = "SyntaxError: Function is too large to compile";
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        format!("{refused}|{refused}")
    );
}

#[test]
fn binding_patterns_nested_past_the_limit_are_refused() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r#"
var out = [];
for (var [open, close] of [["{a:", "}"], ["[", "]"]]) {
  try { eval("var " + open.repeat(100000) + "b" + close.repeat(100000) + " = 1"); out.push("ran"); }
  catch (e) { out.push(e.name); }
}
var {a: {a: [b, {c = 3}]}} = {a: {a: [4, {}]}};
out.join() + "|" + (b + c)"#,
        )
        .expect("the program completes");
    assert_eq!(answer.trim_matches(['"', '\'']), "RangeError,RangeError|7");
}

// A label's value is its statement's, so a label over a block, a function or a `break` of its own
// keeps the value before it, and only one over a statement that makes a value replaces it.
#[test]
fn a_label_has_the_value_of_the_statement_it_labels() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r"['1; l: {}', '1; l: { break l; }', '1; l: function f() {}', '1; a: b: {}',
  '1; l: { 2; break l; }', '1; l: 2;', '1; l: while (false);', '1; a: b: if (true) {}',
  '1; a: b: while (false);', '1; a: { b: { break a; } }'].map(c => String(eval(c))).join(' ')",
        )
        .expect("the program completes");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "1 1 1 1 2 2 undefined undefined undefined 1"
    );
    let script = engine
        .eval_to_string("7; l: {}")
        .expect("the script completes");
    assert_eq!(script, "7");
}

/// The instructions of a script's own body.
fn script_instructions(source: &str) -> Vec<Instr> {
    let mut engine = Engine::new();
    let parsed = rockjumper_syntax::parse_script(source.as_bytes(), &mut engine.interner);
    assert!(parsed.errors.is_empty(), "{source} did not parse");
    let script = super::compile_script_whole(&mut engine, parsed.ast, source.as_bytes())
        .expect("this program compiles");
    engine.codes.get(script).instrs.clone()
}

// An expression statement whose value the next statement making one replaces is compiled for its
// effect, as in a function, and the values a script or an `eval` answers stay what they were.
#[test]
fn a_value_the_next_statement_replaces_is_not_kept() {
    let stores = |source: &str| {
        script_instructions(source)
            .iter()
            .filter(|instr| matches!(instr, Instr::SetLocal(0)))
            .count()
    };
    // The reset at the top, and the last statement's value.
    assert_eq!(stores("var x = 0; x++; x++; x++; x++;"), 2);
    assert_eq!(
        stores("var x = 0; x++; var y; function f() {} class K {} x++;"),
        2
    );
    // A block's last statement, and the one after it, are kept, as a block can be empty.
    assert_eq!(stores("var x = 0; x++; { x++; } x++; l: {}"), 4);
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r"var x = 0;
['1; 2', '1; var a = 2;', '1; var a = 2; 3', '1; function g() {} 4', '1; class K {} 5',
  '1; l: 6', '1; l: {}', '1; if (true) {}', '1; {}', '1; { 2; }', '1; ;', '1; 2; l: {}',
  'do { 1; break; } while (0)', 'do { 1; 2; break; } while (0)', 'l: { 1; break l; 2; }',
  '1; try { 2; } finally {}', '1; try { 2; throw 0; } catch (e) {}', 'x++; x++; x++',
  '1; let q = 2;', '1; const r = 3; 4', '1; switch (0) { case 0: 2; 3; }',
  'for (var i = 0; i < 2; i++) { i; 8; }'].map(c => String(eval(c))).join(' ')",
        )
        .expect("the program completes");
    assert_eq!(
        answer.trim_matches(['"', '\'']),
        "2 1 3 4 5 6 1 undefined 1 2 1 2 1 2 1 2 undefined 2 1 4 3 8"
    );
    let script = engine
        .eval_to_string("var y = 5; y++; y++; y++;")
        .expect("the script completes");
    assert_eq!(script, "7");
}

/// How many constants a script's body holds, or the body `depth` functions into its first.
fn constants_at(source: &str, depth: usize) -> usize {
    let mut engine = Engine::new();
    let parsed = rockjumper_syntax::parse_script(source.as_bytes(), &mut engine.interner);
    assert!(parsed.errors.is_empty(), "{source} did not parse");
    let mut code = super::compile_script_whole(&mut engine, parsed.ast, source.as_bytes())
        .expect("this program compiles");
    for _ in 0..depth {
        code = engine
            .codes
            .get(code)
            .constants
            .iter()
            .find_map(|constant| match constant {
                crate::bytecode::Constant::Function(id) => Some(*id),
                _ => None,
            })
            .expect("a function inside");
    }
    engine.codes.get(code).constants.len()
}

// A fused form that cannot be taken leaves no name made for it, as a method call on a captured
// binding or a step past the constants a sixteen-bit operand reaches.
#[test]
fn a_fused_form_not_taken_makes_no_constant() {
    // `o` is captured, so `o.m` is read by the plain call, which names `m` once.
    assert_eq!(
        constants_at(
            "function f(o) { return function g() { return o.m(); }; }",
            2
        ),
        1
    );
    // A step names one constant up to the sixteen-bit bound, the few before them the script's
    // own, and past it the plain read and write name two, and nothing else.
    let steps = 70_000;
    let source = format!("var x = 0;{}", "x++;".repeat(steps));
    let past = steps - ((1 << 16) - 8);
    let made = constants_at(&source, 0);
    assert!(
        made - (1 << 16) <= 2 * past,
        "{made} constants for {steps} steps"
    );
}

#[test]
fn the_stubs_of_a_class_of_many_private_methods_hold_their_names_once() {
    use std::fmt::Write as _;
    // Each stub held the bindings of every private name of its class, the square of their count,
    // and one with an `eval` in it may not either.
    for body in ["return 1;", "return eval('1');"] {
        let mut source = String::from("class C { ");
        for at in 0..3000 {
            write!(source, "#p{at}() {{ {body} }} ").expect("a String takes every write");
        }
        source.push_str("read() { return this.#p2999(); } } new C().read()");
        let mut engine = Engine::new();
        assert_eq!(engine.eval_to_string(&source).expect("it runs"), "1");
        let held: usize = engine
            .codes
            .ids()
            .filter_map(|id| engine.codes.get(id).lazy.as_ref().map(|lazy| lazy.memory()))
            .sum();
        assert!(held < 8 << 20, "{body} the stubs held {} MB", held >> 20);
    }
}

#[test]
fn a_cache_writes_and_reads_a_class_s_private_names_once() {
    use std::fmt::Write as _;
    // Each stub wrote the lists of its class's private names and was read back with its own.
    let mut source = String::from("class C { ");
    for at in 0..3000 {
        write!(source, "#p{at}() {{ return {at}; }} ").expect("a String takes every write");
    }
    source.push_str("read() { return this.#p2999(); } } new C().read()");
    // Written after a run, the methods never called are stubs.
    let mut writer = Engine::new();
    let script = writer
        .compile_script(source.as_bytes())
        .expect("it compiles");
    writer.run_script(script).expect("it runs");
    let cache = writer
        .code_cache(script, source.as_bytes())
        .expect("a cache of the script that ran");
    assert!(
        cache.len() < 4 << 20,
        "the cache is {} MB",
        cache.len() >> 20
    );
    let mut reader = Engine::new();
    let (used, result) = reader.eval_cached(source.as_bytes(), &cache);
    assert!(used, "the cache was taken");
    let result = result.expect("it runs");
    assert_eq!(reader.to_rust_string(result).expect("a string"), "2999");
    let held: usize = reader
        .codes
        .ids()
        .filter_map(|id| reader.codes.get(id).lazy.as_ref().map(|lazy| lazy.memory()))
        .sum();
    assert!(held < 8 << 20, "the stubs read back held {} MB", held >> 20);
}

#[test]
fn a_cached_stub_knows_which_private_names_it_may_not_write() {
    // A refused write to a private method is placed at the name, which the stub's binding says.
    let source = b"class A { #m() {} w() { this.#m = 1; } } globalThis.a = new A(); 0";
    let mut writer = Engine::new();
    let script = writer.compile_script(source).expect("it compiles");
    writer.run_script(script).expect("it runs");
    let cache = writer
        .code_cache(script, source)
        .expect("a cache of the script that ran");
    let mut reader = Engine::new();
    let (used, result) = reader.eval_cached(source, &cache);
    assert!(used, "the cache was taken");
    result.expect("it runs");
    let said = reader
        .eval_to_string(
            "try { a.w(); 'written' } catch (e) { /:1:(\\d+)/.exec(e.stack.split('\\n')[1])[1] }",
        )
        .expect("it runs");
    assert_eq!(said.trim_matches(['"', '\'']), "30");
}

// What a block of a waiting generator or async function held goes once the block is left, by its
// end, a `break`, a `continue` or a throw passing a `finally` that waits.
#[test]
fn a_waiting_frame_lets_go_of_what_the_blocks_it_left_held() {
    let source = r"
        globalThis.refs = [];
        const big = (n) => { const it = new Array(1000).fill(n); refs.push(new WeakRef(it)); return it; };
        globalThis.ended = (function* () {
            { const a = big(1); if (a.length !== 1000) throw new Error('a'); }
            yield 1;
        })();
        ended.next();
        globalThis.broken = (function* () {
            for (;;) { const b = big(2); if (b[0] === 2) break; }
            yield 1;
        })();
        broken.next();
        globalThis.continued = (function* () {
            for (let i = 0; i < 2; i++) { const c = big(3); if (i === 1) { yield c.length; continue; } }
            yield 1;
        })();
        continued.next();
        continued.next();
        (async function () {
            try { const d = big(4); throw d.length; }
            finally { await new Promise((wake) => { globalThis.wakeThrown = wake; }); }
        })().catch(() => {});
        (async function () {
            { const e = big(5); await null; if (e[0] !== 5) throw new Error('e'); }
            await new Promise((wake) => { globalThis.wakeEnded = wake; });
        })();
        0;
    ";
    let mut engine = Engine::new();
    // A collection under `ROCKJUMPER_GC_STRESS` inside the source can make the arrays old first.
    if engine.stressing_gc() {
        return;
    }
    engine.eval(source).unwrap();
    engine.run_microtasks();
    engine.eval("0").unwrap();
    engine.collect();
    engine.collect();
    assert_eq!(
        engine
            .eval_to_string("refs.map((ref) => ref.deref() === undefined ? 'gone' : 'held').join()")
            .unwrap()
            .trim_matches(['"', '\'']),
        "gone,gone,gone,gone,gone,gone"
    );
}

// Clearing the slots of a block left does not touch what the frame still reads, such as a loop's
// own binding through `continue`, a block entered again, a `for…of` closed by `break` or a `using`.
#[test]
fn blocks_left_in_a_generator_run_as_before() {
    let source = r"
        function* counted() { for (let i = 0; i < 4; i++) { const twice = i * 2; if (i % 2) continue; yield twice; } }
        function* again() { let s = ''; for (const x of 'abc') { let y = x + x; { const z = y + '!'; s += z; } yield s; } }
        let closed = 0;
        const source = { [Symbol.iterator]() { let n = 0; return { next: () => ({ value: n++, done: false }), return: () => { closed++; return {}; } }; } };
        function* broken() { for (const v of source) { const w = v; if (w === 2) break; yield w; } yield closed; }
        let disposed = '';
        function* using_() { { using r = { [Symbol.dispose]() { disposed += 'r'; } }; yield 1; } yield disposed; }
        function* dead() { for (let k = 0; k < 2; k++) { try { if (k === 1) { yield typeof q; } } catch (e) { yield e.name; } let q = k; } }
        [[...counted()].join(), [...again()].join(), [...broken()].join(), [...using_()].join(), [...dead()].join()].join('|');
    ";
    let expected = "0,4|aa!,aa!bb!,aa!bb!cc!|0,1,1|1,r|ReferenceError";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(if mode == 1 { 7 } else { 1 });
        assert_eq!(
            engine
                .eval_to_string(source)
                .unwrap()
                .trim_matches(['"', '\'']),
            expected,
            "mode {mode}"
        );
    }
}

/// An `eval` of a text beyond ASCII, kept as its WTF-8 so its spans count bytes, is cached as one
/// of ASCII is, a two-byte string's too.
#[test]
fn an_eval_of_text_beyond_ascii_is_cached_as_ascii_is() {
    let mut engine = Engine::new();
    engine
        .eval(
            "globalThis.texts = ['1 + 1', '\"äöü\".length', '\"€𝄞\".length'];\n\
             globalThis.run = (text) => eval(text);",
        )
        .expect("it ran");
    let answer = engine
        .eval(
            "let all = []; for (const text of texts) { all.push(run(text), run(text)); } `${all}`",
        )
        .expect("it ran");
    assert_eq!(
        engine.to_rust_string(answer).expect("a string"),
        "2,2,3,3,3,3"
    );
    assert_eq!(
        engine.eval_cache.len(),
        3,
        "each text filed once and found again"
    );
}
