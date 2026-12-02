// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the engine offers beyond the specification, and what test262 therefore cannot check.
//!
//! `Error.captureStackTrace` and its two companions are no ECMAScript, but much code uses them,
//! a custom error class hiding its own constructor from the trace, a logger capping the depth, a
//! source map reader replacing the formatting.

use rockjumper::Engine;

/// Runs a program and gives back what its last expression came to, as text.
///
/// The engine's own `eval_to_string` shows a string the way a prompt would, in quotes. A test
/// asking what a stack begins with means the characters and not the quotes.
fn run(source: &str) -> String {
    run_in(&mut Engine::new(), source)
}

/// [`run`] in an engine the test has set up.
fn run_in(engine: &mut Engine, source: &str) -> String {
    let text = match engine.eval_to_string(source) {
        Ok(text) => text,
        Err(error) => format!("!! {error}"),
    };
    // `eval_to_string` renders a string the way a debugger would, in quotes, single ones, which is
    // what JavaScript itself prefers, and what these tests are about is what is inside them.
    let unquoted = text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .or_else(|| {
            text.strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
        });
    match unquoted {
        Some(inner) => inner.to_string(),
        None => text,
    }
}

#[test]
fn a_source_url_comment_names_the_frames_of_its_text() {
    // In place of the eval origin, with `new Function`'s two wrapper lines counted.
    assert_eq!(
        run(
            "try { eval('1 + nope //# sourceURL=evaltest') } catch (e) { e.stack.split('\\n')[1] }"
        ),
        "    at eval (evaltest:1:5)"
    );
    assert_eq!(
        run(
            "try { new Function('1 + nope //@ sourceURL=evaltest')() } catch (e) { e.stack.split('\\n')[1] }"
        ),
        "    at eval (evaltest:3:5)"
    );
    // A file's name stays its name. The URL is what the frame prints.
    assert_eq!(
        run("Error.prepareStackTrace = (e, s) => s; \
             const site = eval('function f() { return new Error }; f() //# sourceURL=named.js').stack[0]; \
             site.getScriptNameOrSourceURL() + ' ' + site.getFileName()"),
        "named.js undefined"
    );
}

#[test]
fn a_stack_begins_with_the_error_it_belongs_to() {
    assert_eq!(
        run("new Error('boom').stack.split('\\n')[0]"),
        "Error: boom"
    );
    assert_eq!(
        run("new TypeError('bad').stack.split('\\n')[0]"),
        "TypeError: bad"
    );
    assert_eq!(run("new Error().stack.split('\\n')[0]"), "Error");
    // The header is built when the stack is read, so a `name` set afterwards is the one used.
    assert_eq!(
        run("var e = new Error('m'); e.name = 'Custom'; e.stack.split('\\n')[0]"),
        "Custom: m"
    );
}

#[test]
fn a_stack_is_set_to_a_string_only() {
    assert_eq!(
        run("var e = new Error('m'); var said = []; \
             for (var v of [undefined, null, 5, {}]) { try { e.stack = v; said.push('set'); } \
             catch (x) { said.push(x.constructor.name); } } said.join()"),
        "TypeError,TypeError,TypeError,TypeError"
    );
    // A refused value leaves the trace, a string becomes the error's own `stack`.
    assert_eq!(
        run(
            "var e = new Error('m'); try { e.stack = null; } catch (x) {} \
             var kept = e.stack.startsWith('Error: m'); e.stack = 'mine'; \
             kept + ' ' + e.stack + ' ' + Object.hasOwn(e, 'stack')"
        ),
        "true mine true"
    );
}

#[test]
fn a_host_may_let_a_stack_be_set_to_any_value_as_browsers_still_do() {
    // vscode.dev sets the `stack` of an error it rebuilds to `undefined` where none came.
    let mut engine = Engine::new();
    engine.let_stacks_take_any_value();
    assert_eq!(
        run_in(
            &mut engine,
            "var e = new Error('m'); e.stack = undefined; String(e.stack)"
        ),
        "undefined"
    );
    assert_eq!(
        run_in(
            &mut engine,
            "var f = new Error('m'); f.stack = 5; \
             typeof f.stack + ' ' + Object.getOwnPropertyDescriptor(f, 'stack').writable"
        ),
        "number true"
    );
}

#[test]
fn the_limit_says_how_many_frames_and_whether_any() {
    assert_eq!(run("Error.stackTraceLimit"), "10");
    assert_eq!(
        run("Error.stackTraceLimit = 0; new Error('x').stack.split('\\n').length"),
        "1"
    );
    assert_eq!(
        run("Error.stackTraceLimit = 1; new Error('x').stack.split('\\n').length"),
        "2"
    );
    // Not a number at all is taken as do not collect, and then there is no stack to read.
    assert_eq!(
        run("Error.stackTraceLimit = undefined; typeof new Error('x').stack"),
        "undefined"
    );
}

#[test]
fn capturing_leaves_out_the_frames_above_the_function_it_is_given() {
    // The whole point of the second argument, `MyError`'s own constructor does not appear.
    let program = "
        class MyError extends Error {
            constructor(message) { super(message); Error.captureStackTrace(this, MyError); }
        }
        function outer() { return new MyError('x'); }
        var lines = outer().stack.split('\\n');
        lines[0] + '|' + lines.slice(1).join(',').includes('MyError');
    ";
    assert_eq!(run(program), "Error: x|false");
    // It works on anything, not only on errors.
    assert_eq!(
        run("var t = {}; Error.captureStackTrace(t); t.stack.split('\\n')[0]"),
        "Error"
    );
    assert_eq!(
        run("var t = {}; Error.captureStackTrace(t); Object.keys(t).length"),
        "0"
    );
    assert_eq!(
        run("!!Object.getOwnPropertyDescriptor(Error, 'captureStackTrace')"),
        "true"
    );
}

#[test]
fn preparing_hands_the_whole_thing_to_the_program() {
    let program = "
        Error.prepareStackTrace = function (error, sites) {
            return 'made:' + error.message + ':' + sites.length + ':' + typeof sites[0].getFunctionName();
        };
        function named() { return new Error('q').stack; }
        named();
    ";
    assert_eq!(run(program), "made:q:2:string");
    // A file, a line and a column, what a source map is applied with, for text the harness hands
    // the engine without a name.
    let placed = "
        Error.prepareStackTrace = (e, s) => [s[0].getFileName(), s[0].getLineNumber(), s[0].getColumnNumber(), s[0].isNative()].join(',');
        new Error('q').stack;
    ";
    assert_eq!(run(placed), ",3,9,false");
}

/// Runs a program, lets its promise jobs run, and answers what it left in `out`.
fn run_jobs(source: &str) -> String {
    let mut engine = Engine::new();
    if let Err(error) = engine.eval_to_string(source) {
        return format!("!! {error}");
    }
    match engine.eval_to_string("out.join(';')") {
        Ok(text) => text.trim_matches('\'').to_string(),
        Err(error) => format!("!! {error}"),
    }
}

#[test]
fn a_trace_goes_on_to_the_functions_awaiting_the_one_that_threw() {
    // Async stack traces, one `at async f` for each function awaiting the promise of the one above,
    // after the resuming job's frames.
    let program = "
        var out = [];
        const names = e => e.stack.split('\\n').slice(1).map(l => l.trim().replace(/ \\((?!index).*$/, '')).join(',');
        async function fine() {}
        async function thrower() { await fine(); throw new Error(); }
        async function one() { await thrower(); }
        async function driver() { await Promise.all([fine(), fine(), thrower(), thrower()]); }
        async function test(f) { try { await f(); } catch (e) { out.push(names(e)); } }
        test(one).then(() => test(driver));
    ";
    assert_eq!(
        run_jobs(program),
        "at thrower,at async one,at async test;at thrower,at async Promise.all (index 2),at async driver,at async test"
    );
    // A trace follows what is waiting and nothing else, a promise with two things waiting on it, a
    // callback of a `then`, and a function that has not yet been stopped at an `await` end it.
    let ends = "
        var out = [];
        const names = e => e.stack.split('\\n').slice(1).map(l => l.trim().replace(/ \\(.*$/, '')).filter(l => !l.startsWith('at <anonymous>')).join(',');
        async function fine() {}
        async function shared() { await fine(); throw new Error(); }
        const p = shared();
        p.catch(() => {});
        async function twice() { try { await p; } catch (e) { out.push(names(e)); } }
        twice();
        Promise.resolve().then(function callback() { out.push(names(new Error())); });
        async function early() { out.push(names(new Error())); }
        early();
    ";
    assert_eq!(run_jobs(ends), "at early;at callback;at shared");
}

#[test]
fn an_async_frame_is_one_to_a_call_site() {
    let program = "
        var out = [];
        Error.prepareStackTrace = (e, sites) => sites.map(s => [s.getFunctionName(), s.isAsync(), s.isPromiseAll(), s.getPromiseIndex()].join('/')).join(',');
        async function fine() {}
        async function inner() { await fine(); return new Error().stack; }
        async function outer() { out.push(await Promise.all([fine(), inner()]).then(r => r[1])); }
        outer();
    ";
    // `getPromiseIndex` is `null` for a frame that is no item, which `join` writes as nothing.
    assert_eq!(
        run_jobs(program),
        "inner/false/false/,all/true/true/1,outer/true/false/"
    );
}

#[test]
fn a_jump_out_of_a_for_using_of_body_disposes_of_the_turns_resource() {
    // The region is opened with the turn's value on the stack and the body runs once it is bound.
    let program = "
        var log = [], res = (n) => ({ [Symbol.dispose]() { log.push('d' + n); } });
        for (using x of [res(1), res(2)]) { log.push('c'); continue; }
        for (using x of [res(3), res(4)]) { log.push('b'); break; }
        log.push((function () { for (using x of [res(5)]) { return 'r'; } })());
        outer: for (var i = 0; i < 2; i++) { for (using x of [res(6 + i), res(9)]) { continue outer; } }
        try { for (using x of [res(8)]) { throw new Error('t'); } } catch (e) { log.push(e.message); }
        log.join()
    ";
    assert_eq!(run(program), "c,d1,c,d2,b,d3,d5,r,d6,d7,d8,t");
}

#[test]
fn a_block_that_awaits_its_resources_waits_once_for_each_and_no_longer() {
    // `DisposeResources` awaits each `Symbol.asyncDispose` result, resuming in the last wait's
    // turn, and a `null` resource costs no wait.
    let program = "
        var out = [];
        (async () => { for (let i = 0; i < 6; ++i) { out.push(i); await 0; } })();
        async function two() {
            await using x = { [Symbol.asyncDispose]() { out.push('x'); } };
            await using y = { [Symbol.asyncDispose]() { out.push('y'); } };
            out.push('body');
        }
        async function nulls() {
            using s = { [Symbol.dispose]() { out.push('s'); } };
            await using n = null;
            await using u = undefined;
            out.push('body');
        }
        async function mixed() {
            using s = { [Symbol.dispose]() { out.push('s'); } };
            await using n = null;
            await using a = { [Symbol.asyncDispose]() { out.push('a'); } };
            await using u = undefined;
            out.push('body');
        }
        (async () => {
            await two(); out.push('|two');
            await nulls(); out.push('|nulls');
            await mixed(); out.push('|mixed');
        })();
    ";
    assert_eq!(
        run_jobs(program),
        "0;body;y;1;x;2;3;|two;body;4;s;5;|nulls;body;a;s;|mixed"
    );
}

#[test]
fn a_throw_from_the_disposal_at_the_end_of_a_try_block_is_the_catchs() {
    // The disposal at the end of a block is a copy of code that is not guarded by the block's own
    // region, and the `try` around the block is not the one whose copy it is.
    let program = "
        var out = [];
        function sync() {
            try { using a = { [Symbol.dispose]() { throw new Error('a'); } }; } catch (e) { return 'sync ' + e.message; }
        }
        async function waits() {
            try { await using a = { [Symbol.asyncDispose]() { return Promise.reject(new Error('a')); } }; }
            catch (e) { return 'waits ' + e.message; }
        }
        async function carries() {
            try {
                await using a = { [Symbol.asyncDispose]() { return Promise.reject(new Error('a')); } };
                throw new Error('b');
            } catch (e) { return 'carries ' + e.error.message + '/' + e.suppressed.message; }
        }
        out.push(sync());
        waits().then(v => out.push(v)).then(carries).then(v => out.push(v));
    ";
    assert_eq!(run_jobs(program), "sync a;waits a;carries a/b");
}

#[test]
fn a_function_a_built_in_called_has_no_caller() {
    // The `f.caller` walk meets the built-in's frame first, and `call`, `apply` and `Reflect.apply`
    // have none, so the caller is their writer.
    let program = "
        var seen = [];
        function g() { seen.push(String(g.caller && g.caller.name)); }
        function viaJs() { g(); }
        function viaNumber() { Number({ valueOf: g }); }
        function viaMap() { [1].map(g); }
        function viaCall() { g.call(null); }
        function viaReflect() { Reflect.apply(g, null, []); }
        viaJs(); viaNumber(); viaMap(); viaCall(); viaReflect();
        seen.join(',')
    ";
    assert_eq!(run(program), "viaJs,null,null,viaCall,viaReflect");
}

#[test]
fn a_trace_taken_in_a_constructor_a_built_in_called_shows_the_built_in() {
    // `Promise.prototype.then` making its species and `Array.from` making its `this` are both
    // frames in the trace, and the receiver a call site names is a proxy's own type, `Proxy`.
    let program = "
        var out = [];
        const names = e => e.stack.split('\\n').slice(1, 3).map(l => l.trim().replace(/ \\(.*$/, '')).join(' < ');
        let on = false;
        class Fake extends Promise { constructor(executor) { if (on) out.push(names(new Error())); return new Promise(executor); } }
        const settled = Promise.resolve(1);
        Object.defineProperty(Promise, Symbol.species, { value: Fake, configurable: true });
        function viaThen() { on = true; settled.then(() => 1); on = false; }
        viaThen();
        class A extends Array { constructor(...a) { super(...a); if (on) out.push(names(new Error())); } }
        function viaFrom() { on = true; Array.from.call(A, [1]); on = false; }
        viaFrom();
        Error.prepareStackTrace = (e, sites) => sites[0].getTypeName();
        out.push((function () { return new Error().stack; }).call(new Proxy({}, {})));
    ";
    assert_eq!(
        run_jobs(program),
        "at new Fake < at Promise.then;at new A < at A.from;Proxy"
    );
}

#[test]
fn an_iterator_helper_whose_source_throws_is_finished_and_does_not_close_it() {
    // The helper is a generator, so a throw from the source's `next` ends it, later steps answer
    // done, and `return()` is not called.
    let program = "
        const log = [];
        let n = 0;
        const source = Object.setPrototypeOf({
            next() { if (++n === 2) throw new Error('next'); return { value: n, done: false }; },
            return() { log.push('return'); return {}; },
        }, Iterator.prototype);
        const helper = source.map(x => x);
        for (let i = 0; i < 4; i++) {
            try { const r = helper.next(); log.push(r.done ? 'done' : r.value); } catch (e) { log.push('throw ' + e.message); }
        }
        log.join(',')
    ";
    assert_eq!(run(program), "1,throw next,done,done");
}

#[test]
fn a_hole_of_an_array_pattern_reads_no_value_and_a_finished_iterator_is_not_asked_again() {
    // `[, a] = it` steps for its hole without `IteratorValue`, and a done iterator is not stepped
    // again. Each answer is the result and the counts.
    let program = r"
        function make(log, count) {
            let i = 0;
            return {
                [Symbol.iterator]() { return this; },
                next() {
                    log.nexts++;
                    const done = i++ >= count;
                    return { get value() { log.values++; return i; }, done };
                },
                return() { log.returns++; return {}; },
            };
        }
        function shapes(count) {
            const out = [];
            const t = (name, f) => {
                const log = { nexts: 0, values: 0, returns: 0 };
                const result = f(make(log, count));
                out.push(`${name}=${result}/${log.nexts}/${log.values}/${log.returns}`);
            };
            t('hole', it => { let a; [, a] = it; return a; });
            t('holes', it => { [, , ,] = it; return 0; });
            t('after', it => { let a, b, c; [a, b, , c] = it; return [a, b, c].join(); });
            t('decl', it => { const [, x] = it; return x; });
            return out.join(' ');
        }
        // Hot enough to be compiled, and what a compiled body answers is what an interpreted one
        // does.
        for (let n = 0; n < 4000; n++) shapes(n % 3);
        [0, 1, 2].map(shapes).join(' | ')
    ";
    assert_eq!(
        run(program),
        "hole=undefined/1/0/0 holes=0/1/0/0 after=,,/1/0/0 decl=undefined/1/0/0 | hole=undefined/2/0/0 holes=0/2/0/0 after=1,,/2/1/0 decl=undefined/2/0/0 | hole=2/2/1/1 holes=0/3/0/0 after=1,2,/3/2/0 decl=2/2/1/1"
    );
}

#[test]
fn an_object_a_host_marked_html_dda_is_falsy_undefined_and_loosely_null_in_compiled_code_too() {
    use rockjumper::Api;
    // `document.all` is falsy, `typeof` "undefined", nullish to `==`, and a value to `??` and `?.`,
    // each shape run hot with ordinary values first.
    let mut engine = Engine::new();
    let dda = engine.make_native("", 0, |_, _, _| Ok(rockjumper::Value::NULL));
    engine.mark_html_dda(dda);
    let global = engine.global_object();
    let key = engine.key("dda");
    engine.define_builtin(global, key, rockjumper::Value::from_object(dda));
    let program = r"
        const shapes = [
            x => !x,
            x => (x ? 1 : 2),
            x => typeof x,
            x => x == null,
            x => x != null,
            x => x == undefined,
            x => x === undefined,
            x => (x ?? 'kept'),
            x => (x?.length),
            x => { let n = 0; if (x) n += 1; if (x == null) n += 2; return n; },
        ];
        const seen = shapes.map(f => { for (let i = 0; i < 20000; i++) f(i & 1 ? 42 : 'text'); return f(dda); });
        seen.map(v => (v === dda ? 'dda' : String(v))).join(',')
    ";
    assert_eq!(
        run_in(&mut engine, program),
        "true,2,undefined,true,false,true,false,dda,0,2"
    );
}

#[test]
fn other_objects_answer_as_before_once_an_html_dda_object_exists() {
    use rockjumper::Api;
    let mut engine = Engine::new();
    let dda = engine.make_native("", 0, |_, _, _| Ok(rockjumper::Value::NULL));
    engine.mark_html_dda(dda);
    let global = engine.global_object();
    let key = engine.key("dda");
    engine.define_builtin(global, key, rockjumper::Value::from_object(dda));
    let program = r"
        function probe(x) { return [!x, typeof x, x == null, x != undefined, x ? 'truthy' : 'falsy', x || 'or', x && 'and'].join(); }
        const values = [{}, function () {}, [], new Proxy({}, {}), new Proxy(function () {}, {}), dda, 'text', '', 0, null];
        const out = [];
        for (let round = 0; round < 3000; round++) for (const v of values) { const p = probe(v); if (round === 2999) out.push(p); }
        out.join(' | ')
    ";
    assert_eq!(
        run_in(&mut engine, program),
        "false,object,false,true,truthy,[object Object],and | false,function,false,true,truthy,function () {},and | \
         false,object,false,true,truthy,,and | false,object,false,true,truthy,[object Object],and | \
         false,function,false,true,truthy,function () { [native code] },and | \
         true,undefined,true,false,falsy,or,function () { [native code] } | \
         false,string,false,true,truthy,text,and | true,string,false,true,falsy,or, | true,number,false,true,falsy,or,0 | \
         true,object,true,false,falsy,or,"
    );
}

#[test]
fn a_body_compiled_before_a_host_made_an_html_dda_object_leaves_for_it() {
    use rockjumper::Api;
    // Compiled code takes no object for `document.all` while none exists, invalidated when a host
    // makes the first.
    let mut engine = Engine::new();
    let dda = engine.make_native("", 0, |_, _, _| Ok(rockjumper::Value::NULL));
    let global = engine.global_object();
    let key = engine.key("dda");
    engine.define_builtin(global, key, rockjumper::Value::from_object(dda));
    engine.define_host_function("mark", 0, move |engine, _, _| {
        engine.mark_html_dda(dda);
        Ok(rockjumper::Value::UNDEFINED)
    });
    let program = r"
        function probe(x) {
            const loose = x == null;
            return [!x, typeof x, loose, x ? 'truthy' : 'falsy'].join();
        }
        for (let i = 0; i < 20000; i++) probe(i & 1 ? 42 : 'text');
        const before = probe(dda);
        mark();
        // The call that made it is where the compiled body notices, the next test is the engine's.
        before + ' | ' + probe(dda) + ' | ' + probe(0) + ' | ' + probe({})
    ";
    assert_eq!(
        run_in(&mut engine, program),
        "false,function,false,truthy | true,undefined,true,falsy | true,number,false,falsy | false,object,false,truthy"
    );
}

#[test]
fn a_chain_of_fifty_thousand_conditionals_is_read_and_run_by_loops() {
    // A deep `x === 0 ? 0 : x === 1 ? 1 : …` chain is read and emitted a level at a time.
    let program = r#"
        const chain = (length, last) => {
            let text = '(function(x){ let r; return ';
            for (let i = 0; i < length; i++) text += `x === ${i} ? ${i * 2} : `;
            return eval(text + last + '})');
        };
        const long = chain(50000, '-1');
        const arrow = chain(200, 'y => y * 3');
        const assign = chain(200, 'r = 77');
        const paren = chain(200, '(x > 1000 ? "big" : "small")');
        [long(0), long(25000), long(49999), long(50000), arrow(500)(5), assign(500), paren(2000), paren(500)].join()
    "#;
    assert_eq!(run(program), "0,50000,99998,-1,15,77,big,small");
}

#[test]
fn a_call_with_more_arguments_than_the_stack_has_room_for_is_a_range_error() {
    // A call's arguments are gathered on the stack, so `--stack-size=100` makes a huge spread a
    // `RangeError`.
    let program = r"
        function f() { return arguments.length; }
        const many = Array(150 * 1024);
        const tried = [() => new f(...many), () => f(...many), () => f.apply(null, many), () => Reflect.apply(f, null, many)];
        tried.map(call => { try { call(); return 'ok'; } catch (error) { return error.constructor.name; } }).join()
    ";
    let mut small = Engine::new();
    small.set_stack_budget(100 * 1024);
    assert_eq!(
        run_in(&mut small, program),
        "RangeError,RangeError,RangeError,RangeError"
    );
    let mut roomy = Engine::new();
    roomy.set_stack_budget(64 * 1024 * 1024);
    assert_eq!(run_in(&mut roomy, program), "ok,ok,ok,ok");
}

#[test]
fn a_pattern_nested_or_long_beyond_what_it_can_be_is_too_large() {
    // Nesting as deep as the stack allows is taken and deeper refused as `Regular expression too
    // large`, a `SyntaxError`, as is a pattern of more than a million nodes.
    let program = r"
        const attempt = (source) => {
            try { return String(new RegExp(source).test('A')); }
            catch (e) { return e.constructor.name + ': ' + e.message.split(': ').pop(); }
        };
        const nest = (depth, open, close) => open.repeat(depth) + 'A' + close.repeat(depth);
        [attempt(nest(30000, '(', ')')), attempt(nest(300000, '(', ')')), attempt(nest(1000, '(?=(?:', '|foo))')),
         attempt('a?'.repeat(600000) + 'a'), attempt('(?:ab)*'.repeat(400000)), attempt('a?'.repeat(400000) + 'a')].join('; ')
    ";
    let worker = std::thread::Builder::new()
        .stack_size(1024 * 1024 * 1024)
        .spawn(|| {
            let mut engine = Engine::new();
            engine.set_stack_budget(900 * 1024 * 1024);
            run_in(&mut engine, program)
        })
        .expect("the thread starts");
    assert_eq!(
        worker
            .join()
            .expect("the thread survives what it was given"),
        "true; SyntaxError: Regular expression too large; true; SyntaxError: Regular expression too large; SyntaxError: Regular expression too large; false"
    );
}

#[test]
fn a_one_byte_subject_is_not_searched_for_what_it_cannot_hold() {
    // `(((.*)*)*x)Ā` against ASCII text fails fast where the one-byte matcher knows `Ā` cannot
    // occur.
    let program = r#"
        const ascii = "This is an ASCII string that could take forever";
        const never = [/(((.*)*)*x)Ā/, /(((.*)*)*Ā)foo/, /Ā(((.*)*)*x)/, /[ćăĀ](((.*)*)*x)/, /(((.*)*)*x)[^\x00-\xff]/,
            /(?=(((.*)*)*x)Ā)foo/, /(?=Ā)(((.*)*)*x)/, /(æ|ø|Ā)(((.*)*)*x)/, /(a|b|(((.*)*)*x))Ā/, /(((.*)*)*x)Ā{5,}/,
            /(?!(((.*)*)*x)Ā)foo/, /(?!(((.*)*)*x))Ā/, /(((.*)*)*x).{0,2}Ā/, /(((.*)*)*x)(.?){5,10}Ā/];
        const same = (re, subject) => { const m = re.exec(subject); return m && m.index + ':' + m.join('|'); };
        [never.map(re => ascii.match(re)).join(),
         same(/a|Ā/, 'xa'), same(/a|Ā/, 'xĀ'), same(/(?:Ā)?b/, 'b'), same(/(?:Ā)?b/, 'Āb'), same(/(?:Ā)*b/, 'ĀĀb'),
         same(/(?!Ā)b/, 'b'), same(/(?!Ā)b/, 'Āb'), same(/(?=Ā)b/, 'b'), same(/(?=Ā).b/, 'Āb'),
         same(/(x)|(Ā)/, 'x'), same(/(x)|(Ā)/, 'Ā'), same(/(Ā)|b\1/, 'b'), same(/[^\x00-\xff]|b/, 'b'), same(/[^\x00-\xff]|b/, 'Ā'),
         same(/(?<!Ā)b/, 'b'), same(/(?<=Ā)b/, 'b'), same(/(?<=Ā)b/, 'Āb'), same(/Ā|ā|b/u, 'b'), same(/Ā/i, 'ā')].join(' ')
    "#;
    assert_eq!(
        run(program),
        ",,,,,,,,,,,,, 1:a 1:Ā 0:b 0:Āb 0:ĀĀb 0:b 1:b  0:Āb 0:x|x| 0:Ā||Ā 0:b| 0:b 0:Ā 0:b  1:b 0:b 0:ā"
    );
}

#[test]
fn a_stack_trace_hook_formats_before_prepare_stack_trace_and_is_told_the_realm() {
    // V8's `SetPrepareStackTraceCallback`, one function for every realm's stacks, handed the
    // realm the error was made in.
    use rockjumper::Api as _;
    let mut engine = Engine::new();
    let other = engine.create_realm();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let noted = std::rc::Rc::clone(&seen);
    engine.set_stack_trace_hook(Box::new(move |engine, realm, _error, sites| {
        noted.borrow_mut().push(realm);
        let sites = engine.to_object(sites).expect("an array of sites");
        let key = engine.key("length");
        let length = engine.get(sites, key).expect("a length");
        let text = format!("hooked {}", length.to_number().unwrap_or(-1.0) > 0.0);
        Some(Ok(engine.string_value(&text)))
    }));
    assert_eq!(
        run_in(
            &mut engine,
            "Error.prepareStackTrace = () => 'asked'; new Error('x').stack"
        ),
        "hooked true",
        "the hook comes first"
    );
    let made = engine
        .in_realm(other, |engine| engine.eval("new Error('y')"))
        .expect("an error");
    let key = engine.key("stack");
    let stack = engine
        .get(made.as_object().expect("an object"), key)
        .expect("a stack");
    assert_eq!(engine.to_rust_string(stack).expect("text"), "hooked true");
    assert_eq!(*seen.borrow(), vec![0, other]);
}

#[test]
fn a_stack_trace_hook_that_declines_or_throws() {
    use rockjumper::Api as _;
    let mut engine = Engine::new();
    engine.set_stack_trace_hook(Box::new(|engine, _realm, error, _sites| {
        let error = error.as_object()?;
        let key = engine.key("message");
        let message = engine.get(error, key).ok()?;
        match engine.to_rust_string(message).ok()?.as_str() {
            "decline" => None,
            "throw" => Some(Err(engine.string_value("from the hook"))),
            // A stack read inside the hook is written out the usual way.
            _ => {
                let inner = engine.eval("new Error('inner').stack.split('\\n')[0]");
                Some(inner)
            }
        }
    }));
    assert_eq!(
        run_in(
            &mut engine,
            "Error.prepareStackTrace = () => 'asked'; new Error('decline').stack"
        ),
        "asked",
        "a declined stack is `Error.prepareStackTrace`'s"
    );
    assert_eq!(
        run_in(
            &mut engine,
            "try { new Error('throw').stack } catch (e) { 'caught ' + e }"
        ),
        "caught from the hook"
    );
    assert_eq!(
        run_in(
            &mut engine,
            "Error.prepareStackTrace = undefined; new Error('nest').stack"
        ),
        "Error: inner"
    );
}
