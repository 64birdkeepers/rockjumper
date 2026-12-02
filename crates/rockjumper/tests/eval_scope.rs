// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a direct `eval` may reach, and what it may not.
//!
//! A direct `eval` can read outward through the scope chain and declare into its own variable
//! environment, but never reach a sibling function. A wrong answer here is silent, a program
//! reading the wrong binding, so these cases say which way the analysis errs.

use rockjumper::Engine;

/// Runs a program and answers its last expression, a string without its quotes.
///
/// Printed with single quotes.
fn run(source: &str) -> String {
    let mut engine = Engine::new();
    match engine.eval_to_string(source) {
        Ok(text) => text.trim_matches(['"', '\'']).to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn an_eval_reads_and_writes_the_bindings_around_it() {
    assert_eq!(run("function f() { var x = 1; return eval('x') } f()"), "1");
    assert_eq!(
        run("function f() { var x = 1; eval('x = 2'); return x } f()"),
        "2"
    );
    // However deeply the `eval` is nested inside the function that owns the binding.
    assert_eq!(
        run(
            "function f() { var y = 3; function g() { function h() { return eval('y') } return h() } return g() } f()"
        ),
        "3"
    );
    // And through an arrow, a block and a `for`, none of which is a variable environment.
    assert_eq!(
        run("function f() { let z = 4; { let z = 5; return (() => eval('z'))() } } f()"),
        "5"
    );
}

#[test]
fn what_an_eval_declares_belongs_to_the_function_it_ran_in() {
    // Its own function sees it, and so does anything written inside that function.
    assert_eq!(
        run("function f() { eval('var a = 1'); return typeof a } f()"),
        "number"
    );
    assert_eq!(
        run("function f() { eval('var a = 1'); function g() { return a } return g() } f()"),
        "1"
    );
    // Nothing outside does.
    assert_eq!(
        run("function f() { eval('var b = 1') } f(); typeof b"),
        "undefined"
    );
    // A `let` is scoped to the `eval` itself and escapes nothing at all.
    assert_eq!(
        run("function f() { eval('let c = 1'); return typeof c } f()"),
        "undefined"
    );
    // Nor does a `var` in strict mode.
    assert_eq!(
        run("function f() { 'use strict'; eval('var d = 1'); return typeof d } f()"),
        "undefined"
    );
}

#[test]
fn a_sibling_of_the_function_holding_the_eval_is_untouched() {
    // `holder` shadows the global for itself while `sibling` reads the global, which neither a fast
    // nor a slow mistake may break.
    let program = "var g = 1;
         function holder() { eval('var g = 2'); return g }
         function sibling() { return g }
         holder() + ',' + sibling() + ',' + g";
    assert_eq!(run(program), "2,1,1");
}

#[test]
fn an_indirect_eval_reaches_nothing_local() {
    assert_eq!(
        run("function f() { var x = 1; var e = eval; return e('typeof x') } f()"),
        "undefined"
    );
    assert_eq!(
        run("function f() { var x = 1; return (0, eval)('typeof x') } f()"),
        "undefined"
    );
}

#[test]
fn with_makes_names_dynamic_the_same_way() {
    assert_eq!(
        run("function f() { var o = {v: 1}; var v = 2; with (o) { return v } } f()"),
        "1"
    );
    // And reaches out of a nested function, exactly as an `eval` does.
    assert_eq!(
        run("function f() { var s = 3; return (function () { with ({}) { return s } })() } f()"),
        "3"
    );
    // A sibling of the function holding the `with` is untouched by it.
    let program = "var g = 1;
         function holder() { with ({g: 2}) { return g } }
         function sibling() { return g }
         holder() + ',' + sibling()";
    assert_eq!(run(program), "2,1");
}

#[test]
fn an_arrow_keeps_the_arguments_an_eval_might_name() {
    // An arrow has no `arguments`. The one an `eval` inside it names belongs to the function the
    // arrow was written in, and has to be built when the closure is made rather than when it runs.
    assert_eq!(
        run("function f() { return (() => eval('arguments[0]'))() } f(7)"),
        "7"
    );
    assert_eq!(
        run("function f() { return (() => () => eval('arguments[0]'))()() } f(8)"),
        "8"
    );
    // A sibling arrow with no `eval` anywhere near it needs nothing.
    assert_eq!(
        run("function f() { var a = () => eval('1'); var b = () => 2; return b() } f()"),
        "2"
    );
}

#[test]
fn a_function_expression_name_is_visible_and_shadowable() {
    assert_eq!(
        run("(function me() { return eval('typeof me') })()"),
        "function"
    );
    // The name lives in an environment *around* the function, so an `eval`'s `var` of that name
    // belongs to the function itself and hides it.
    assert_eq!(
        run("(function me() { eval('var me = 1'); return me })()"),
        "1"
    );
}

#[test]
fn class_bodies_and_parameter_defaults_count_as_the_function_around_them() {
    // A field initializer and a static block are function bodies with no `Function` node, and an
    // `eval` in one still reaches the bindings of the function the class is written in.
    assert_eq!(
        run("function f() { var m = 1; class K { p = eval('m') } return new K().p } f()"),
        "1"
    );
    assert_eq!(
        run("function f() { var n = 2; var o; class K { static { o = eval('n') } } return o } f()"),
        "2"
    );
    // A parameter's default runs in the function's own scope.
    assert_eq!(run("function f(p = eval('3')) { return p } f()"), "3");
    assert_eq!(run("function f(a, b = eval('a')) { return b } f(4)"), "4");
}

#[test]
fn a_generator_and_an_async_function_keep_their_own() {
    assert_eq!(
        run("function* g() { var x = 1; yield eval('x') } g().next().value"),
        "1"
    );
    assert_eq!(
        run("async function g() { var x = 2; return eval('x') } typeof g()"),
        "object"
    );
}

#[test]
fn an_eval_may_shadow_a_binding_of_an_enclosing_function() {
    // The `var` goes into `inner`'s variable environment, so `inner` sees 2 and `f` still sees 1.
    let program = "function f() {
             var k = 1;
             function inner() { eval('var k = 2'); return k }
             return inner() + ',' + k
         } f()";
    assert_eq!(run(program), "2,1");
}

/// Functions written in directly evaluated text are ordinary and resolve what they can.
///
/// Unresolved names may be the caller's and are looked up the chain. A named function expression
/// calling itself must not become a by-name read.
#[test]
fn a_function_written_inside_evalled_text_is_an_ordinary_function() {
    let recursion = "function caller() {
             let out;
             eval(`(function () {
                 var u = function u(n) { return n <= 1 ? 1 : n * u(n - 1); }(5);
                 out = u;
             })();`);
             return out
         } caller()";
    assert_eq!(run(recursion), "120");

    // What it must still do, a name the text cannot resolve is the caller's, whether it is read
    // from the text's top level or from a function nested three deep inside it.
    let outward = "function caller() {
             let target = 0;
             var seen;
             eval(`
                 seen = target;
                 (()=>{ function a() { function b() { target = 7 } b() } a() })();
             `);
             return seen + ',' + target
         } caller()";
    assert_eq!(run(outward), "0,7");

    // And an `eval` written *in* the text still deoptimizes the function holding it, and only it.
    let inner_eval = "function caller() {
             let out;
             eval(`(function () {
                 function holds() { var k = 1; eval('var k = 2'); return k }
                 function sibling() { var k = 3; return k }
                 out = holds() + ',' + sibling();
             })();`);
             return out
         } caller()";
    assert_eq!(run(inner_eval), "2,3");
}

#[test]
fn a_var_an_eval_declared_is_deletable_and_uncovers_what_it_shadowed() {
    // The binding is the eval's own and `delete` takes it away, leaving the name to mean what it
    // meant outside, the function's own name, here, or a binding of an enclosing function.
    assert_eq!(
        run(
            "(function closure() { eval('var closure'); var gone = delete closure; return gone + ',' + (closure === arguments.callee) })()"
        ),
        "true,true"
    );
    assert_eq!(
        run(
            "(function () { var y = 'outer'; return (function () { eval(\"var y = 'inner'\"); var seen = y; return [seen, delete y, y].join() })() })()"
        ),
        "inner,true,outer"
    );
    // One the function declared itself is not the eval's to delete.
    assert_eq!(
        run("(function () { var x = 1; eval('var x = 2'); return delete x + ',' + x })()"),
        "false,2"
    );
}
