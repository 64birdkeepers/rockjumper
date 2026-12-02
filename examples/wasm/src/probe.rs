// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether a stack budget fits the browser's stack.
//!
//! A budget too large traps instead of throwing, so the worker tries budgets from large to small.

use rockjumper::{Engine, Value};

const DEEP: [&str; 5] = [
    "try { eval('('.repeat(200000) + '1' + ')'.repeat(200000)); false } catch (e) { e instanceof RangeError || e instanceof SyntaxError }",
    "try { JSON.parse('['.repeat(1000000) + ']'.repeat(1000000)); true } catch (e) { e instanceof RangeError || e instanceof SyntaxError }",
    "var o = { get x() { return o.x; } }; try { o.x; false } catch (e) { e instanceof RangeError }",
    "function f() { return [0].map(f); } try { f(); false } catch (e) { e instanceof RangeError }",
    "function g(n) { return g(n + 1) + 1; } try { g(0); false } catch (e) { e instanceof RangeError }",
];

pub(crate) fn fits(budget: usize) -> bool {
    let mut engine = Engine::new();
    engine.set_stack_budget(budget);
    DEEP.iter()
        .all(|program| engine.eval(program) == Ok(Value::TRUE))
}
