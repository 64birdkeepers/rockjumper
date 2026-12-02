// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An embedder on a small thread gets an error, not a dead process.
//!
//! Deep nesting recurses in the parser before any instruction runs, and the nesting limit assumes a
//! main thread's stack. A host on a worker thread says so with `stack_budget`, which is read before
//! parsing.

use rockjumper::{Api, Engine};

#[test]
fn a_small_thread_reports_rather_than_crashing() {
    let worker = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut engine = Engine::new();
            // A quarter of what the thread has, which is what a careful host would leave itself.
            engine.set_stack_budget(128 * 1024);
            // A stack overflow, a `RangeError` for a program nested past its stack.
            let deep = format!("{}1{}", "(".repeat(20000), ")".repeat(20000));
            let error = engine
                .eval(&deep)
                .expect_err("twenty thousand brackets is not a program");
            let text = engine.inspect(error);
            assert!(
                text.contains("RangeError: Maximum call stack size exceeded"),
                "{text}"
            );

            // And the same for a regular expression, which has a recursive parser of its own.
            let deep = format!("/{}a{}/", "(".repeat(20000), ")".repeat(20000));
            let error = engine.eval(&deep).expect_err("nor is that a pattern");
            let text = engine.inspect(error);
            assert!(text.contains("Error"), "{text}");

            // Deeply nested data, the shape a parser meets.
            let deep = format!("var x = {}1{};", "[".repeat(20000), "]".repeat(20000));
            assert!(
                engine.eval(&deep).is_err(),
                "twenty thousand brackets is not a program"
            );
        })
        .expect("the thread starts");
    worker
        .join()
        .expect("the thread survives what it was given");
}

#[test]
fn a_thread_smaller_than_the_budget_reports_rather_than_crashing() {
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            for compiled in [false, true] {
                let mut engine = Engine::new();
                if compiled {
                    engine.stress_jit(1);
                }
                let caught = |engine: &mut Engine, source: &str| {
                    let answer = engine.eval(source).unwrap_or_else(|error| panic!("{source}: {}", engine.inspect(error)));
                    engine.inspect(answer)
                };
                assert_eq!(
                    caught(&mut engine, "function f(n) { return f(n + 1) + 1; } try { f(0); 'no' } catch (e) { e instanceof RangeError }"),
                    "true",
                );
                let text = caught(&mut engine, "try { eval('('.repeat(100000) + '1' + ')'.repeat(100000)); 'no' } catch (e) { e.name }");
                assert!(text.contains("Error"), "{text}");
                let text = caught(&mut engine, "try { new RegExp('('.repeat(100000) + 'a' + ')'.repeat(100000)); 'made' } catch (e) { e.name }");
                assert!(text.contains("Error") || text.contains("made"), "{text}");
                let text = caught(&mut engine, "try { JSON.parse('['.repeat(1000000) + ']'.repeat(1000000)); 'parsed' } catch (e) { e.name }");
                assert!(text.contains("Error") || text.contains("parsed"), "{text}");
                let deep = engine.eval("var o = null; for (var i = 0; i < 1000000; i++) o = { next: o }; o").expect("a long chain");
                #[expect(clippy::let_underscore_must_use, reason = "the test asks only that cloning returns")]
                let _ = engine.structured_clone(deep, &[]);
                assert_eq!(caught(&mut engine, "1 + 1"), "2", "the engine carries on afterwards");
            }
        })
        .expect("the thread starts");
    worker
        .join()
        .expect("the thread survives what it was given");
}

#[test]
fn the_budget_is_not_spent_twice() {
    let worker = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut engine = Engine::new();
            engine.set_stack_budget(128 * 1024);
            // A program reaching the parser from inside the interpreter, the case the shared floor
            // is for, the interpreter's frames already below it.
            let source = "var s = '('.repeat(20000) + '1' + ')'.repeat(20000); \
                          try { eval(s); } catch (e) { e instanceof SyntaxError }";
            assert!(
                engine.eval(source).is_ok(),
                "the error is caught, not fatal"
            );
        })
        .expect("the thread starts");
    worker
        .join()
        .expect("the thread survives what it was given");
}
