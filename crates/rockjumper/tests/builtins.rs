// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! End-to-end, source text in, value out.
//!
//! One line each, because most of what an engine can get wrong is one line. A `!` in front of the
//! expected value means the program threw, and what follows is how the thrown value renders.

use rockjumper::Engine;

/// The time this thread has run, for a bound on a run's own work that a loaded machine's waits
/// leave alone.
#[cfg_attr(
    unix,
    expect(
        unsafe_code,
        reason = "the thread's clock is read through libc, the call writing only the struct it is given"
    )
)]
#[cfg_attr(
    unix,
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
fn thread_time() -> std::time::Duration {
    #[cfg(unix)]
    {
        // SAFETY: a `timespec` written by the call, for the calling thread's own clock.
        let spent = unsafe {
            let mut spent: libc::timespec = std::mem::zeroed();
            libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut spent);
            spent
        };
        std::time::Duration::new(spent.tv_sec as u64, spent.tv_nsec as u32)
    }
    #[cfg(not(unix))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed()
    }
}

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
fn a_long_run_of_digits_parses_in_place_as_the_general_way_does() {
    // Past what an int holds, a narrow string's digits are read where they lie. The same text with
    // a wide character after its digits goes the general way, and the two agree, rounded once.
    shows(
        "let asked = 0, wrong = 0;
         for (const radix of [undefined, 2, 8, 10, 16, 36]) {
           const base = radix || 10;
           for (const length of [9, 10, 11, 20, 31, 32, 33, 53, 54, 64, 100, 300, 400]) {
             let digits = '';
             for (let i = 0; i < length; i++) digits += ((i * 7 + 3) % base).toString(base);
             if (digits[0] === '0') digits = '1' + digits.slice(1);
             for (const sign of ['', '-', '+']) for (const tail of ['', '!', '.5']) {
               const text = sign + digits + tail;
               asked++;
               if (!Object.is(parseInt(text, radix), parseInt(text + '\\u0100', radix))) wrong++;
             }
           }
         }
         asked + ' ' + wrong + ' ' + (parseInt('1'.repeat(300)) === Number('1'.repeat(300)))
           + ' ' + parseInt('9007199254740993') + ' ' + parseInt('-' + '0'.repeat(40) + '7', 10)",
        "'702 0 true 9007199254740992 -7'",
    );
}

#[test]
fn a_bigint_string_is_digits_alone_after_its_prefix_or_sign() {
    shows("BigInt(' 12 ')", "12n");
    shows("BigInt('-12')", "-12n");
    shows("BigInt('0xfF')", "255n");
    for text in ["0x-5", "0x+5", "0x 5", "- 5", "-0x5", "\\u{85}1"] {
        shows(
            &format!("try {{ BigInt('{text}'); 'parsed' }} catch (e) {{ e.constructor.name }}"),
            "'SyntaxError'",
        );
    }
}

#[test]
fn case_maps_by_the_engines_unicode_and_keeps_a_lone_surrogate() {
    // Unicode 18 gives `ɷ` an uppercase, which Unicode 17 does not.
    shows("'\\u0277'.toUpperCase() === '\\u0277'", "true");
    shows("'ß'.toUpperCase()", "'SS'");
    shows("'İ'.toLowerCase().length", "2");
    shows("'ΑΣ'.toLowerCase()", "'ας'");
    shows("'a\\ud800b'.toUpperCase().charCodeAt(1)", "55296");
}

#[test]
fn the_uri_functions_read_either_width_and_widen_an_answer_where_needed() {
    // Each reads the string at its width, the answer narrow until a unit needs two bytes, and a
    // long one, over what is held outside the cage, goes back to what it was.
    shows(
        "encodeURIComponent('a b\\u00e9\\u4e2d\\ud83d\\ude00;/')",
        "'a%20b%C3%A9%E4%B8%AD%F0%9F%98%80%3B%2F'",
    );
    shows("encodeURI('a b\\u00e9;/?#')", "'a%20b%C3%A9;/?#'");
    shows("encodeURIComponent('\\u4e2dab')", "'%E4%B8%ADab'");
    shows(
        "escape('a b\\u00e9\\u4e2d@*_+-./')",
        "'a%20b%E9%u4E2D@*_+-./'",
    );
    shows(
        "decodeURIComponent('ab%C3%A9c%E4%B8%AD%F0%9F%98%80%3B') === 'ab\\u00e9c\\u4e2d\\ud83d\\ude00;'",
        "true",
    );
    shows(
        "decodeURI('%3B%2f%41%e4%b8%ad') === '%3B%2fA\\u4e2d'",
        "true",
    );
    shows(
        "decodeURIComponent('\\u4e2d%41\\u00e9') === '\\u4e2dA\\u00e9'",
        "true",
    );
    shows("decodeURIComponent('%41\\u4e2d') === 'A\\u4e2d'", "true");
    shows(
        "unescape('ab%E9%u4E2Dc%zz%u12') === 'ab\\u00e9\\u4e2dc%zz%u12'",
        "true",
    );
    shows("unescape('\\u4e2d%41') === '\\u4e2dA'", "true");
    for bad in [
        "encodeURIComponent('a\\ud800b')",
        "encodeURI('\\udc00')",
        "encodeURI('a\\ud800')",
        "decodeURIComponent('%E4%B8')",
        "decodeURIComponent('%E4%B8%4')",
        "decodeURIComponent('%C0%80')",
        "decodeURIComponent('%ED%A0%80')",
        "decodeURIComponent('%80')",
        "decodeURI('%zz')",
    ] {
        shows(
            &format!("try {{ {bad}; 'decoded' }} catch (e) {{ e.name }}"),
            "'URIError'",
        );
    }
    shows(
        "const s = 'x\\u00e9\\u4e2d\\ud83d\\ude00'.repeat(3000) + 'y '.repeat(5000); \
         [decodeURIComponent(encodeURIComponent(s)) === s, decodeURI(encodeURI(s)) === s, \
         unescape(escape(s)) === s, encodeURIComponent(s).length, escape(s).length].join()",
        "'true,true,true,104000,86000'",
    );
}

#[test]
fn a_replacer_list_is_deduplicated_in_time_linear_in_it() {
    // Each name was looked for among the names before it, which took seconds for a long list. The
    // first of each name keeps its place, and a number names its string.
    let started = std::time::Instant::now();
    shows(
        "JSON.stringify({ k1: 1, k3: 3, 5: 5 }, [...Array.from({ length: 400000 }, (_, i) => 'k' + (i % 200000)), 'k1', 5, '5'])",
        "'{\"k1\":1,\"k3\":3,\"5\":5}'",
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_string_is_made_well_formed_in_one_pass() {
    // Each lone surrogate was found by a search from the start, a pass over the string for every
    // one, which took minutes for a million. Pairs stay, either half alone becomes U+FFFD, at the
    // ends too, and a string with nothing alone is its own answer.
    let hex =
        "(s) => [...Array(s.length).keys()].map((i) => s.charCodeAt(i).toString(16)).join('.')";
    shows(
        &format!(
            "({hex})('\\udc00a\\ud83d\\ude00\\ud800\\ud800\\udc00\\udc00b\\ud800'.toWellFormed())"
        ),
        "'fffd.61.d83d.de00.fffd.d800.dc00.fffd.62.fffd'",
    );
    shows(
        "const s = 'a\\ud83d\\ude00'; s.toWellFormed() === s",
        "true",
    );
    let started = std::time::Instant::now();
    shows(
        "const t = 'a\\ud800'.repeat(1000000).toWellFormed(); t.length + ' ' + t.isWellFormed() + ' ' + t.charCodeAt(1999999).toString(16)",
        "'2000000 true fffd'",
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_long_run_of_digits_is_read_exactly_in_time_linear_in_it() {
    // Every radix's digits around where a double's range ends, read as `Number(BigInt)` reads them,
    // which the standard rounds exactly, so a radix that may be approximated is exact here too. The
    // digits were gathered into a number one at a time over the whole of it, minutes for a long run.
    shows(
        "let seed = 7; const digit = (r) => (seed = (seed * 1103515245 + 12345) % 2147483648) % r;
         let wrong = [];
         for (let r = 2; r <= 36; r++) {
           const near = Math.ceil(1024 / Math.log2(r));
           for (const length of [near - 2, near - 1, near, near + 1, near + 2, 40, 80]) {
             for (let round = 0; round < 4; round++) {
               let text = (1 + digit(r - 1)).toString(r), exact = BigInt(parseInt(text, r));
               for (let i = 1; i < length; i++) { const d = round === 0 ? r - 1 : digit(r); text += d.toString(r); exact = exact * BigInt(r) + BigInt(d); }
               const n = Number(exact);
               if (parseInt('000' + text, r) !== n) wrong.push(r + ':' + length);
             }
           }
         }
         wrong.join() || 'exact'",
        "'exact'",
    );
    let started = std::time::Instant::now();
    shows(
        "let v = 0; for (let i = 0; i < 50; i++) v += parseInt('7'.repeat(100000)) + parseInt('6'.repeat(20000), 7); v",
        "Infinity",
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_copy_of_a_plain_array_reads_as_the_walk_over_it_does() {
    // `with`, `toSpliced` and `toReversed` copy a plain array off its run. A hole reads as
    // `undefined` and comes out present, an element on the prototype or behind a getter is read
    // as a walk reads it, and a run an index's `valueOf` shortened is read at the length asked
    // first, its missing end as `undefined`.
    shows(
        "const h = [1, , 3], out = [JSON.stringify(h.with(0, 9)), JSON.stringify(h.toSpliced(1, 0, 'x')), JSON.stringify(h.toReversed()), 1 in h.toReversed(), 1 in h.with(0, 0)];
         const g = [1, 2, 3]; Object.defineProperty(g, 1, { get() { return 'got'; } }); out.push(JSON.stringify(g.with(0, 0)), JSON.stringify(g.toReversed()));
         const v = [1, 2, 3, 4]; out.push(JSON.stringify(v.with({ valueOf() { v.length = 2; return 0; } }, 'n')));
         const p = [1, 2, 3, 4]; out.push(JSON.stringify(p.with({ valueOf() { p.pop(); p.pop(); return 0; } }, 'p')));
         const w = [1, 2, 3, 4]; out.push(JSON.stringify(w.toSpliced({ valueOf() { w.length = 1; return 1; } }, 1)));
         out.push(JSON.stringify([1.5, 2.5].with(0, 'a')), JSON.stringify([1, 2].toSpliced(1, 0, {}, 2.5)), JSON.stringify([0.5, , 1.5].toReversed()));
         out.join(' ')",
        "'[9,null,3] [1,\"x\",null,3] [3,null,1] true true [0,\"got\",3] [3,\"got\",1] [\"n\",2,null,null] [\"p\",2,null,null] [1,null,null] [\"a\",2.5] [1,{},2.5,2] [1.5,null,0.5]'",
    );
    // An element on the prototype turns the copy off for the rest of the program, so it is asked
    // of an engine of its own.
    shows(
        "Array.prototype[1] = 'proto'; [JSON.stringify([1, , 3].with(0, 9)), JSON.stringify([1, , 3].toReversed())].join(' ')",
        "'[9,\"proto\",3] [3,\"proto\",1]'",
    );
}

#[test]
fn a_template_replace_of_an_untouched_expression_says_what_the_general_one_does() {
    // An untouched expression's template is read once and filled from each match's spans, a name
    // by the group of it that took part, an expression given an `exec` of its own takes the
    // general path, and the two give the same answer, `lastIndex` and the legacy statics for every
    // template, expression and subject.
    shows(
        r#"const templates = ['$1', '$2$1', '[$&]', '$`|', "|$'", '$$', '$', 'a$', '$0', '$00', '$01', '$10', '$11', '$12', '$99', '$100', '$<x>', '$<', '$$1', '$$$1', '$&$&', "$`$'", 'x$3y', '$1$2$3$4$5$6$7$8$9$10$11', '$<y>', '$<z>', '$<x', '$<>', '[$<x>$<y>]'];
const patterns = [/a/g, /(a)/g, /(a)(b)?/g, /(a)|(b)/g, /x*/g, /(?:)/g, /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)/g, /b/, /(b)(c)/y, /(\u{1F600})/gu, /()/g, /a/gy, /(?<x>a)/g, /(?<x>a)|(?<x>b)/g, /(?<x>a)(?<y>b)?/g];
const subjects = ['', 'abc', 'aaa', 'xabcabcx', 'ab\u{1F600}ba', 'abcdefghijk abcdefghijk', 'bca'];
let wrong = 0, total = 0;
for (const template of templates) for (const pattern of patterns) for (const subject of subjects) {
  const fast = new RegExp(pattern.source, pattern.flags);
  const slow = new RegExp(pattern.source, pattern.flags);
  slow.exec = RegExp.prototype.exec;
  fast.lastIndex = slow.lastIndex = 1;
  let a, b;
  try { a = subject.replace(fast, template) + '|' + fast.lastIndex + '|' + RegExp.$1 + RegExp.lastMatch; } catch (e) { a = e.name; }
  try { b = subject.replace(slow, template) + '|' + slow.lastIndex + '|' + RegExp.$1 + RegExp.lastMatch; } catch (e) { b = e.name; }
  total++;
  if (a !== b) { wrong++; if (wrong < 10) print('DIFF', JSON.stringify(template), pattern, JSON.stringify(subject), JSON.stringify(a), JSON.stringify(b)); }
}
total + ' ' + wrong"#,
        "'3045 0'",
    );
}

#[test]
fn a_typed_array_made_from_an_array_holds_what_element_writes_would() {
    // Construction, `from` and `set` read a plain array's run straight into the bytes. Each leaves
    // what writing the elements one at a time leaves, for runs of ints, of doubles held as a double
    // run or as values, mixed, and with an object or a hole after numbers, the last one included.
    shows(
        "const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, Float16Array];
         const numbers = [0, -0, 1, -1, 127, 128, 255, 256, -129, 65535, 65536, 2 ** 31 - 1, 2 ** 31, -(2 ** 31), 2 ** 32 + 5, 0.5, 1.5, 2.5, -0.5, 254.5, 255.5, 1.1, NaN, Infinity, -Infinity, 1e21, 2 ** 53 + 2, 5e-324];
         const ints = numbers.filter((n) => Number.isInteger(n) && Math.abs(n) < 2 ** 30);
         const pushed = []; for (const n of numbers) pushed.push(n + 0.25);
         const mapped = numbers.map((n) => n * 1);
         let calls = 0;
         const counted = { valueOf() { calls++; return 7; } };
         const small = [0, 1, -1, 127, 128, 255, 256, -129, 65535, 65536, 2 ** 30];
         const sources = [small, ints, pushed, mapped, numbers.concat(ints), [1, 2.5, counted, 4], [1, 2.5, counted], [1.5, , 3.5]];
         let asked = 0, wrong = 0;
         for (const K of kinds) for (const source of sources) {
           const want = new K(source.length);
           for (let i = 0; i < source.length; i++) want[i] = source[i];
           const into = new K(source.length + 3);
           into.set(source, 3);
           const made = [new K(source), K.from(source), into.subarray(3)];
           for (const got of made) for (let i = 0; i < source.length; i++) {
             asked++;
             if (!Object.is(got[i], want[i])) wrong++;
           }
           if (into[0] !== 0 || into[1] !== 0 || into[2] !== 0) wrong++;
         }
         asked + ' ' + wrong + ' ' + calls",
        "'3810 0 80'",
    );
}

#[test]
fn a_typed_search_compares_as_the_elements_are_stored() {
    // `indexOf` and `includes` look for a number in the stored elements, one no kind can hold being
    // in none of its arrays, and answer as a walk with `===` and with SameValueZero does, both zeros
    // a zero and NaN only for `includes`.
    shows(
        "const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, Float16Array];
         const probes = [0, -0, 1, -1, 127, 128, 255, 256, -128, -129, 65535, 65536, 2 ** 31 - 1, 2 ** 31, -(2 ** 31), 2 ** 32 - 1, 2 ** 32, 0.5, 1.1, 0.1, NaN, Infinity, -Infinity, 3.4028234663852886e38, 2 ** -149, 16777217];
         const values = [0, -0, 1, -1, 127, 128, 255, -128, 65535, 2 ** 31 - 1, 0.5, 1.1, 0.1, NaN, Infinity, -Infinity, 3.4028234663852886e38, 2 ** -149, 16777216, 7];
         let wrong = 0, asked = 0;
         for (const K of kinds) {
           const t = new K(values.length * 2); t.set(values, 3);
           for (const p of probes) for (const from of [0, 10]) {
             let index = -1, has = false;
             for (let i = from; i < t.length; i++) { if (index < 0 && t[i] === p) index = i; if (t[i] === p || (t[i] !== t[i] && p !== p)) has = true; }
             asked++;
             if (t.indexOf(p, from) !== index || t.includes(p, from) !== has) wrong++;
           }
         }
         asked + ' ' + wrong",
        "'520 0'",
    );
}

#[test]
fn a_lazily_compiled_method_reaches_every_private_name_it_names() {
    // Each method's body is read once and compiled at its first call from what the class left
    // around it. Each reaches only the private names it writes, or any through an `eval`.
    let source = "class A {
          #x = 1; #y = 2; static #s = 3;
          #m() { return this.#x + 10; }
          get #g() { return this.#y * 2; }
          set #g(v) { this.#y = v; }
          static #sm() { return A.#s; }
          read() { return this.#x + this.#m() + this.#g; }
          nested() { return [1].map(() => this.#x + (function (o) { return o.#y; })(this)).join(); }
          inCheck(o) { return #x in o; }
          optional(o) { return o?.#x; }
          write(v) { this.#g = v; return this.#y; }
          evalRead() { return eval('this.#x + this.#y'); }
          arrowEval() { return (() => eval('this.#m()'))(); }
          static stat() { return A.#sm() + A.#s; }
          inner() { const self = this; class B { #z = 5; get(o) { return o.#x + this.#z; } } return new B().get(self); }
          refused() { try { this.#m = 1; return 'written'; } catch (e) { return e.constructor.name; } }
          field = () => this.#x + this.#y;
          static { A.peek = (o) => o.#m(); }
        }
        const a = new A();
        [a.read(), a.nested(), a.inCheck(a), a.inCheck({}), a.optional(a), String(a.optional(null)),
         a.write(7), a.evalRead(), a.arrowEval(), A.stat(), a.inner(), a.refused(), a.field(),
         A.peek(a)].join(' ')";
    let answer = run(source);
    assert_eq!(
        answer, "'16 3 true false 1 undefined 7 8 11 6 6 TypeError 8 11'",
        "{source}"
    );
}

#[test]
fn an_instance_of_a_class_of_many_private_methods_is_made_in_linear_time() {
    use std::fmt::Write as _;
    // Each private method was asked of the list of those installed before it, on every instance.
    let mut source = String::from("class C { ");
    for at in 0..60_000 {
        write!(source, "#p{at}() {{}} ").expect("a String takes every write");
    }
    source.push_str("read() { return this.#p59999 !== undefined; } } globalThis.C = C; 0");
    let mut engine = Engine::new();
    engine.eval(&source).expect("it defines");
    let started = thread_time();
    let made = engine
        .eval_to_string("let made = 0; for (let i = 0; i < 4; i++) made += new C().read(); made")
        .expect("it makes them");
    let took = thread_time().saturating_sub(started);
    assert_eq!(made, "4");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 400 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_class_of_many_private_methods_compiles_each_body_in_time_linear_in_it() {
    use std::fmt::Write as _;
    // Each body compiled at its first call copied its class's private name lists, and each private
    // write searched the list of its methods.
    let count = 60_000;
    let mut source = String::from("class C { #f = 0; ");
    for at in 0..count {
        write!(source, "#p{at}() {{ return 1; }} ").expect("a String takes every write");
    }
    source.push_str("all() { let s = 0; ");
    for at in 0..count {
        write!(source, "s += this.#p{at}(); ").expect("a String takes every write");
    }
    source.push_str("return s; } write() { ");
    source.push_str(&"this.#f = 1; ".repeat(count));
    source.push_str("return this.#f; } } globalThis.c = new C(); 0");
    let mut engine = Engine::new();
    engine.eval(&source).expect("it defines");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 300 });
    for (call, expected) in [
        ("c.all()", count.to_string()),
        ("c.write()", "1".to_string()),
    ] {
        let started = thread_time();
        let answer = engine.eval_to_string(call).expect("it runs");
        let took = thread_time().saturating_sub(started);
        assert_eq!(answer, expected, "{call}");
        assert!(took < most, "{call} {took:?}");
    }
}

#[test]
fn a_long_pad_is_made_by_doubling_its_filler() {
    // A pad was pushed one filler at a time, ten million pushes for twenty million units of `ab`.
    shows(
        "['x'.padStart(7, 'ab'), 'x'.padEnd(6, 'abc'), 'é'.padStart(4, '€'), 'x'.padEnd(4), \
          'x'.padStart(3, '\\u{1F600}').length, 'abc'.padEnd(2, 'z')].join('|')",
        "'abababx|xabcab|€€€é|x   |3|abc'",
    );
    let mut engine = Engine::new();
    let started = thread_time();
    let said = engine
        .eval_to_string(
            "let n = 0;
             for (let i = 0; i < 5; i++) n += 'x'.padStart(20000000, 'ab').length + 'y'.padEnd(20000000, 'cd').length;
             n",
        )
        .expect("it pads");
    let took = thread_time().saturating_sub(started);
    assert_eq!(said, "200000000");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 6000 } else { 60 });
    assert!(took < most, "{took:?}");
}

#[test]
fn typed_array_from_reads_a_plain_array_and_writes_its_numbers_at_once() {
    // From an array it took the iterator's every step and wrote each element by itself, ten times
    // a typed array made with `new` from the same array.
    // Timed against that, which the same machine slows alike, each the fastest of three tries.
    let mut engine = Engine::new();
    engine
        .eval("globalThis.ints = Array.from({ length: 2000000 }, (_, i) => (i * 7919) % 1000); 0")
        .expect("the array");
    let mut fastest = |make: &str| {
        let mut least = std::time::Duration::MAX;
        for _ in 0..3 {
            let started = thread_time();
            let said = engine
                .eval_to_string(&format!(
                    "(() => {{ let sum = 0;
                     for (let round = 0; round < 5; round++) sum += {make}[1999999];
                     return sum; }})()"
                ))
                .expect("it reads");
            least = least.min(thread_time().saturating_sub(started));
            assert_eq!(said, "405", "{make}");
        }
        least
    };
    let made = fastest("new Float64Array(ints)");
    let from = fastest("Float64Array.from(ints)");
    assert!(from < made * 3, "from {from:?} new {made:?}");
}

#[test]
fn typed_array_from_writes_in_order_around_a_value_that_converts() {
    // The numbers before a value whose `valueOf` runs are written when it runs, and those after it
    // are not, in a subclass whose constructor hands out what it made.
    shows(
        "let made, seen;
         class Kept extends Float64Array { constructor(n) { super(n); made = this; } }
         const odd = { valueOf() { seen = [...made].join(); return 9; } };
         const out = Kept.from([1, 2, odd, 4]);
         const tagged = [5, 6];
         tagged[Symbol.iterator] = function* () { yield 7; yield 8; };
         const set = Int8Array.from(new Set([300, -1]));
         const mapped = Uint8Array.from([1, 2, 3], (x, i) => x * 10 + i);
         [seen, [...out].join(), [...Float32Array.from(tagged)].join(), [...set].join(),
          [...mapped].join(), [...Uint16Array.from('123')].join()].join(' | ')",
        "'1,2,0,0 | 1,2,9,4 | 7,8 | 44,-1 | 10,21,32 | 1,2,3'",
    );
}

#[test]
fn a_refused_private_write_is_placed_by_the_innermost_class_naming_it() {
    // At the name for a method, at the `=` for a field the object lacks.
    let said = run("const column = (code) => {
           try { (0, eval)(code); return 'none'; } catch (e) {
             return e.constructor.name + ':' + /<anonymous>:1:(\\d+)\\)/.exec(e.stack.split('\\n')[1])[1];
           }
         };
         [
           'class A { #m() {} w() { this.#m = 1; } } new A().w()',
           'class A { #f; w(o) { o.#f = 1; } } new A().w({})',
           'class A { #x() {} w() { class B { #x; v(o) { o.#x = 1; } } new B().v({}); } } new A().w()',
           'class A { #x; w() { class B { #x() {} v() { this.#x = 1; } } new B().v(); } } new A().w()',
         ].map(column).join(',')");
    assert_eq!(
        said.trim_matches(['"', '\'']),
        "TypeError:30,TypeError:27,TypeError:51,TypeError:50"
    );
}

#[test]
fn an_object_rest_leaving_out_many_names_copies_in_linear_time() {
    // Each key copied searched the list of the names the pattern took.
    let count = 40_000;
    let names: Vec<String> = (0..count).map(|at| format!("k{at}")).collect();
    let mut engine = Engine::new();
    engine
        .eval(&format!(
            "globalThis.o = {{}}; for (let i = 0; i < {}; i++) o['k' + i] = i;
             globalThis.take = (o) => {{ const {{ {}, ...rest }} = o; return rest; }}; 0",
            2 * count,
            names.join(", ")
        ))
        .expect("it defines");
    let started = thread_time();
    let left = engine
        .eval_to_string("Object.keys(take(o)).length")
        .expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(left, count.to_string());
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 300 });
    assert!(took < most, "{took:?}");
}

#[test]
fn an_eval_declaring_many_vars_in_a_function_finds_each_in_constant_time() {
    // Each name an `eval` declared or read in a function was searched for among those declared
    // before it.
    let count = 40_000;
    let mut engine = Engine::new();
    engine
        .eval(&format!(
            "globalThis.declares = Array.from({{ length: {count} }}, (_, i) => 'var v' + i + ' = ' + i + ';').join('');
             globalThis.reads = 'let s = 0;' + Array.from({{ length: {count} }}, (_, i) => 's += v' + i + ';').join('') + 's';
             globalThis.run = function () {{ eval(declares); delete v0; eval('var v0 = 0'); return eval(reads); }}; 0"
        ))
        .expect("it defines");
    let started = thread_time();
    let sum = engine.eval_to_string("run()").expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(sum, (count * (count - 1) / 2).to_string());
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 300 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_long_list_of_locales_is_made_canonical_in_linear_time() {
    // Each tag was searched for among those kept before it.
    let mut engine = Engine::new();
    engine
        .eval("globalThis.tags = Array.from({ length: 40000 }, (_, i) => 'en-x-' + i.toString(36).padStart(5, '0')); 0")
        .expect("it defines");
    let started = thread_time();
    let kept = engine
        .eval_to_string("Intl.getCanonicalLocales(tags.concat(tags)).length")
        .expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(kept, "40000");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 300 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_sloppy_function_of_many_parameters_maps_its_arguments_in_linear_time() {
    use std::fmt::Write as _;
    // Each parameter a mapped `arguments` shares was asked whether a later one repeats its name, of
    // every later parameter.
    shows(
        "function g(a, a, b) { a = 5; return arguments[0] + ',' + arguments[1] + ',' + arguments[2]; }
         function h(a, b, a) { arguments[2] = 9; return a + ',' + arguments[0]; }
         g(1, 2, 3) + ' ' + h(1, 2, 3)",
        "'1,5,3 9,1'",
    );
    let count = 60_000;
    let mut params = String::new();
    for at in 0..count {
        write!(params, "p{at},").expect("a String takes every write");
    }
    let mut engine = Engine::new();
    engine
        .eval(&format!(
            "globalThis.f = function ({params}) {{ p{last} = 7; return arguments.length + ',' + arguments[{last}]; }}; 0",
            last = count - 1
        ))
        .expect("it defines");
    let started = thread_time();
    let said = engine
        .eval_to_string(&format!("f({})", vec!["1"; count].join(",")))
        .expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(said, format!("'{count},7'"));
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 300 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_function_of_many_parameters_and_declarations_compiles_in_linear_time() {
    use std::fmt::Write as _;
    // Each declaration of the body was asked of the list of parameters, and each parameter a `var`
    // redeclares of the copies planned before it.
    shows(
        "function f(a = 1, b = 2) { var a, b; return a + b; }
         function g(x) { { function x() {} } return typeof x; }
         function h(x) { function x() {} return typeof arguments[0]; }
         f() + ' ' + g(3) + ' ' + h(3)",
        "'3 number function'",
    );
    let count = 40_000;
    let (mut plain, mut defaults, mut functions, mut blocks) =
        (String::new(), String::new(), String::new(), String::new());
    for at in 0..count {
        write!(plain, "p{at},").expect("a String takes every write");
        write!(defaults, "p{at} = 0,").expect("a String takes every write");
        write!(functions, "function g{at}() {{}}").expect("a String takes every write");
        write!(blocks, "{{ function q{at}() {{}} }}").expect("a String takes every write");
    }
    let plain = plain.trim_end_matches(',');
    for (params, body) in [
        (defaults.as_str(), format!("var {plain}; return p0;")),
        (plain, format!("{functions} return arguments.length;")),
        (plain, format!("{blocks} return 1;")),
    ] {
        let mut engine = Engine::new();
        engine
            .eval(&format!(
                "globalThis.f = function ({params}) {{ {body} }}; 0"
            ))
            .expect("it defines");
        let started = thread_time();
        engine.eval("f(1)").expect("it runs");
        let took = thread_time().saturating_sub(started);
        let most =
            std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 120 });
        assert!(took < most, "{took:?} {}", &body[..20]);
    }
}

#[test]
fn block_functions_under_many_lexical_names_compile_in_linear_time() {
    use std::fmt::Write as _;
    // Each block function was asked of the list of every `let` around it whether a `var` of its
    // name would collide (Annex B.3.3).
    shows(
        "function f() { { let a = 1; { function a() {} } } return typeof a; }
         function g() { { { function b() {} } } return typeof b; }
         function h() { { let c; } { function c() {} } return typeof c; }
         function k() { for (let d of [1]) { function d() {} } return typeof d; }
         function m() { switch (1) { case 0: let e; case 1: { function e() {} } } return typeof e; }
         [f(), g(), h(), k(), m()].join()",
        "'undefined,function,function,undefined,undefined'",
    );
    let count = 40_000;
    let (mut lets, mut functions) = (String::new(), String::new());
    for at in 0..count {
        write!(lets, "let b{at} = {at};").expect("a String takes every write");
        write!(functions, "{{ function q{at}() {{}} }}").expect("a String takes every write");
    }
    let mut engine = Engine::new();
    engine
        .eval(&format!(
            "globalThis.f = function () {{ {{ {lets} {{ {functions} }} }} return typeof q0; }}; 0"
        ))
        .expect("it defines");
    let started = thread_time();
    let said = engine.eval_to_string("f()").expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(said, "'function'");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 120 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_block_function_named_arguments_writes_the_arguments_binding_once_evaluated() {
    // The object stays until the declaration is evaluated (B.3.2.1), and a parameter of that name
    // keeps the caller's value.
    shows(
        "(function () { var before = String(arguments); { function arguments() {} } return before + '|' + String(arguments); })()",
        "'[object Arguments]|function arguments() {}'",
    );
    shows(
        "(function (arguments) { { function arguments() {} } return arguments; })(7)",
        "7",
    );
    shows(
        "(function (a = 1) { { function arguments() {} } return typeof arguments; })()",
        "'function'",
    );
}

#[test]
fn escaped_get_and_set_name_fields_rather_than_accessors() {
    shows(
        "class C {\n  \\u0067et\n  a = 1;\n  static \\u0073et\n  b = 2;\n} Object.keys(new C()) + '|' + Object.keys(C)",
        "'get,a,b|set'",
    );
}

#[test]
fn arguments_may_label_a_statement_in_a_class_field() {
    shows(
        "class C { x = () => { arguments: for (;;) { break arguments; } return 1; }; } new C().x()",
        "1",
    );
}

#[test]
fn a_sort_by_a_script_comparator_orders_as_the_native_timsort_does() {
    let source = r"
        function lcg(seed) { var s = seed >>> 0; return function () { s = (Math.imul(s, 1664525) + 1013904223) >>> 0; return s; }; }
        var h = 0;
        function mix(x) { h = (Math.imul(h ^ x, 0x9e3779b1) + 0x7f4a7c15) | 0; }
        var sizes = [0, 1, 2, 3, 24, 25, 26, 31, 32, 33, 63, 64, 65, 100, 127, 128, 129, 200, 300, 513, 1000, 2047, 4096, 5000];
        for (var si = 0; si < sizes.length; si++) {
          var n = sizes[si];
          for (var shape = 0; shape < 6; shape++) {
            var rnd = lcg(n * 31 + shape), a = [];
            for (var i = 0; i < n; i++) {
              var v = shape === 0 ? rnd() % 50 : shape === 1 ? i : shape === 2 ? n - i : shape === 3 ? (i % 7 ? i : rnd() % n) : shape === 4 ? (i < n / 2 ? i * 2 : (i - n / 2) * 2 + 1) : rnd();
              a.push({ k: v, i: i });
            }
            var b = a.slice().sort(function (x, y) { return x.k - y.k; });
            for (var i = 0; i < b.length; i++) { mix(b[i].k); mix(b[i].i); }
            var c = a.slice().sort(function (x, y) { return ((x.k * 7 + y.k * 13 + x.i) % 3) - 1; });
            for (var i = 0; i < c.length; i++) mix(c[i].i);
            var d = a.slice().sort(function (x, y) { return (x.k + y.i) % 5 === 0 ? NaN : y.k - x.k; });
            for (var i = 0; i < d.length; i++) mix(d[i].i);
            var e = a.map(function (x) { return x.k; }).sort(function (x, y) { return x < y ? -1 : x > y ? 1 : 0; });
            for (var i = 0; i < e.length; i++) mix(e[i]);
          }
        }
        var thrown = 0; try { [5, 3, 9, 1, 7, 2, 8, 6, 4, 0, 11, 13, 12, 15, 14, 19, 18, 17, 16, 10, 25, 24, 23, 22, 21, 20, 26, 27, 28, 29].sort(function (x, y) { if (x === 13) throw new Error('t'); return x - y; }); } catch (err) { thrown = 1; }
        h + ',' + thrown
    ";
    shows(source, "'-1783734776,1'");
}

#[test]
fn parse_int_reads_a_short_decimal_string_as_the_long_way_would() {
    shows(
        "['0','-7','+7','007','12abc','123456789','1234567890','0x10','00x1','-','  12'].map(s => parseInt(s) + '/' + parseInt(s, 10)).join(' ') + ' ' + Object.is(parseInt('-0', 10), -0)",
        "'0/0 -7/-7 7/7 7/7 12/12 123456789/123456789 1234567890/1234567890 16/0 0/0 NaN/NaN 12/12 true'",
    );
}

#[test]
fn parse_int_and_parse_float_read_a_narrow_string_as_the_long_way_would() {
    shows(
        "['3.14', '  -2.5e3xyz', '.5', '5.', '+.5e-2', '-.e5', '.', '', '1e', '1e+5', '5.e3', 'Infinityx', '-Infinity', '+-1', '0x10', '12px', '\\u00a0 7.25', '1.2.3', '1e1000', '\\u2003 8', '9007199254740993', '.e1']\
         .map(s => parseFloat(s)).join(' ') + ' ' + Object.is(parseFloat('-0'), -0)",
        "'3.14 -2500 0.5 5 0.005 NaN NaN NaN 1 100000 5000 Infinity -Infinity NaN 0 12 7.25 1.2 Infinity 8 9007199254740992 NaN true'",
    );
    shows(
        "[16, 36, 2, 37].map(r => ['ff', '7fffffff', '80000000', 'zz', '-1a', '0x1f', 'g', '  a', '+', '101', '-2147483648', '-0x10'].map(s => parseInt(s, r)).join(' ')).join(' | ') + ' ' + Object.is(parseInt('-0', 16), -0)",
        "'255 2147483647 2147483648 NaN -26 31 NaN 10 NaN 257 -142929835592 -16 | 555 582133790427 626913312768 1295 -46 42819 16 10 NaN 1297 -206269972826552 -42804 | NaN NaN NaN NaN -1 0 NaN NaN NaN 5 NaN 0 | NaN NaN NaN NaN NaN NaN NaN NaN NaN NaN NaN NaN true'",
    );
}

#[test]
fn numbers_sort_by_their_text_made_once() {
    shows(
        "[10, 9, 1, -0, 0, 2.5, -3, NaN, Infinity, -Infinity, 100, 1e21, 1e-7, 0.1].sort().map(x => Object.is(x, -0) ? '-0' : String(x)).join(' ')",
        "'-3 -Infinity -0 0 0.1 1 10 100 1e+21 1e-7 2.5 9 Infinity NaN'",
    );
    shows(
        "[10, 9, 1, 100, 2.5, -3, 1e21, 0.1].sort().join(' ') + '|' + ['b', 'a', 'ab', ''].sort().join(',')",
        "'-3 0.1 1 10 100 1e+21 2.5 9|,a,ab,b'",
    );
}

#[test]
fn a_short_join_writes_each_integer_once_in_place() {
    shows(
        "var a = [-5, 0, 12, -2147483648, 2147483647, 7, 'x', 100]; String(a) + '|' + a.join('::') + '|' + ('[' + [1, -1, 10] + ']')",
        "'-5,0,12,-2147483648,2147483647,7,x,100|-5::0::12::-2147483648::2147483647::7::x::100|[1,-1,10]'",
    );
    shows(
        "var l = []; for (var i = 0; i < 60; i++) l.push(i * 12345 - 99999); l.join().length + '|' + l.join().slice(-20)",
        "'410|603666,616011,628356'",
    );
}

#[test]
fn an_arrays_to_string_runs_the_join_in_place_until_the_program_replaces_it() {
    // Elements with their own `toString`, a hole, a nested array and one piece, then a `join` of
    // the program's own that `toString` must call.
    shows(
        "class R { constructor(n) { this.n = n; } toString() { return '<' + this.n + '>'; } } var a = [new R(1)], b = [new R(2), null, 'x']; var before = String(a) + '|' + b + '|' + [] + '|' + [[new R(3)]] + '|' + ['solo'].join('-'); Array.prototype.join = function () { return 'mine:' + this.length; }; before + '|' + String(a) + '|' + ('' + b) + '|' + [[1]]",
        "'<1>|<2>,,x||<3>|solo|mine:1|mine:3|mine:1'",
    );
}

#[test]
fn a_typed_arrays_join_writes_each_number_as_its_string() {
    // Every form a number's text takes, set against the string each element makes on its own.
    shows(
        "var f = new Float64Array([0, -0, 1.5, NaN, Infinity, -Infinity, 1e21, 1e-7, 0.1, 123456789.125, -2147483649, 5e-324]); f.join() + '|' + (f.join() === Array.from(f, String).join())",
        "'0,0,1.5,NaN,Infinity,-Infinity,1e+21,1e-7,0.1,123456789.125,-2147483649,5e-324|true'",
    );
    shows(
        "var g = new Float32Array([0.1, 16777217, -3.5]); g.join(' :: ') + '|' + String(g) + '|' + (String(g) === Array.from(g, String).join())",
        "'0.10000000149011612 :: 16777216 :: -3.5|0.10000000149011612,16777216,-3.5|true'",
    );
    shows(
        "new Int8Array([-128, 0, 127]).join('') + '|' + new Uint32Array([4294967295, 7]).join() + '|' + new Uint8ClampedArray([300, -5]).join('\\u{1F600}')",
        "'-1280127|4294967295,7|255\u{1F600}0'",
    );
    // A `BigInt` array's elements keep their own way to a string.
    shows(
        "new BigInt64Array([-9223372036854775808n, 0n, 12n]).join() + '|' + new BigUint64Array([18446744073709551615n]).join()",
        "'-9223372036854775808,0,12|18446744073709551615'",
    );
    // An element gone with a shrunk buffer reads as nothing, the separators stay.
    shows(
        "var b = new ArrayBuffer(4, { maxByteLength: 8 }); var t = new Uint8Array(b); t.set([1, 2, 3, 4]); t.join({ toString() { b.resize(2); return '-'; } })",
        "'1-2--'",
    );
}

#[test]
fn concat_copies_holes_as_holes_until_a_prototype_has_an_element() {
    shows(
        "const a = Array(3); a[0] = 'x'; a[1] = 'y'; a[2] = 'z'; ['e'].concat(a).join()",
        "'e,x,y,z'",
    );
    shows(
        "const r = [1, , 3].concat([, 5]); [r.length, 1 in r, 3 in r, r[4]].join()",
        "'5,false,false,5'",
    );
    shows(
        "const r = [1.5, , 2.5].concat([0.5]); [r.length, 1 in r, r[2], r[3]].join()",
        "'4,false,2.5,0.5'",
    );
    shows(
        "Array.prototype[1] = 'up'; const r = [1, , 3].concat([4]); [1 in r, r[1]].join()",
        "'true,up'",
    );
}

/// An iterator that never says it is done.
const ENDLESS: &str =
    "({ [Symbol.iterator]() { return { next() { return { value: 1, done: false }; } }; } })";

#[test]
fn a_list_claiming_a_long_length_is_read_under_the_step_budget() {
    // Each reads every index below the length the list claims, holes too, which a host must be
    // able to stop.
    for source in [
        "Intl.getCanonicalLocales({ length: 2 ** 53 - 1 })",
        "new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]), { builtins: { length: 2 ** 32 - 1 } })",
        "Array.prototype.join.call({ length: 2 ** 32 }, '')",
        "Array.prototype.toLocaleString.call({ length: 2 ** 28 })",
        "Uint8Array.from({ length: 2 ** 28 })",
        "const [...rest] = { [Symbol.iterator]() { const result = { value: 1, done: false }; return { next() { return result; } }; } }",
    ] {
        let mut engine = Engine::new();
        engine.set_step_budget(1_000_000);
        assert!(engine.eval(source).is_err(), "the steps stop {source}");
    }
    // Its next is a function without a loop, so the walk itself is what counts, and it ends the
    // program where no rejection handler hears of it.
    let mut engine = Engine::new();
    engine.set_step_budget(1_000_000);
    let walked = engine.eval_to_string(&format!(
        "let seen; Promise.all({ENDLESS}).catch(error => {{ seen = error.name; }}); 'walked'"
    ));
    assert_eq!(
        walked.map_err(|error| error.to_string()),
        Err(rockjumper::host::OUT_OF_STEPS.to_string())
    );
    assert!(engine.is_out_of_steps());
}

#[test]
fn a_combinator_answers_as_many_values_as_it_walked_of_an_array_changed_on_the_way() {
    // The walk asks an array's length at each step, and a `then` getter run by `Promise.resolve`
    // shortens or lengthens the array under it.
    let mut engine = Engine::new();
    engine
        .eval(
            "var log = [];
             const show = (v) => v.length + ' ' + Array.from(v, (x) => typeof x === 'string' ? x : typeof x).join(',');
             const shrink = [Promise.resolve('a'), { get then() { shrink.length = 2; return undefined; } }, 'gone'];
             const grow = [Promise.resolve('a'), { get then() { grow.push('new'); return undefined; } }];
             const settled = [Promise.resolve('a'), { get then() { settled.length = 2; return undefined; } }, 'gone'];
             const anyOf = [Promise.reject('x'), { get then() { anyOf.length = 2; return (_, no) => no('y'); } }, 'gone'];
             Promise.all(shrink).then((v) => log.push('shrink ' + show(v)));
             Promise.all(grow).then((v) => log.push('grow ' + show(v)));
             Promise.allSettled(settled).then((v) => log.push('settled ' + v.length + ' ' + v.map((x) => x.status).join(',')));
             Promise.any(anyOf).catch((e) => log.push('any ' + show(e.errors)));",
        )
        .expect("it runs");
    assert_eq!(
        engine.eval_to_string("log.join('; ')").expect("it runs"),
        "'shrink 2 a,object; grow 3 a,object,new; settled 2 fulfilled,fulfilled; any 2 x,y'"
    );
}

#[test]
fn a_destructured_rest_keeps_every_value_a_generator_gave_it() {
    // Each `next` resumes a loop, whose back edges collect, while the values gathered so far are
    // held by nothing the program can reach.
    let mut engine = Engine::new();
    engine.stress_gc(50);
    shows_in(
        &mut engine,
        "function* made() { for (let i = 0; i < 3000; i++) yield { i, text: 'v' + i }; }\n\
         const [first, ...rest] = made();\n\
         let wrong = 0; for (let i = 0; i < rest.length; i++) if (rest[i].i !== i + 1 || rest[i].text !== 'v' + (i + 1)) wrong++;\n\
         [first.i, rest.length, wrong].join()",
        "'0,2999,0'",
    );
}

#[track_caller]
fn shows_in(engine: &mut Engine, source: &str, expected: &str) {
    let answer = engine
        .eval_to_string(source)
        .unwrap_or_else(|error| format!("!{error}"));
    assert_eq!(answer, expected, "{source}");
}

#[test]
fn an_iterator_helper_walk_holds_one_root_for_all_its_turns() {
    // The walk allocates nothing, so no collection would ever weigh a root list grown by a turn.
    let mut engine = Engine::new();
    engine.eval("1").expect("the engine runs");
    let before = engine.memory();
    let walked = engine.eval_to_string(
        "let left = 2000000; const result = { value: 1, done: false }, last = { value: undefined, done: true };\n\
         const counting = { next() { return left-- > 0 ? result : last; } };\n\
         Iterator.prototype.forEach.call(counting, () => {}); left = 2000000;\n\
         Iterator.prototype.reduce.call(counting, (a) => a, 0); 'walked'",
    );
    assert!(matches!(walked.as_deref(), Ok("'walked'")), "{walked:?}");
    let grown = engine.memory().saturating_sub(before);
    assert!(grown < 8 << 20, "{} MB more held", grown >> 20);
}

#[test]
fn new_of_a_bound_function_is_its_targets_alone() {
    // Only the target reads `new.target`'s `prototype`, a bound function's own never, and the
    // target's `new.target` is the one handed on.
    shows(
        "function f() { seen.push(new.target === f ? 'f' : 'other', [...arguments].join('')) }
         var seen = [], gets = 0;
         const nt = new Proxy(function () {}, { get(t, k) { if (k === 'prototype') gets++; return Reflect.get(t, k) } });
         const b1 = f.bind(1, 'a'), b2 = b1.bind(2, 'b'), b = b2.bind(3, 'c');
         let own = 0;
         for (const each of [b1, b2, b]) Object.defineProperty(each, 'prototype', { get() { own++ } });
         const made = Reflect.construct(b, ['d'], nt);
         new b('e');
         [gets, own, Object.getPrototypeOf(new b()) === f.prototype, seen.join(' ')].join()",
        "'1,0,true,other abcd f abce f abc'",
    );
    // A chain of any length is walked once, its arguments innermost first.
    shows(
        "function g() { return { n: arguments.length, first: arguments[0], last: arguments[arguments.length - 1] } }
         let deep = function () { return this }, counted = g;
         for (let i = 0; i < 200000; i++) deep = deep.bind(i);
         for (let i = 0; i < 1000; i++) counted = counted.bind(null, i);
         const made = new counted(), called = counted();
         [typeof new deep(), +deep(), made instanceof Object, called.n, called.first, called.last].join()",
        "'object,0,true,1000,0,999'",
    );
}

#[test]
fn instanceof_a_bound_function_asks_its_targets_own_hook() {
    shows(
        "function f() {} Object.defineProperty(f, Symbol.hasInstance, { value: () => true });
         let reads = 0; function g() {}
         Object.defineProperty(g, Symbol.hasInstance, { get() { reads++; return Function.prototype[Symbol.hasInstance] } });
         function h() {} Object.defineProperty(h, Symbol.hasInstance, { value: 1 });
         let refused; try { ({}) instanceof h.bind(null) } catch (e) { refused = e.name }
         [({}) instanceof f.bind(null), ({}) instanceof f.bind(null).bind(null),
          Function.prototype[Symbol.hasInstance].call(f.bind(null), {}),
          new g() instanceof g.bind(null).bind(null), reads, refused].join()",
        "'true,true,true,true,1,TypeError'",
    );
    // A chain of any length is followed without a native call per link.
    shows(
        "let F = function () {}; const o = new F();
         for (let i = 0; i < 200000; i++) F = F.bind(null);
         [o instanceof F, ({}) instanceof F].join()",
        "'true,false'",
    );
}

#[test]
fn a_greedy_loop_backtracks_over_two_million_units() {
    // A choice for each turn of the loop, and with a capture an undone write for each too.
    shows(
        "const text = 'ab'.repeat(1e6);
         [/^(?:a|b)*$/.test(text), /^(a|b)*$/.exec(text)[1], /(?:a|b)*c/.test(text.slice(0, 2000))].join()",
        "'true,b,false'",
    );
}

#[test]
fn one_regexp_attempt_runs_as_long_as_it_takes() {
    // A lazy turn and a greedy one at each of twenty-one million units, more steps than one attempt
    // was once allowed. By the loop at the first search and by machine code at the second.
    shows(
        "const text = 'x'.repeat(2.1e7);
         const lazy = /^[xy]*?$/, turns = /^(?:x+y?)*$/;
         [lazy.test(text), lazy.test(text), turns.test(text), turns.test(text)].join()",
        "'true,true,true,true'",
    );
}

#[test]
fn a_long_first_search_goes_on_in_machine_code() {
    // The loop takes a pattern's first search, but one that runs long pauses and is compiled, so
    // a cubic search ends in a fraction of the time the loop takes. Timed against the loop in the
    // same process, which a busy machine slows as much.
    let took = |compiling: bool| {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        let begun = std::time::Instant::now();
        let answer = engine
            .eval_to_string("/a*a*b/.test('a'.repeat(1500))")
            .expect("the search runs");
        assert_eq!(answer, "false");
        begun.elapsed()
    };
    let (compiled, looped) = (took(true), took(false));
    assert!(
        compiled * 5 < looped,
        "compiled {compiled:?}, the loop alone {looped:?}"
    );
}

#[test]
fn own_property_names_come_from_the_layout_only_where_it_holds_every_key() {
    // Hidden, symbol, index, deleted and accessor keys each keep the walk, and the array handed back
    // is the caller's own.
    shows(
        include_str!("data/own-property-names.js"),
        "'a.b.c.d a.b.c.d a.b.c.d.pushed a.b.c.d a.b.c.d.h a.b.c.d 0.1.a a.c g.x n.m f.g  0.1.length  \
         0.1.length x.z 39 TypeError'",
    );
}

#[test]
fn significant_digits_round_half_up_and_the_shortest_takes_the_even_digit() {
    // Ties round to the larger digit by a shift and by a division, carries gain a place, the
    // magnitudes past 128 bits take the long way, and the shortest digits pick the even of two
    // that are as close, as `ToString` does.
    shows(
        "[(1.25).toPrecision(2), (125).toPrecision(2), (0.000001).toPrecision(2), (1e-7).toPrecision(1),
          (123456).toPrecision(2), (999.96).toPrecision(4), (99999.5).toPrecision(5),
          (2 ** 64).toPrecision(21), (5e-324).toPrecision(3), (3.4e38).toPrecision(39),
          (-2.5).toExponential(0), (0.125).toExponential(1), (655643983511254.25).toExponential(),
          (100).toExponential(), (0.00012).toExponential(), (-0).toExponential(),
          (-1.5e21).toExponential(), (5e-324).toExponential()].join()",
        "'1.3,1.3e+2,0.0000010,1e-7,1.2e+5,1000,1.0000e+5,18446744073709551616.0,4.94e-324,\
         339999999999999996123846586046231871488,-3e+0,1.3e-1,6.556439835112542e+14,1e+2,1.2e-4,\
         0e+0,-1.5e+21,5e-324'",
    );
}

#[test]
fn a_long_run_of_prefix_operators_is_read_and_compiled_in_a_loop() {
    // Read and compiled in a loop, a run nests no deeper than one operator, and a long chain of
    // `await`, read one level at a time, ends with the error deep nesting gives, not past the stack.
    shows(
        "const awaits = (() => { try { (0, eval)('(async () => ' + 'await '.repeat(1e6) + '1)'); return 'read'; }
                                catch (e) { return e.name; } })();
         [(0, eval)('!-~'.repeat(100000) + '1'), (0, eval)('typeof '.repeat(50000) + 'Math'), awaits].join()",
        "'false,string,RangeError'",
    );
}

#[test]
fn a_scope_captures_past_sixty_five_thousand_bindings() {
    // Every binding of the function is captured, by the direct eval its arrow holds, and those past
    // sixteen bits are read and written by compiled code and the interpreter alike.
    let count = 100_000;
    let mut declared = String::new();
    for at in 0..count {
        use std::fmt::Write;
        write!(declared, "let v{at} = {at};").expect("a string takes it");
    }
    let source = format!(
        "function f() {{ {declared}
           return [() => v{last} + v70000, (x) => {{ v65536 = x; return v65536; }}, (k) => eval('v' + k)]; }}
         const [read, write, peek] = f();
         let sum = 0; for (let i = 0; i < 3000; i++) sum += read() + write(i);
         [sum, peek(65536), peek(65535), peek({last})].join()",
        last = count - 1
    );
    shows(&source, "'514495500,2999,65535,99999'");
}

#[test]
fn json_text_of_plain_data_nests_as_deep_as_memory_goes() {
    // Past the depth the recursion writes, plain arrays and objects are written by a loop of their
    // own, fields left out and cycles found as at any depth.
    shows(
        "let a = [], o = {};
         for (let i = 0; i < 2e6; i++) { a = [a]; o = i % 2 ? { v: o, gone: undefined } : { v: o, n: i }; }
         let c = { v: null }, top = c; for (let i = 0; i < 100; i++) c = { v: c }; top.v = c;
         let cycle; try { JSON.stringify(c); } catch (e) { cycle = e.name; }
         [JSON.stringify(a).length, JSON.stringify(o).length, cycle].join()",
        "'4000002,23444447,TypeError'",
    );
}

#[test]
fn a_global_match_lists_every_match_and_keeps_the_last() {
    // Empty matches move by a unit or a code point, groups are left out of the list but kept for
    // the legacy statics, and `lastIndex` ends at zero whatever it was.
    shows(
        "[['a1b22c333', /\\d+/g], ['abc', /(?:)/g], ['\\u{1F600}x', /(?:)/gu], ['\\u{1F600}x', /(?:)/g],
          ['ab12cd', /(\\d)(\\d)?/g], ['abcabc', /(?<=a)b/g], ['aaaa', /aa/gy], ['x', /y/g]]
         .map(([s, re]) => { re.lastIndex = 3; const m = s.match(re);
           return JSON.stringify(m) + re.lastIndex + RegExp['$&'] + RegExp.$1; }).join(' ')",
        "'[\"1\",\"22\",\"333\"]0333 [\"\",\"\",\"\",\"\"]0 [\"\",\"\",\"\"]0 [\"\",\"\",\"\",\"\"]0 [\"12\"]0121 [\"b\",\"b\"]0b [\"aa\",\"aa\"]0aa null0aa'",
    );
}

#[test]
fn a_split_cuts_where_its_matches_say_and_keeps_the_last() {
    // An empty match where a piece begins splits nothing, one at the end is none, a literal plan
    // splits as a matcher's does, and the legacy statics keep the last match below the end.
    shows(
        "[['abc', /(?:)/], ['a,b,,c,', /,/], ['', /(?:)/], ['\\u{1F600}x', /(?:)/u], ['\\u{1F600}x', /(?:)/],
          ['a1b22c', /\\d*/], ['ab\\ncd', /^/m], ['x=1;y=(2)', /\\s*[=(),;]\\s*/], ['abab', /(?<=a)/], ['aaa', /a*/]]
         .map(([s, re]) => JSON.stringify(s.split(re)) + RegExp['$&'] + '|' + RegExp.leftContext).join(' ')",
        "'[\"a\",\"b\",\"c\"]|ab [\"a\",\"b\",\"\",\"c\",\"\"],|a,b,,c []| [\"😀\",\"x\"]|😀 [\"\\\\ud83d\",\"\\\\ude00\",\"x\"]|😀 [\"a\",\"b\",\"c\"]|a1b22 [\"ab\\\\n\",\"cd\"]|ab\\n [\"x\",\"1\",\"y\",\"\",\"2\",\"\"])|x=1;y=(2 [\"a\",\"ba\",\"b\"]|aba [\"\",\"\"]aaa|'",
    );
}

#[test]
fn a_lookbehind_of_single_units_answers_over_a_long_subject() {
    // Compiled with the pattern, rather than the syntax tree recursing at every turn.
    shows(
        "[/(?<=x)(?:a|b|c|d|e|f|g|h)*z/.test('x' + 'h'.repeat(3e5) + 'z'),
          /(?<!\\\\)\"\\w+/.exec('a\\\\\"b \"cd')[0], 'a$1 b$22'.replace(/(?<=\\$)\\d+/g, 'N')].join()",
        "'true,\"cd,a$N b$N'",
    );
}

#[test]
fn match_all_steps_as_the_iterator_it_hands_back_says() {
    // Its copy leaves the original's `lastIndex` alone, a replaced `exec` is asked from the next
    // step on, empty matches move by a unit or a code point, and a non-global one is refused.
    shows(
        "const out = [];
         const re = /\\d/g; re.lastIndex = 1;
         const it = 'a1b22'.matchAll(re); re.lastIndex = 9;
         const first = it.next().value;
         out.push(first[0] + '@' + first.index, re.lastIndex);
         const saved = RegExp.prototype.exec;
         RegExp.prototype.exec = function (s) { return null; };
         out.push(JSON.stringify(it.next()), JSON.stringify(it.next()));
         RegExp.prototype.exec = saved;
         let empties = 0; for (const m of 'ab'.matchAll(/(?:)/g)) empties += m.index + 1;
         const astral = []; for (const m of '\\u{1F600}a'.matchAll(/(?:)/gu)) astral.push(m.index);
         const words = []; for (const m of 'item3 = call(111);'.matchAll(/\\w+/g)) words.push(m[0] + m.index);
         let thrown = 'none'; try { 'x'.matchAll(/x/); } catch (e) { thrown = e.name; }
         let replaced = 'none'; try { 'x'.replaceAll(/x/, 'y'); } catch (e) { replaced = e.name; }
         const lying = /x/g; Object.defineProperty(lying, 'flags', { value: 'y' });
         let lied = 'none'; try { 'x'.matchAll(lying); } catch (e) { lied = e.name; }
         out.push(empties, astral.join(':'), words.join(','), thrown, replaced, lied, 'xax'.replaceAll(/x/g, '-'));
         out.join(' | ')",
        "'1@1 | 9 | {\"done\":true} | {\"done\":true} | 6 | 0:2:3 | item30,call8,11113 | TypeError | TypeError | TypeError | -a-'",
    );
}

#[test]
fn listing_own_keys_is_refused_past_its_count_and_past_the_budget() {
    // Past 2 ** 24 keys the two listing built-ins refuse, as other engines do, and below it what
    // the list's strings would take asks the budget first.
    shows(
        "const big = new Int8Array(2 ** 24 + 1);
         [() => Reflect.ownKeys(big), () => Object.getOwnPropertyNames(big),
          () => Reflect.ownKeys(new Int8Array(1000)).length, () => Object.getOwnPropertyNames([1, 2]).join()]
         .map(list => { try { return list() } catch (e) { return e.name + ': ' + e.message } }).join('|')",
        "'RangeError: Too many properties to enumerate|RangeError: Too many properties to enumerate|1000|0,1,length'",
    );
    let mut engine = Engine::new();
    engine.set_memory_budget(256 << 20);
    shows_in(
        &mut engine,
        "const eight = new Int8Array(8e6);
         [() => Reflect.ownKeys(eight).length, () => Object.getOwnPropertyNames(eight).length]
         .map(list => { try { return list() } catch (e) { return e.message } }).join('|')",
        "'out of memory: the heap is full|out of memory: the heap is full'",
    );
}

#[test]
fn buffer_memory_asks_the_hosts_budget_before_it_is_made() {
    let mut engine = Engine::new();
    engine.set_memory_budget(256 << 20);
    // Each would take a gigabyte the budget never had, refused before a page of it is written.
    shows_in(
        &mut engine,
        "[() => new ArrayBuffer(1 << 30), () => new Float32Array(3e8).fill(1),
          () => new SharedArrayBuffer(1 << 30),
          () => new SharedArrayBuffer(1 << 20, { maxByteLength: 2 ** 31 }).grow(1 << 30),
          () => new ArrayBuffer(1 << 20, { maxByteLength: 2 ** 31 }).resize(1 << 30)]
         .map(make => { try { make(); return 'made' } catch (e) { return e.name } }).join()",
        "'RangeError,RangeError,RangeError,RangeError,RangeError'",
    );
    // Buffers that die one after another fit however many are made.
    shows_in(
        &mut engine,
        "let total = 0; for (let i = 0; i < 24; i++) total += new ArrayBuffer(64 << 20).byteLength; total / (64 << 20)",
        "24",
    );
}

#[test]
fn buffers_made_after_a_major_bring_one_before_the_budget() {
    // After a major each minor finds the newest buffer live and makes it old, garbage only a major
    // frees, and one past the budget is refused before it is made, where nothing may collect.
    let mut engine = Engine::new();
    engine.set_memory_budget(256 << 20);
    shows_in(
        &mut engine,
        "var kept = [new ArrayBuffer(64 << 20), new ArrayBuffer(64 << 20)]; kept.length",
        "2",
    );
    engine.collect_major();
    shows_in(
        &mut engine,
        "kept = null; let total = 0; for (let i = 0; i < 24; i++) total += new ArrayBuffer(64 << 20).byteLength; total / (64 << 20)",
        "24",
    );
}

#[test]
fn a_long_product_asks_the_heap_budget_before_its_transforms() {
    // 2^(2·10^8) + 1 is a shift and an addition, its square some 330 MB of transforms outside the
    // heap, more than the budget leaves.
    let mut engine = Engine::new();
    engine.set_memory_budget(256 << 20);
    let squared = engine.eval_to_string(
        "const x = 2n ** 200000000n + 1n; try { (x * x) % 7n } catch (e) { e.name + ' ' + e.message }",
    );
    assert!(
        matches!(squared.as_deref(), Ok(text) if text.contains("out of memory")),
        "{squared:?}"
    );
    // A product whose transforms fit is made.
    shows_in(
        &mut engine,
        "const y = 2n ** 20000000n + 1n; String((y * y) % 7n)",
        "'4'",
    );
}

#[test]
fn a_walk_of_an_endless_iterator_stops_at_the_heap_budget() {
    // Each element queues a job that cannot run before the walk ends, outside every cage, and the
    // compiled `next` has no loop, so no back edge asks for a collection.
    let mut engine = Engine::new();
    engine.set_compiling_in_line(true);
    engine.set_memory_budget(64 << 20);
    let walked = engine.eval_to_string(&format!(
        "Promise.all({ENDLESS}).catch(() => {{}}); 'walked'"
    ));
    assert!(
        matches!(walked.as_deref(), Ok("'walked'")),
        "the walk ends in a rejection, {walked:?}"
    );
    // The queue it left counts, so the walk stopped near the budget rather than far past it.
    assert!(
        engine.memory() < 4 * (64 << 20),
        "{} MB held",
        engine.memory() >> 20
    );
}

#[test]
fn values_gathered_outside_the_heap_stop_at_its_budget() {
    // Neither the collector nor the step budget would ever see these lists grow.
    for source in [
        format!("Math.max(...{ENDLESS})"),
        format!("const [...rest] = {ENDLESS}"),
        format!("Array.from({ENDLESS})"),
        format!("Object.groupBy({ENDLESS}, x => x)"),
        format!("Map.groupBy({ENDLESS}, x => x)"),
        format!("Iterator.from({ENDLESS}[Symbol.iterator]()).toArray()"),
        "new Intl.ListFormat().format({ [Symbol.iterator]() { return { next() { return { value: 'a', done: false }; } }; } })"
            .to_string(),
        "Array.prototype.toSorted.call({ length: 2 ** 32 - 1 })".to_string(),
    ] {
        let mut engine = Engine::new();
        engine.set_memory_budget(32 << 20);
        let refused = engine
            .eval_to_string(&source)
            .err()
            .map_or_default(|error| error.to_string());
        assert!(refused.contains("out of memory"), "{source}: {refused}");
    }
}

/// A program's `exec`, answering a match that claims `length` captures.
const CLAIMING_EXEC: &str = "class Claims extends RegExp {\n\
     exec() { if (this.lastIndex > 0) return null; this.lastIndex = 1; return { length: globalThis.claimed, index: 0, 0: 'a' }; }\n\
     static get [Symbol.species]() { return Claims; }\n\
     }\n";

#[test]
fn captures_an_exec_claims_are_read_under_the_step_and_memory_budgets() {
    let stopped = |source: &str, steps: u64, bytes: usize| {
        let mut engine = Engine::new();
        engine.set_step_budget(steps);
        if bytes > 0 {
            engine.set_memory_budget(bytes);
        }
        let outcome = engine.eval_to_string(&format!("{CLAIMING_EXEC}{source}"));
        outcome.err().map(|error| error.to_string())
    };
    // Each would read up to 2 ** 53 captures, the template's preparing room for all of them.
    let replaced = "globalThis.claimed = 2 ** 53 - 1; 'ab'.replace(new Claims('a'), '$1')";
    assert!(
        stopped(replaced, 1_000_000, 0).is_some(),
        "the steps stop a replacement"
    );
    let called = "globalThis.claimed = 2 ** 40; 'ab'.replace(new Claims('a'), () => 'x')";
    let refused = stopped(called, u64::MAX, 0).expect("a function is not handed 2 ** 40 captures");
    assert!(refused.contains("out of memory"), "{refused}");
    let split = "globalThis.claimed = 2 ** 53 - 1; 'ab'.split(new Claims('a'), 10_000_000).length";
    assert!(
        stopped(split, 1_000_000, 0).is_some(),
        "the steps stop a split"
    );
    let pieces = stopped(split, u64::MAX, 32 << 20).expect("the budget stops the pieces");
    assert!(pieces.contains("out of memory"), "{pieces}");
    // Past `$99` a capture is read and converted, though no template can name it.
    shows(
        &format!(
            "{CLAIMING_EXEC}let read = 0; globalThis.claimed = 150;\n\
             Object.defineProperty(Object.prototype, 120, {{ get() {{ read++; return {{ toString() {{ read++; return 'c'; }} }}; }}, configurable: true }});\n\
             const r = 'ab'.replace(new Claims('a'), '[$1|$99|$100]'); delete Object.prototype[120]; r + read"
        ),
        "'[||0]b2'",
    );
}

#[test]
fn concat_spreads_an_array_like_of_any_length_by_the_elements_it_has() {
    // Each walk would ask every index below the length, up to 2 ** 53 of them.
    shows(
        "try { Array.prototype.concat.call({ length: 2 ** 53 - 1, [Symbol.isConcatSpreadable]: true }, [1]); 'none' } catch (e) { e.name }",
        "'TypeError'",
    );
    shows(
        "try { [].concat({ length: 2 ** 53 - 1, 0: 'a', [Symbol.isConcatSpreadable]: true }); 'none' } catch (e) { e.name }",
        "'RangeError'",
    );
    // Past the largest index a key is a name, read where it spells the integer and only there.
    shows(
        "const a = []; a.constructor = { [Symbol.species]: function () { return {}; } };\n\
         const r = a.concat({ length: 2 ** 32 + 10, 0: 'a', [2 ** 32 + 3]: 'b', '04294967299': 'no', [Symbol.isConcatSpreadable]: true }, 'c');\n\
         [r.length, r[0], r[2 ** 32 + 3], r[2 ** 32 + 10], Object.keys(r).length].join()",
        "'4294967307,a,b,c,4'",
    );
    shows(
        "Object.prototype[12] = 'op'; const r = [].concat({ length: 100000, 3: 'a', [Symbol.isConcatSpreadable]: true });\n\
         [r.length, r[3], r.hasOwnProperty(12), Object.keys(r).length].join()",
        "'100000,a,true,2'",
    );
    // A getter may add what a later index reads, so the walk asks each index.
    shows(
        "const o = { length: 100000, [Symbol.isConcatSpreadable]: true, get 5() { this[90000] = 'late'; return 'g'; } };\n\
         const r = [].concat(o); [r[5], r[90000], Object.keys(r).length].join()",
        "'g,late,2'",
    );
}

#[test]
fn concat_appends_objects_whole_unless_their_chain_says_spread() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r#"
        const node = { a: 1 };
        class Spreads { get length() { return 2; } }
        Spreads.prototype[Symbol.isConcatSpreadable] = true;
        const s = new Spreads(); s[0] = "x"; s[1] = "y";
        const own = { length: 1, 0: "z", [Symbol.isConcatSpreadable]: true };
        let asked = 0;
        const proxy = new Proxy({}, { get(t, k) { if (k === Symbol.isConcatSpreadable) asked++; return undefined; } });
        const out = [].concat(node, [1, 2], s, own, proxy, "t");
        [out.length, out[0] === node, out[3], out[4], out[5], out[6] === proxy, out[7], asked].join()
    "#,
        )
        .unwrap();
    assert_eq!(answer, "'8,true,x,y,z,true,t,1'");
}

#[test]
fn slice_of_arguments_copies_the_run_and_takes_the_long_way_where_it_must() {
    let source = r"
        const slice = [].slice;
        function plain() { return slice.call(arguments, 1).join(); }
        function strict() { 'use strict'; return slice.call(arguments).join(); }
        function mapped(a, b) { a = 'A'; return slice.call(arguments, 0).join(); }
        function shorter() { arguments.length = 2; return slice.call(arguments).join(); }
        function longer() { arguments.length = 5; return slice.call(arguments).map(String).join(); }
        function holed() { delete arguments[1]; return slice.call(arguments).map(String).join() + ':' + slice.call(arguments).length; }
        function extra() { arguments.x = 1; return slice.call(arguments, -2).join(); }
        function none() { return slice.call(arguments).length; }
        function kinds() { const r = slice.call(arguments); r.push(0.5); return r.join(); }
        for (let i = 0; i < 200; i++) plain(1, 2, 3);
        [plain(1, 2, 3), strict(4, 5), mapped(1, 2, 3), shorter(1, 2, 3), longer(1, 2), holed(1, 2, 3), extra(7, 8, 9), none(), kinds(1, 2)].join(' # ')
    ";
    shows(
        source,
        "'2,3 # 4,5 # A,2,3 # 1,2 # 1,2,,, # 1,,3:3 # 8,9 # 0 # 1,2,0.5'",
    );
}

#[test]
fn object_to_string_answers_a_tag_added_after_its_chain_was_remembered_untagged() {
    let source = r"
        const toString = Object.prototype.toString;
        const out = [];
        function tags(values) { return values.map((v) => toString.call(v)).join(); }
        class Thing {}
        const a = [1], o = {}, t = new Thing(), f = () => 1;
        for (let i = 0; i < 200; i++) tags([a, o, t, f, 'x', 1, true, null, undefined]);
        out.push(tags([a, o, t, f, 'x', 1]));
        Object.defineProperty(Thing.prototype, Symbol.toStringTag, { value: 'Thing', configurable: true });
        out.push(tags([t, o]));
        o[Symbol.toStringTag] = 'Own';
        out.push(tags([o, {}]));
        Object.defineProperty(Array.prototype, Symbol.toStringTag, { get() { return 'Got'; }, configurable: true });
        out.push(tags([a, []]));
        delete Array.prototype[Symbol.toStringTag];
        out.push(tags([a]));
        String.prototype[Symbol.toStringTag] = 'Str';
        out.push(tags(['x', new String('y')]));
        out.join(' # ')
    ";
    shows(
        source,
        "'[object Array],[object Object],[object Object],[object Function],[object String],[object Number] # \
         [object Thing],[object Object] # [object Own],[object Object] # [object Got],[object Got] # [object Array] # \
         [object Str],[object Str]'",
    );
}

/// A plain object's conversion asks the realm's `Object.prototype.toString` in place, its tag read
/// as the method reads it, by `==`, `+` and a template, a counting getter run each time, a tag
/// added later and a getter's error.
#[test]
fn a_plain_objects_primitive_is_its_tag_through_every_operator() {
    let source = r"
        const out = [];
        class Thing {}
        const o = {}, t = new Thing();
        let reads = 0;
        const counted = {};
        Object.defineProperty(counted, Symbol.toStringTag, { get() { reads++; return 'Counted'; } });
        let hits = 0;
        for (let i = 0; i < 300; i++) {
            if (o == '[object Object]') hits++;
            if (t == '[object Object]') hits++;
            if (o == 1 || 1 == t) hits += 100;
            if (counted == '[object Counted]') hits++;
        }
        out.push(hits, reads, '' + o, `${t}`, counted + '');
        Object.defineProperty(Thing.prototype, Symbol.toStringTag, { value: 'Thing', configurable: true });
        out.push(t + '', t == '[object Thing]', t == '[object Object]');
        const throwing = {};
        Object.defineProperty(throwing, Symbol.toStringTag, { get() { throw new Error('tag'); } });
        try { out.push('' + throwing); } catch (e) { out.push(e.message); }
        out.join()
    ";
    shows(
        source,
        "'900,300,[object Object],[object Object],[object Counted],[object Thing],true,false,tag'",
    );
}

/// `new` entered as a call is, through the call record.
///
/// The instance or a returned object, a returned primitive ignored, a derived class's `this` from
/// `super(…)`, and a class still refusing a call without `new`.
#[test]
fn constructions_entered_as_calls_answer_as_the_constructor_rule_says() {
    shows(
        "class A { constructor(x) { this.x = x; } } let s = 0; for (let i = 0; i < 50; i++) s += new A(i).x; s",
        "1225",
    );
    shows(
        "class A {} for (let i = 0; i < 20; i++) new A(); try { A(); 'called' } catch (e) { e instanceof TypeError }",
        "true",
    );
    shows(
        "function F() { return { made: 1 }; } let r; for (let i = 0; i < 20; i++) r = new F(); r.made",
        "1",
    );
    shows(
        "function F() { this.x = 2; return 5; } let r; for (let i = 0; i < 20; i++) r = new F(); r.x",
        "2",
    );
    shows(
        "class B { constructor() { this.b = 1; } } class D extends B { constructor() { super(); this.d = 2; } } let r; for (let i = 0; i < 20; i++) r = new D(); r.b + r.d",
        "3",
    );
    shows(
        "function F() { 'use strict'; this.t = new.target === F; } let r; for (let i = 0; i < 20; i++) r = new F(); r.t",
        "true",
    );
}

#[test]
fn a_remainder_of_whole_doubles() {
    shows(
        "const big = 2 ** 53; [7 % 3, 4294967296 % 1021, 2147483648 * 16807 % 2147483647, (big - 1) % 97, big % 97, (big + 2) % 3, \
         (big * 4) % 1021, -4294967296 % 1021, 4294967296 % -1021, 4294967297.5 % 2, 4294967298 % 2.5, 1e300 % 7, 5 % 4294967296, \
         4294967296 % 4294967296, 0 % 4294967296, 4294967296 % 0, 4294967296 % Infinity, 1e15 % 1e-3].join()",
        "'1,108,16807,31,32,1,629,-108,108,1.5,0.5,1,5,0,0,NaN,4294967296,0.0001833182882783153'",
    );
    shows(
        "[Object.is(-4294967296 % 2, -0), Object.is(4294967296 % 2, 0), Object.is(6442450944 % 2147483648, 0)].join()",
        "'true,true,true'",
    );
    // 2^63 is where a cast to an integer stops being the number it was given.
    shows(
        "[2 ** 63 % 1021, 2 ** 64 % 1021, (2 ** 53 + 2) % (2 ** 53), 1021 % 2 ** 63].join()",
        "'727,433,2,1021'",
    );
    shows(
        "function f() { let s = 0; for (let i = 1; i < 20000; i++) s = (s + i * 65537 * 4099 % 1021 + (i * 4294967296 + i) % 2147483647 \
         + (i * 1.5) % 7 + (-i * 65537) % 1021) % 1000003; return s; } f()",
        "31603",
    );
}

#[test]
fn arithmetic() {
    shows("1 + 1", "2");
    shows("2 * 3 + 4", "10");
    shows("7 / 2", "3.5");
    shows("7 % 3", "1");
    shows("2 ** 10", "1024");
    shows("-5", "-5");
    shows("1 / 0", "Infinity");
    shows("0 / 0", "NaN");
    shows("0.1 + 0.2", "0.30000000000000004");
}

#[test]
fn string_concatenation_is_addition() {
    shows("'a' + 'b'", "'ab'");
    shows("1 + '2'", "'12'");
    shows("'2' + 1", "'21'");
    shows("1 + 2 + '3'", "'33'");
    shows("'1' + 2 + 3", "'123'");
    shows("[] + {}", "'[object Object]'");
    shows("1 + null", "1");
    shows("1 + undefined", "NaN");
}

#[test]
fn comparison() {
    shows("1 < 2", "true");
    shows("'a' < 'b'", "true");
    shows("'10' < '9'", "true");
    shows("10 < 9", "false");
    shows("1 == '1'", "true");
    shows("1 === '1'", "false");
    shows("null == undefined", "true");
    shows("null === undefined", "false");
    shows("NaN === NaN", "false");
    shows("NaN <= NaN", "false");
    shows("0 === -0", "true");
    shows("Object.is(0, -0)", "false");
    shows("Object.is(NaN, NaN)", "true");
}

#[test]
fn bitwise_operators_wrap_at_thirty_two_bits() {
    shows("1 | 0", "1");
    shows("-1 >>> 0", "4294967295");
    shows("1 << 31", "-2147483648");
    shows("~5", "-6");
    shows("5 & 3", "1");
    shows("5 ^ 3", "6");
    shows("2147483647 + 1 | 0", "-2147483648");
}

#[test]
fn logical_operators_return_an_operand_not_a_boolean() {
    shows("1 && 2", "2");
    shows("0 && 2", "0");
    shows("1 || 2", "1");
    shows("0 || 2", "2");
    shows("null ?? 'x'", "'x'");
    shows("0 ?? 'x'", "0");
    shows("!0", "true");
    shows("!!'a'", "true");
}

#[test]
fn typeof_reports_what_the_specification_says() {
    shows("typeof 1", "'number'");
    shows("typeof 'a'", "'string'");
    shows("typeof true", "'boolean'");
    shows("typeof undefined", "'undefined'");
    shows("typeof null", "'object'");
    shows("typeof {}", "'object'");
    shows("typeof []", "'object'");
    shows("typeof function(){}", "'function'");
    shows("typeof Symbol()", "'symbol'");
    // The one thing `typeof` is for, asking about a name that is not there.
    shows("typeof nothingAtAll", "'undefined'");
}

#[test]
fn variables() {
    shows("var a = 1; a", "1");
    shows("let a = 1; a + 1", "2");
    shows("const a = 1; a", "1");
    shows("let a = 1; a = 2; a", "2");
    shows("var a; a", "undefined");
    shows("let a, b = 2; b", "2");
}

#[test]
fn a_const_cannot_be_assigned_to() {
    assert!(run("const a = 1; a = 2;").starts_with("!TypeError"));
}

#[test]
fn the_temporal_dead_zone() {
    assert!(run("x; let x = 1;").starts_with("!ReferenceError"));
    assert!(run("{ x; let x = 1; }").starts_with("!ReferenceError"));
    // A `var` has no dead zone.
    shows("x; var x = 1; x", "1");
}

#[test]
fn a_dead_zone_read_folded_with_the_value_before_it_names_its_own_binding() {
    // The read is one instruction with the small number or the captured callee pushed before it,
    // and the error names the binding read, as a read on its own does.
    for read in ["3 === z", "3 + z", "take(3, z)", "cf(z)", "z === 3"] {
        shows(
            &format!(
                "function take() {{}}
                 function t(a, cf) {{
                   function inner() {{ switch (a) {{ case 0: let z = 1; case 1: return {read}; }} }}
                   return inner();
                 }}
                 try {{ t(1, take); 'no throw' }} catch (e) {{
                   e.message === \"Cannot access 'z' before initialization\" ? 'named' : e.message
                 }}"
            ),
            "'named'",
        );
    }
}

#[test]
fn an_error_of_a_folded_read_or_operator_is_placed_at_the_read_or_the_operator() {
    // A number, `this` or an operand folded into one instruction with the read or the operator
    // after it does not move where the error is said to be.
    for (body, at) in [
        ("return take(3, o.p);", "p);"),
        ("return 3 === o.p;", "p;"),
        ("return this.m();", "m("),
        ("return (0, a) + b;", "+ b"),
        ("return (0, a) - b;", "- b"),
        ("return (0, a) * b;", "* b"),
    ] {
        let source = format!("'use strict'; function take() {{}} function t(o, a, b) {{ {body} }}");
        let column = source.find(at).expect("in the source") + 1;
        shows(
            &format!(
                "{source} try {{ t(undefined, 1n, 1) }} catch (e) {{ e.stack.split('\\n')[1].split(':').pop() }}"
            ),
            &format!("'{column})'"),
        );
    }
}

#[test]
fn an_unbound_name_throws() {
    assert!(run("nothingAtAll").starts_with("!ReferenceError"));
}

#[test]
fn blocks_scope_lexical_declarations() {
    shows("let a = 1; { let a = 2; } a", "1");
    shows("var a = 1; { var a = 2; } a", "2");
    shows("let a = 1; { a = 2; } a", "2");
}

#[test]
fn conditionals() {
    shows("1 ? 'a' : 'b'", "'a'");
    shows("0 ? 'a' : 'b'", "'b'");
    shows("if (1) 'a'; else 'b';", "'a'");
    shows("if (0) 'a'; else 'b';", "'b'");
    shows("if (0) 'a';", "undefined");
}

#[test]
fn loops() {
    shows("let n = 0; for (let i = 0; i < 5; i++) n += i; n", "10");
    shows(
        "let n = 0; let i = 0; while (i < 5) { n += i; i++; } n",
        "10",
    );
    shows(
        "let n = 0; let i = 0; do { n += i; i++; } while (i < 5); n",
        "10",
    );
    shows("let n = 0; for (const x of [1, 2, 3]) n += x; n", "6");
    shows(
        "let out = ''; for (const k in {a: 1, b: 2}) out += k; out",
        "'ab'",
    );
}

#[test]
fn break_and_continue() {
    shows(
        "let n = 0; for (let i = 0; i < 10; i++) { if (i === 5) break; n++; } n",
        "5",
    );
    shows(
        "let n = 0; for (let i = 0; i < 10; i++) { if (i % 2) continue; n++; } n",
        "5",
    );
    shows(
        "let n = 0; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 1) continue outer; n++; } } n",
        "3",
    );
}

#[test]
fn switch() {
    shows(
        "switch (2) { case 1: 'one'; break; case 2: 'two'; break; default: 'other'; }",
        "'two'",
    );
    shows(
        "switch (9) { case 1: 'one'; break; default: 'other'; }",
        "'other'",
    );
    // Falling through is the default, and programs depend on it.
    shows(
        "let n = 0; switch (1) { case 1: n += 1; case 2: n += 10; } n",
        "11",
    );
}

#[test]
fn exceptions() {
    shows("try { throw 1; } catch (e) { e }", "1");
    shows(
        "try { null.x } catch (e) { e instanceof TypeError }",
        "true",
    );
    shows("try { 'ok' } finally { }", "'ok'");
    shows(
        "let n = 0; try { throw 1; } catch (e) { n = 1; } finally { n += 10; } n",
        "11",
    );
    shows(
        "try { throw new Error('boom') } catch (e) { e.message }",
        "'boom'",
    );
    shows("try { } catch { } 'ok'", "'ok'");
}

#[test]
fn functions() {
    shows("function f(a, b) { return a + b } f(1, 2)", "3");
    shows("const f = function (a) { return a * 2 }; f(3)", "6");
    shows("const f = a => a * 2; f(3)", "6");
    shows("const f = (a, b) => a + b; f(1, 2)", "3");
    shows("(function () { return 1 })()", "1");
    shows("(() => 1)()", "1");
    // A declaration is hoisted, so it can be called above where it is written.
    shows("f(); function f() { return 1 } f()", "1");
    shows("function f() {} f()", "undefined");
}

#[test]
fn arguments_and_parameters() {
    shows("function f(a, b) { return b } f(1)", "undefined");
    shows("function f(a = 5) { return a } f()", "5");
    shows("function f(a = 5) { return a } f(1)", "1");
    shows("function f(...rest) { return rest.length } f(1, 2, 3)", "3");
    shows("function f(a, ...rest) { return rest[0] } f(1, 2, 3)", "2");
    shows("function f() { return arguments.length } f(1, 2, 3)", "3");
    shows("function f() { return arguments[1] } f('a', 'b')", "'b'");
    shows("function f(a, b) { return f.length } f()", "2");
}

#[test]
fn closures() {
    shows(
        "function counter() { let n = 0; return () => ++n } const c = counter(); c(); c()",
        "2",
    );
    shows(
        "let fs = []; for (let i = 0; i < 3; i++) fs.push(() => i); fs.map(f => f()).join(',')",
        "'0,1,2'",
    );
    // `var` is function-scoped, so every closure sees the same one, the classic trap.
    shows(
        "let fs = []; for (var i = 0; i < 3; i++) fs.push(() => i); fs.map(f => f()).join(',')",
        "'3,3,3'",
    );
    shows(
        "function outer() { const a = 1; function inner() { return a } return inner() } outer()",
        "1",
    );
}

#[test]
fn this_depends_on_how_a_function_is_called() {
    shows("const o = { x: 1, get() { return this.x } }; o.get()", "1");
    shows(
        "const o = { x: 1, get() { return this.x } }; const f = o.get; typeof f()",
        "'undefined'",
    );
    // An arrow has no `this` of its own, so it uses the enclosing one.
    shows(
        "const o = { x: 1, get() { return (() => this.x)() } }; o.get()",
        "1",
    );
    shows("function f() { return this } typeof f.call(1)", "'object'");
    shows("function f() { 'use strict'; return this } f.call(1)", "1");
}

#[test]
fn call_apply_and_bind() {
    shows("function f(a, b) { return a + b } f.call(null, 1, 2)", "3");
    shows(
        "function f(a, b) { return a + b } f.apply(null, [1, 2])",
        "3",
    );
    shows("function f(a, b) { return a + b } f.bind(null, 1)(2)", "3");
    shows("function f() { return this.x } f.call({x: 7})", "7");
    shows("function f(a, b, c) {} f.bind(null, 1).length", "2");
}

#[test]
fn objects() {
    shows("({a: 1}).a", "1");
    shows("({a: 1, b: 2}).b", "2");
    shows("const k = 'x'; ({[k]: 1}).x", "1");
    shows("const a = 1; ({a}).a", "1");
    shows("({ m() { return 1 } }).m()", "1");
    shows("const o = {}; o.x = 1; o.x", "1");
    shows("const o = {}; o['x'] = 1; o.x", "1");
    shows("({}).missing", "undefined");
    shows("({a: 1, b: 2})", "{ a: 1, b: 2 }");
    shows("const o = {a: 1}; delete o.a; o.a", "undefined");
    shows("'a' in {a: 1}", "true");
    shows("'b' in {a: 1}", "false");
}

#[test]
fn accessors() {
    shows("({ get x() { return 1 } }).x", "1");
    shows(
        "const o = { _x: 0, set x(v) { this._x = v } }; o.x = 5; o._x",
        "5",
    );
    shows(
        "const o = { get x() { return this._x }, set x(v) { this._x = v * 2 } }; o.x = 5; o.x",
        "10",
    );
}

#[test]
fn arrays() {
    shows("[1, 2, 3].length", "3");
    shows("[1, 2, 3][1]", "2");
    shows("[1, 2, 3]", "[ 1, 2, 3 ]");
    shows("[].length", "0");
    shows("const a = [1]; a.push(2); a.length", "2");
    shows("const a = [1, 2]; a.pop()", "2");
    shows("[1, 2, 3].map(x => x * 2).join(',')", "'2,4,6'");
    shows("[1, 2, 3].filter(x => x > 1).length", "2");
    shows("[1, 2, 3].reduce((a, b) => a + b)", "6");
    shows("[1, 2, 3].reduce((a, b) => a + b, 10)", "16");
    shows("[1, 2].concat([3]).length", "3");
    shows("[3, 1, 2].reverse().join('')", "'213'");
    shows("[1, 2, 3].slice(1).join(',')", "'2,3'");
    shows("[1, 2, 3].indexOf(2)", "1");
    shows("[1, 2, 3].includes(4)", "false");
    shows("Array.isArray([])", "true");
    shows("Array.isArray({})", "false");
    shows("Array.from('abc').length", "3");
    shows("const a = [1, 2, 3]; a.length = 1; a.join(',')", "'1'");
}

#[test]
fn array_slice_with_reversed_bounds_is_empty() {
    shows(
        "const a = [0, 1, 2, 3, 4]; const b = a.slice(4, 3); Array.isArray(b) && b.length === 0 && !(0 in b)",
        "true",
    );
    shows("[0, 1, 2, 3, 4].slice(4, 0).length", "0");
    shows("[0, 1, 2, 3, 4].slice(9, 3).length", "0");
    shows("[0, 1, 2, 3, 4].slice(-1, -3).length", "0");
    shows("[].slice(1, 0).length", "0");
    shows(
        "const a = [0, 1, 2]; a.slice({valueOf() { a.length = 1; return 2 }}, 0).length",
        "0",
    );
}

#[test]
fn regexp_test_preserves_indices_and_legacy_captures() {
    let source = r"
        const re = /(?<word>a)(b)?/dg;
        const first = re.test('xabz');
        const state = [first, re.lastIndex, RegExp.$1, RegExp.$2,
                       RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext].join('|');
        const failed = re.test('xabz');
        const missed = [failed, re.lastIndex, RegExp.lastMatch].join('|');
        const again = re.test('xa');
        const optional = [again, re.lastIndex, RegExp.$1, RegExp.$2].join('|');
        const unicode = /./uy;
        unicode.lastIndex = 1;
        const pair = [unicode.test('\u{1f600}x'), unicode.lastIndex];
        unicode.lastIndex = 4;
        pair.push(unicode.test('\u{1f600}x'), unicode.lastIndex);
        const empty = /(?:)/g;
        empty.lastIndex = 1;
        [state, missed, optional, pair.join('|'), empty.test('x'), empty.lastIndex].join(';');
    ";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_gc(1);
        }
        let result = engine
            .eval_to_string(source)
            .expect("boolean searches preserve match state");
        assert_eq!(
            result.trim_matches('"'),
            "'true|3|a|b|ab|x|z;false|0|ab;true|2|a|;true|2|false|0;true;1'"
        );
    }
}

#[test]
fn regexp_test_observes_custom_exec_and_conversion() {
    shows(
        r"
        const order = [];
        const re = /a/;
        const input = { toString() {
            order.push('string');
            Object.defineProperty(re, 'exec', { get() {
                order.push('get');
                return function(s) { order.push(this === re, s); return {}; };
            }});
            return 'value';
        }};
        order.push(re.test(input));
        order.join('|');
        ",
        "'string|get|true|value|true'",
    );
    shows(
        r"
        const re = /a/;
        const original = RegExp.prototype.exec;
        RegExp.prototype.exec = function() { return null; };
        const custom = re.test('a');
        RegExp.prototype.exec = original;
        [custom, re.test('a')].join('|');
        ",
        "'false|true'",
    );
    shows(
        "RegExp.prototype.test.call({exec() { return {}; }}, 'x')",
        "true",
    );
    shows(
        "try { RegExp.prototype.test.call({exec() { return 1; }}, 'x'); false } catch(e) { e instanceof TypeError }",
        "true",
    );
    shows("const re = /a/; re.exec = 1; re.test('a')", "true");
    shows("Object.freeze(/a/).test('a')", "true");
    shows(
        "try { Object.freeze(/a/g).test('a'); false } catch(e) { e instanceof TypeError }",
        "true",
    );
}

#[test]
fn regexp_match_and_search_preserve_observable_results() {
    let source = r"
        const re = /(?<letter>a)(b)?/dg;
        const matches = 'ab-a'.match(re);
        const state = [matches.join(','), matches.length, 'index' in matches,
                       re.lastIndex, RegExp.$1, RegExp.$2, RegExp.lastMatch].join('|');
        const empty = '\u{1f600}'.match(/(?:)/gu);
        const units = '\u{1f600}'.match(/(?:)/g);
        const held = { valueOf() { throw new Error('search must not coerce the old lastIndex'); } };
        re.lastIndex = held;
        const index = 'xab'.search(re);
        const restored = re.lastIndex === held;
        re.lastIndex = -0;
        const missing = 'xyz'.search(re);
        const negativeZero = Object.is(re.lastIndex, -0);
        [state, empty.length, units.length, index, restored, missing, negativeZero].join(';');
    ";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_gc(1);
        }
        let result = engine
            .eval_to_string(source)
            .expect("match strings and search indices stay observable");
        assert_eq!(
            result.trim_matches('"'),
            "'ab,a|2|false|0|a||a;2;3;1;true;-1;true'"
        );
    }
}

#[test]
fn regexp_match_and_search_observe_custom_result_getters() {
    shows(
        r"
        const seen = [];
        const re = /a/g;
        let calls = 0;
        re.exec = function(s) {
            seen.push(s);
            if (calls++ === 2) return null;
            return { get 0() {
                seen.push('get');
                return { toString() { seen.push('string'); return 'custom'; } };
            }};
        };
        const matches = 'a'.match(re);
        [matches.join(','), seen.join('|')].join(';');
        ",
        "'custom,custom;a|get|string|a|get|string|a'",
    );
    shows(
        r"
        const seen = [];
        let last = -0;
        const re = {
            get lastIndex() { seen.push('get'); return last; },
            set lastIndex(value) { seen.push(Object.is(value, -0) ? '-0' : String(value)); last = value; },
            exec() {
                seen.push('exec'); last = 7;
                return { get index() { seen.push('index'); return Object.is(last, -0) ? 'restored' : 'wrong'; } };
            }
        };
        const result = RegExp.prototype[Symbol.search].call(re, 'x');
        [result, seen.join('|')].join(';');
        ",
        "'restored;get|0|exec|get|-0|index'",
    );
    shows(
        "const re = /a/g; re.exec = null; 'ab-a'.match(re).join(',')",
        "'a,a'",
    );
    shows("const re = /a/; re.exec = null; 'ba'.search(re)", "1");
    shows("'a'.search(Object.freeze(/a/))", "0");
    shows("'b'.search(Object.freeze(/a/))", "-1");
}

#[test]
fn regexp_global_literals_agree_with_observable_exec_under_collection() {
    let source = r"
        const exec = RegExp.prototype.exec;
        function result(re, text) {
            /(old)(capture)/.exec('oldcapture');
            re.lastIndex = { valueOf() { throw new Error('must be overwritten'); } };
            const matches = text.match(re);
            return JSON.stringify([matches, re.lastIndex, RegExp.lastMatch, RegExp.leftContext,
                                   RegExp.rightContext, RegExp.$1, RegExp.$2, RegExp.lastParen]);
        }
        for (const pattern of ['a', 'aa', 'a\\.b', '\\n', 'é', 'Ω', '\\u{1f600}',
                               '\\uD83D', '\\uDE00', '(?:a)bc']) {
            for (const flags of ['g', 'gd', 'gms', 'gu', 'gv', 'gy', 'guy']) {
                for (const text of ['', 'aaa abc a.b\néΩ\n', 'éΩabc😀a😀\ud83d\ude00\ud83d-\ude00']) {
                    const fast = new RegExp(pattern, flags);
                    const observable = new RegExp(pattern, flags);
                    observable.exec = function(s) { return exec.call(this, s); };
                    if (result(fast, text) !== result(observable, text)) throw new Error(pattern + flags);
                }
            }
        }
        const re = /x/g;
        const text = { toString() { re.compile('a', 'g'); return 'aa'; } };
        if (RegExp.prototype[Symbol.match].call(re, text).join() !== 'a,a') throw new Error('compile');
        const a = 'aa'.match(re), b = 'aa'.match(re);
        a[0] = 'changed';
        if (b.join() !== 'a,a' || a === b) throw new Error('fresh arrays');
        for (const text of ['a', 'missing']) {
            let threw = false;
            try { text.match(Object.freeze(/a/g)); }
            catch (error) { threw = error instanceof TypeError; }
            if (!threw) throw new Error('frozen lastIndex');
        }
        true
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
    }
}

#[test]
fn apply_reads_a_typed_array_of_numbers_in_one_go() {
    shows(
        "String.fromCharCode.apply(null, new Uint16Array([97, 98, 99, 100]).subarray(1, 3))",
        "'bc'",
    );
    shows(
        "Math.max.apply(null, new Float64Array([1.5, -2, 3.25]))",
        "3.25",
    );
    shows(
        "[].concat.apply([], [Array.from(new Int8Array([-1, 2]))]).join()",
        "'-1,2'",
    );
    shows(
        "(function () { return [...arguments].join(); }).apply(null, new Uint32Array([4294967295, 0]))",
        "'4294967295,0'",
    );
    shows(
        "(function () { return [...arguments].join(); }).apply(null, new Float32Array([0.5, -0]))",
        "'0.5,0'",
    );
    shows(
        "const o = new Uint8Array([1, 2]); Object.defineProperty(o, 'length', { value: 4 }); \
           (function () { return arguments.length + ':' + [...arguments].join(); }).apply(null, o)",
        "'4:1,2,,'",
    );
    shows(
        "(function () { return [...arguments].join(); }).apply(null, new BigInt64Array([1n, -2n]))",
        "'1,-2'",
    );
}

#[test]
fn regexp_last_paren_is_the_last_group() {
    let groups = "/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)/";
    shows(
        &format!("{groups}.exec('xabcdefghijkx'); RegExp.lastParen + RegExp.$9"),
        "'ki'",
    );
    shows(
        &format!("'abcdefghijk'.match({groups}g); RegExp.lastParen + RegExp.$9"),
        "'ki'",
    );
    shows(
        &format!("'abcdefghijk'.replace({groups}g, '-'); RegExp.lastParen + RegExp.$9"),
        "'ki'",
    );
    shows(
        &format!("'abcdefghijk'.replace({groups}g, () => ''); RegExp.lastParen"),
        "'k'",
    );
    shows(
        "'a1b2'.split(/(\\d)(x)?/); '[' + RegExp.lastParen + ']' + RegExp.$1",
        "'[]2'",
    );
    shows("/(a)(b)?/.exec('a'); '[' + RegExp.lastParen + ']'", "'[]'");
    shows(
        "/(a)(b)?/.exec('ab'); 'z'.match(/z/g); '[' + RegExp.lastParen + ']' + RegExp.lastMatch",
        "'[]z'",
    );
}

#[test]
fn a_bitwise_operator_of_any_double_and_a_strings_fused_add_answer_as_the_slow_path_did() {
    let source = r#"
        var out = [];
        var values = [2 ** 53 + 2, 2 ** 63, -(2 ** 63) - 4096, 2 ** 64 + 2 ** 33, 1e21, -1e21, 1.7976931348623157e308, 5e-324, NaN, Infinity, -Infinity, -0, 4294967296.5, -2147483649.75, 2147483648, 123.9];
        function ops(x, y) { return [x | 0, x & -1, x ^ y, x << 1, x >> 3, y | x].join(","); }
        for (var round = 0; round < 3; round++) for (var v of values) out.push(ops(v, 7.5));
        function join(n) { var s = ""; for (var i = 0; i < n; i++) { var part = "p" + i; s = s + part; } return s; }
        function mixed(n) { var s = 1; var t = "x"; s = s + t; var u = t; u = u + 2; var o = { toString() { return "o"; } }; var w = "w"; w = w + o; return [s, u, w].join(","); }
        for (var round = 0; round < 3; round++) out.push(join(4), mixed());
        out.join("|")
    "#;
    let values = "2,2,5,4,0,7|0,0,7,0,0,7|-4096,-4096,-4089,-8192,-512,-4089|0,0,7,0,0,7|\
        -559939584,-559939584,-559939577,-1119879168,-69992448,-559939577|\
        559939584,559939584,559939591,1119879168,69992448,559939591|0,0,7,0,0,7|0,0,7,0,0,7|\
        0,0,7,0,0,7|0,0,7,0,0,7|0,0,7,0,0,7|0,0,7,0,0,7|0,0,7,0,0,7|\
        2147483647,2147483647,2147483640,-2,268435455,2147483647|\
        -2147483648,-2147483648,-2147483641,0,-268435456,-2147483641|123,123,124,246,15,127";
    let strings = "p0p1p2p3|1x,x2,wo";
    let expected = format!("'{}|{}'", [values; 3].join("|"), [strings; 3].join("|"));
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_compiled_apply_of_a_fresh_list_calls_any_function_as_the_native_did() {
    let source = r#"
        var out = [];
        function wrap(f) { return function () { var v = [1, 2, arguments.length, this === undefined]; return f.apply(undefined, v); }; }
        function sum4(a, b, c, d) { return [a + b + c, d, this === undefined || this === globalThis].join(":"); }
        function strict4(a, b, c, d) { "use strict"; return [a, d, this === undefined].join(":"); }
        var fs = [sum4, strict4, function (a) { return "anon" + a; }, Math.max];
        function call(i, x) { return wrap(fs[i % fs.length])(x, x); }
        for (var i = 0; i < 3000; i++) { var r = call(i, i); if (i % 997 === 0) out.push(r); }
        var notFn = { apply: Function.prototype.apply };
        function bad(o) { var v = [1]; return o.apply(undefined, v); }
        // Read off both layouts, so that the compiled read lets a receiver that is no function on.
        for (var i = 0; i < 2000; i++) { bad(sum4); try { bad(notFn); } catch (e) {} }
        try { bad(notFn); } catch (e) { out.push(e.constructor.name + ": " + e.message); }
        out.push(bad(new Proxy(function (a) { return "proxied" + a; }, {})));
        class K { constructor() {} }
        try { bad(K); } catch (e) { out.push(e.constructor.name + ": " + e.message); }
        out.join("|")
    "#;
    // Quoted with `"`, since the answer holds a `'`.
    let expected = "\"5:false:true|1:false:true|anon1|2|\
        TypeError: Function.prototype.apply was called on #<Object>, which is an object and not a function|proxied1|\
        TypeError: Class constructor K cannot be invoked without 'new'\"";
    // Compiled after the first call, and after five hundred, when the first compile has met both
    // receivers of `apply` and so writes the call of the one it was handed out.
    for compiled_after in [None, Some(1), Some(500)] {
        let mut engine = Engine::new();
        engine.set_compiling(compiled_after.is_some());
        if let Some(calls) = compiled_after {
            engine.stress_jit(calls);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiled after {compiled_after:?}"
        );
    }
}

#[test]
fn a_super_call_through_classes_without_constructors_answers_as_the_general_construct_did() {
    let source = r#"
        var out = [];
        class A { constructor(x) { this.x = x; this.nt = new.target.name; if (x === "boom") throw new RangeError("A"); } }
        class B extends A {}
        class C extends B {}
        class D extends C { constructor(x) { super(x + 1); this.d = true; } }
        class E extends B { y = 5; }
        class F extends E { constructor() { super(7); } }
        class P extends A { #m() { return 1; } has(o) { return #m in o; } }
        class Q extends P { constructor() { super(3); } }
        class T extends C { constructor() { super("boom"); } }
        function show(o) { return Object.keys(o).map(k => k + "=" + o[k]).join(";"); }
        for (var round = 0; round < 3; round++) {
            out.push(show(new D(1)), show(new F()), new Q().has(new Q()), show(new Q()));
            try { new T(); } catch (e) { out.push(e.message); }
        }
        Object.setPrototypeOf(C, class Z extends A { constructor(x) { super(x * 10); } });
        for (var round = 0; round < 2; round++) out.push(show(new D(1)));
        Object.setPrototypeOf(C, null);
        try { new D(1); } catch (e) { out.push(e.constructor.name); }
        Object.setPrototypeOf(C, function Old(x) { this.old = x; });
        out.push(show(new D(4)));
        out.join("|")
    "#;
    let round = "x=2;nt=D;d=true|x=7;nt=F;y=5|true|x=3;nt=Q|A";
    let expected = format!(
        "'{}|x=20;nt=D;d=true|x=20;nt=D;d=true|TypeError|old=5;d=true'",
        [round; 3].join("|")
    );
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_super_call_to_a_base_class_without_a_constructor_answers_as_its_construct_did() {
    let source = r#"
        var out = [];
        class Node { visit() { return this.constructor.name; } }
        class Value extends Node {}
        class Expression extends Value { constructor(origin) { super(); this._origin = origin; } }
        class Call extends Expression { constructor(o, f) { super(o); this.f = f; } }
        class Fielded { tag = "t"; }
        class FE extends Fielded { constructor() { super(); this.k = 1; } }
        class Priv { #p = 1; get p() { return this.#p; } }
        class PE extends Priv { constructor() { super(); } }
        function show(o) { return Object.keys(o).map(k => k + "=" + o[k]).join(";") + ":" + Object.getPrototypeOf(o).constructor.name; }
        for (var round = 0; round < 3; round++) out.push(show(new Call("o", "f")), new Call(1, 2).visit(), show(new FE()), new PE().p, show(new Expression("e")));
        out.push(show(Reflect.construct(Expression, ["r"], Call)));
        function Plain() {}
        Plain.prototype = 5;
        var weird = Reflect.construct(Expression, ["w"], Plain);
        out.push(Object.getPrototypeOf(weird) === Object.prototype, weird._origin);
        out.join("|")
    "#;
    let round = "_origin=o;f=f:Call|Call|tag=t;k=1:FE|1|_origin=e:Expression";
    let expected = format!("'{}|_origin=r:Call|true|w'", [round; 3].join("|"));
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_method_of_another_scripts_lexical_binding_answers_as_the_slow_path_did() {
    let declarations = r#"
        class Shape { static make(n) { return n * 2; } static get kind() { return "getter"; } static self() { return this === Shape; } }
        const tools = { twice(x) { return [x, x].join(""); } };
        let swapped = { who() { return "first"; } };
    "#;
    let calls = r#"
        var out = [];
        function calls(i) { return [Shape.make(i), tools.twice(i), swapped.who(), Shape.kind, typeof Shape.missing, Shape.self()].join(","); }
        for (var i = 0; i < 4; i++) out.push(calls(i));
        swapped = { who() { return "second"; } };
        out.push(calls(9));
        Shape.make = function (n) { return -n; };
        out.push(calls(5));
        try { (function () { return Shape.missing(); })(); } catch (e) { out.push(e.name); }
        out.join("|")
    "#;
    let expected = "'0,00,first,getter,undefined,true|2,11,first,getter,undefined,true|4,22,first,getter,undefined,true|\
        6,33,first,getter,undefined,true|18,99,second,getter,undefined,true|-5,55,second,getter,undefined,true|TypeError'";
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        let early =
            "(function () { try { return Shape.make(1); } catch (e) { return e.name; } })()";
        assert_eq!(
            engine.eval_to_string(early).unwrap(),
            "'ReferenceError'",
            "compiling {compiling}"
        );
        engine.eval(declarations).unwrap();
        assert_eq!(
            engine.eval_to_string(calls).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_local_proxy_read_answers_as_the_slow_path_did() {
    let source = r#"
        var out = [];
        function read(p) { var s = 10; s += p.a; return s; }
        var plain = new Proxy({ a: 1 }, {});
        var native = new Proxy({ a: 2 }, { get: Reflect.get });
        var seen = null;
        var traced = new Proxy({ a: 3 }, { get(t, k, r) { seen = r; return t[k] * 2; } });
        var thrower = new Proxy({ a: 4 }, { get() { throw new RangeError("trap"); } });
        var frozen = new Proxy(Object.freeze({ a: 5 }), { get() { return 6; } });
        var revocable = Proxy.revocable({ a: 7 }, { get(t, k) { return t[k]; } });
        for (var round = 0; round < 3; round++) {
            out.push(read(plain), read(native), read(traced), seen === traced);
            try { read(thrower); } catch (e) { out.push(e instanceof RangeError && e.message); }
            try { read(frozen); } catch (e) { out.push(e instanceof TypeError); }
            out.push(read(revocable.proxy));
        }
        revocable.revoke();
        try { read(revocable.proxy); } catch (e) { out.push(e instanceof TypeError); }
        out.join(",")
    "#;
    let expected =
        "'11,12,16,true,trap,true,17,11,12,16,true,trap,true,17,11,12,16,true,trap,true,17,true'";
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_reflect_get_in_the_chain_answers_as_the_native_did() {
    let source = r#"
        var out = [];
        class Base { get g() { return this === r ? "r" : this === o ? "o" : "?"; } set only(v) {} }
        var o = new Base(); o.a = 1; o[2] = "two";
        Object.defineProperty(o, "own", { get() { return this === r ? "own-r" : "own-o"; }, configurable: true });
        var r = { marker: true };
        var sym = Symbol("s"); o[sym] = "sym";
        var key = { toString() { return "a"; } };
        var p = new Proxy({ a: "pa" }, {});
        for (var round = 0; round < 3; round++) {
            out.push(Reflect.get(o, "a"), Reflect.get(o, "g"), Reflect.get(o, "g", r), Reflect.get(o, "own", r), Reflect.get(o, "only"), Reflect.get(o, "missing"));
            out.push(Reflect.get(o, sym), Reflect.get(o, "2"), Reflect.get(o, 2), Reflect.get(o, key), Reflect.get(p, "a"), Reflect.get(p, "a", r), Reflect.get(o, "toString") === Object.prototype.toString);
            out.push(Reflect.get([1, 2], "length"), Reflect.get(new Uint8Array(3), "length"), typeof Reflect.get(function () {}, "prototype"), Reflect.get(Math, "PI"), typeof Reflect.get(Math, "max"));
            out.push(Reflect.get({ undefined: "u" }), Reflect.get("str".constructor, "name"));
            try { Reflect.get(1, "a"); } catch (e) { out.push(e.name); }
            try { Reflect.get(o, { toString() { throw new RangeError("k"); } }); } catch (e) { out.push(e.message); }
            try { Reflect.get({ get t() { throw new SyntaxError("g"); } }, "t"); } catch (e) { out.push(e.name); }
        }
        out.join("|")
    "#;
    let round = "1|o|r|own-r|||sym|two|two|1|pa|pa|true|2|3|object|3.141592653589793|function|u|String|TypeError|k|SyntaxError";
    let expected = format!("'{}'", [round; 3].join("|"));
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn an_apply_in_the_chain_answers_as_the_native_did() {
    let source = r#"
        var out = [];
        function sum() { var s = this === undefined ? "u" : this === globalThis ? "g" : typeof this; for (var i = 0; i < arguments.length; i++) s += "," + arguments[i]; return s; }
        function strictSum() { "use strict"; return String(this) + ":" + arguments.length; }
        function forward(a, b) { a = 10; return sum.apply(this, arguments); }
        function forwardStrict(a, b) { "use strict"; a = 10; return sum.apply(this, arguments); }
        class C {}
        var bound = sum.bind("b", 0);
        var long = Array.from({ length: 100 }, (_, i) => i);
        for (var round = 0; round < 3; round++) {
            out.push(sum.apply({}, [1, 2]), sum.apply(null, []), sum.apply(undefined), strictSum.apply(null, [1]), strictSum.apply(5, []));
            out.push(forward.call("x", 1, 2, 3), forwardStrict.call("y", 1, 2), bound.apply("z", [1]), sum.apply(0, [1, , 3]).length);
            out.push(Reflect.apply(sum, "r", [4, 5]), Reflect.apply(strictSum, 7, []), sum.apply("l", long).length, sum.apply("o", { length: 2, 0: "p", 1: "q" }));
            try { sum.apply(null, "ab"); } catch (e) { out.push(e.name); }
            try { Reflect.apply(sum, null); } catch (e) { out.push(e.name); }
            try { Reflect.apply({}, null, []); } catch (e) { out.push(e.name); }
            try { Function.prototype.apply.call({}, null, []); } catch (e) { out.push(e.name); }
            try { C.apply(null, []); } catch (e) { out.push(e.name); }
            try { Reflect.apply(C, null, []); } catch (e) { out.push(e.name); }
            out.push(Math.max.apply(null, [3, 9, 2]), String.fromCharCode.apply(null, [104, 105]), [].concat.apply([1], [[2], [3]]).join(""));
        }
        out.join("|")
    "#;
    let round = "object,1,2|g|g|null:1|5:0|object,10,2,3|object,1,2|object,0,1|20|object,4,5|7:0|296|object,p,q|\
        TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|9|hi|123";
    let expected = format!("'{}'", [round; 3].join("|"));
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_switch_over_a_script_s_consts_takes_the_clause_the_comparisons_would() {
    let source = r#"
        var out = [];
        try { early(1); } catch (e) { out.push(e.name); }
        const A = Symbol("A"), B = Symbol("B"), C = Symbol("C"), D = Symbol("D"), E = {}, Z = -0, N = NaN, T = true, U = undefined, NUL = null, B2 = B;
        function pick(v) {
            switch (v) {
                case A: return "A"; case B: return "B"; case C: return "C";
                default: return "def";
                case D: return "D"; case E: return "E"; case Z: return "zero"; case N: return "nan";
                case T: return "true"; case U: return "undef"; case NUL: return "null"; case B2: return "B2";
            }
        }
        function fall(v) { var s = ""; switch (v) { case A: s += "a"; case B: s += "b"; break; case C: s += "c"; case D: s += "d"; } return s; }
        const S1 = "s1", S2 = "s2", S3 = "s3", S4 = "s4";
        function strings(v) { switch (v) { case S1: return 1; case S2: return 2; case S3: return 3; case S4: return 4; } return 0; }
        function early(v) { switch (v) { case L1: return 1; case L2: return 2; case L3: return 3; case L4: return 4; } return 0; }
        const L1 = 1, L2 = 2.5, L3 = 3, L4 = 2 ** 40;
        var evaled = (0, eval)("const P = 1, Q = 2, R = 3, W = 4; (function (v) { switch (v) { case P: return 'p'; case Q: return 'q'; case R: return 'r'; case W: return 'w'; } return '-'; })");
        for (var round = 0; round < 3; round++) {
            out.push([A, B, C, D, E, {}, 0, -0, NaN, true, false, undefined, null, "A", 1n, Symbol("A")].map(pick).join(""));
            out.push([A, B, C, D, E].map(fall).join("."));
            out.push(["s1", "s" + "2", "s3", "s4", "x", 1].map(strings).join(""));
            out.push([1, 2.5, 3, 2 ** 40, 1.0, "1", 4].map(early).join(""));
            out.push([1, 2, 3, 4, 5].map(evaled).join(""));
        }
        out.join(",")
    "#;
    let round = "ABCDEdefzerozerodeftruedefundefnulldefdefdef,ab.b.cd.d.,123400,1234100,pqrw-";
    let expected = format!("'ReferenceError,{}'", [round; 3].join(","));
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn has_answers_from_the_shared_table_as_the_walk_did() {
    let source = r"
        var out = [];
        var top = { d: 4 }, mid = Object.create(top); mid.c = 3;
        var o = Object.create(mid); o.a = 1;
        var other = Object.create(mid); other.b = 2;
        var s = Symbol('s');
        function ask(x) { return [Reflect.has(x, 'a'), Reflect.has(x, 'c'), Reflect.has(x, 'd'), Reflect.has(x, 'e'), 'd' in x, 'e' in x, Reflect.has(x, s)].map(Number).join(''); }
        for (var round = 0; round < 3; round++) out.push(ask(o), ask(other));
        top.e = 5; out.push(ask(o), ask(other));
        delete top.d; out.push(ask(o));
        mid[s] = 1; out.push(ask(o));
        Object.setPrototypeOf(mid, null); out.push(ask(o));
        Object.setPrototypeOf(mid, { get d() { return 1; } }); out.push(ask(o));
        delete o.a; out.push(ask(o));
        function f() {} out.push([Reflect.has(f, 'caller'), Reflect.has(f, 'length'), Reflect.has(f, 'bind'), Reflect.has(f, 'zz')].map(Number).join(''));
        var arr = [1, 2]; out.push([Reflect.has(arr, 'length'), Reflect.has(arr, 'push'), Reflect.has(arr, '0'), Reflect.has(arr, 'zz')].map(Number).join(''));
        Array.prototype.zz = 1; out.push([Reflect.has(arr, 'zz'), 'zz' in arr].map(Number).join('')); delete Array.prototype.zz;
        out.join(',')
    ";
    let expected = "'1110100,0110100,1110100,0110100,1110100,0110100,1111110,0111110,1101010,1101011,1100001,1110101,0110101,1110,1110,11'";
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn every_proxy_read_answers_as_the_slow_path_did() {
    let source = r#"
        var out = [];
        var seen = [];
        var handler = { get(t, k, r) { seen.push(r === proxied); return k === "m" ? function () { return this === proxied; } : t[k] * 2; } };
        var proxied = new Proxy({ a: 1, b: 2 }, handler);
        var plain = new Proxy({ a: 3, m() { return this === plain; } }, {});
        var thrower = new Proxy({}, { get() { throw new RangeError("trap"); } });
        class Ref { constructor(v) { this._v = v; } get value() { return this._v; } }
        var ref = new Proxy(new Ref(5), { get(t, k, r) { return Reflect.get(t, k, r); } });
        var frozen = new Proxy(Object.freeze({ a: 7 }), { get() { return 8; } });
        function viaProp(f) { return f().a; }
        function viaPropCall(p) { return [p][0].m(); }
        function viaLocalCall(p) { return p.m(); }
        var captured = proxied;
        function viaVar() { return captured.b; }
        function viaThis() { return this.b; }
        function viaThisCall() { return this.m(); }
        for (var round = 0; round < 3; round++) {
            out.push(viaProp(() => proxied), viaProp(() => plain), viaPropCall(proxied), viaPropCall(plain), viaLocalCall(proxied), viaLocalCall(plain));
            out.push(viaVar(), viaThis.call(proxied), viaThis.call(plain), viaThisCall.call(proxied), viaThisCall.call(plain), ref.value);
            try { viaProp(() => thrower); } catch (e) { out.push(e.message); }
            try { viaPropCall(thrower); } catch (e) { out.push(e.message); }
            try { viaThis.call(thrower); } catch (e) { out.push(e.message); }
            try { viaProp(() => frozen); } catch (e) { out.push(e instanceof TypeError); }
        }
        var revocable = Proxy.revocable({ a: 9 }, {});
        for (var round = 0; round < 2; round++) out.push(viaProp(() => revocable.proxy), viaThis.call(revocable.proxy));
        revocable.revoke();
        try { viaProp(() => revocable.proxy); } catch (e) { out.push(e instanceof TypeError); }
        try { viaThis.call(revocable.proxy); } catch (e) { out.push(e instanceof TypeError); }
        out.push(seen.join(""));
        out.join(",")
    "#;
    let rounds = "2,3,true,true,true,true,4,4,,true,true,5,trap,trap,trap,true,".repeat(3);
    let seen = "true".repeat(18);
    let expected = format!("'{rounds}9,,9,,true,true,{seen}'");
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn an_absent_name_is_the_tables_answer_for_every_kind_that_keeps_its_names_in_its_layout() {
    let source = r#"
        var out = [];
        function read(o) { return o.__v_raw; }
        function len(o) { return o.length; }
        function legacy(f) { try { return String(f.caller); } catch (e) { return e.name; } }
        var things = [new Map, new Set, [1, 2], function () {}, new Date(0), /x/, Promise.resolve(), new WeakMap, new Map().keys()];
        for (var round = 0; round < 3; round++) for (var thing of things) out.push(read(thing) === undefined);
        Map.prototype.__v_raw = "map"; Array.prototype.__v_raw = "array"; Function.prototype.__v_raw = "function";
        for (var thing of things) out.push(String(read(thing)));
        var own = new Map; own.__v_raw = "own"; out.push(read(own));
        for (var round = 0; round < 3; round++) {
            out.push(len(new Map), len([1, 2, 3]), len(function (a, b) {}), legacy(function () {}), legacy(function () { "use strict"; }));
        }
        // A strict function has no `caller` once its prototype's is gone, and shares its layout
        // with a sloppy one, whose own `caller`, not its layout's, is `null`.
        delete Function.prototype.caller;
        for (var round = 0; round < 3; round++) out.push(legacy(function () { "use strict"; }), legacy(function () {}));
        out.join(",")
    "#;
    let absent = ["true"; 27].join(",");
    let found =
        "map,undefined,array,function,undefined,undefined,undefined,undefined,undefined,own";
    let lengths = ",,3,2,null,TypeError".repeat(3);
    let callers = ",undefined,null".repeat(3);
    let expected = format!("'{absent},{found}{lengths}{callers}'");
    // Compiled after a call, where the compiler writes out what the sites noted absent.
    for compiling in [false, true] {
        let mut engine = Engine::new();
        engine.set_compiling(compiling);
        if compiling {
            engine.stress_jit(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            expected,
            "compiling {compiling}"
        );
    }
}

#[test]
fn a_default_sort_of_a_few_strings_answers_as_the_general_one() {
    shows(
        r#"
        var out = [];
        var rope = "ab" + "0".repeat(30);
        out.push(["b", "a", "c", "a"].sort().join());
        out.push(["\u{1F600}", "￿", "z", "é", "e", "E"].sort().map(s => s.codePointAt(0)).join());
        out.push([rope, "ab", "aa" + rope].sort().map(s => s.length).join());
        var sorted = ["a", "b", "c"]; out.push(sorted.sort() === sorted && sorted.join() === "a,b,c");
        var sixteen = []; for (var i = 16; i > 0; i--) sixteen.push("w" + String.fromCharCode(64 + i));
        out.push(sixteen.sort().join("").length + sixteen[0] + sixteen[15]);
        out.push(sixteen.concat(["w@"]).sort()[0]);
        out.push(["b", 1, "a"].sort().join());
        try { Object.freeze(["a", "b"]).sort(); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
        var held = ["b", "a"]; Object.defineProperty(held, 0, { writable: false });
        try { held.sort(); out.push("no throw"); } catch (e) { out.push(e instanceof TypeError); }
        out.push(Object.seal(["b", "a"]).sort().join() + Object.preventExtensions(["d", "c"]).sort().join());
        out.join(" ")
        "#,
        "'a,a,b,c 69,101,122,233,128512,65535 34,2,32 true 32wAwP w@ 1,a,b true true a,bc,d'",
    );
}

/// `splice` and `unshift` of arrays of each kind, against a splice written out of `slice` and
/// `concat`, with integer and other starts and counts, an answer kept and one dropped, and the
/// kinds the receiver's loops read afterwards, compiled.
#[test]
fn splice_answers_as_the_method_for_every_index_and_kind_of_array() {
    let mut engine = Engine::new();
    engine.stress_jit(7);
    let shown = engine.eval_to_string(
        r"
        function integer(value) { const n = Math.trunc(Number(value)); return n !== n ? 0 : n; }
        function written(a, start, count, ...items) {
          const length = a.length, s = integer(start);
          const from = s < 0 ? Math.max(length + s, 0) : Math.min(s, length);
          const taken = Math.min(Math.max(integer(count), 0), length - from);
          return [a.slice(0, from).concat(items, a.slice(from + taken)), a.slice(from, from + taken)];
        }
        function kinds(a) {
          let s = '';
          for (let i = 0; i < a.length; i++)
            s += a[i] === undefined ? 'u' : typeof a[i] === 'number' ? (Number.isInteger(a[i]) ? 'i' : 'd') : 's';
          return s;
        }
        function sum(a) {
          let s = 0;
          for (let i = 0; i < a.length; i++)
            s += a[i] === undefined ? 100 : typeof a[i] === 'number' ? a[i] : a[i].length;
          return s;
        }
        function shown(a, removed) { return a.length + ':' + kinds(a) + ':' + sum(a) + '/' + removed.length + ':' + kinds(removed); }
        const starts = [0, 1, 3, -1, -3, -100, 100, 2.5, -0, NaN, undefined, '2'];
        const counts = [0, 1, 2, -5, 100, 1.5, NaN, undefined, '1'];
        const makes = [() => [1, 2, 3, 4, 5], () => [1.5, 2.5, 3.5, 4.5], () => ['a', 'b', 1, 'c', 2], () => [1, , 3, 4]];
        let wrong = null;
        for (let round = 0; round < 40 && !wrong; round++) {
          for (const start of starts) for (const count of counts) for (const make of makes) {
            const a = make();
            const removed = a.splice(start, count, 'x', 2.5, 7);
            const [want, wantRemoved] = written(make(), start, count, 'x', 2.5, 7);
            const b = make();
            b.splice(start, count);
            const [wantB] = written(make(), start, count);
            const got = shown(a, removed) + ' ' + shown(b, []), expected = shown(want, wantRemoved) + ' ' + shown(wantB, []);
            if (got !== expected) { wrong = [round, String(start), String(count), make().join(), got, expected].join(' '); break; }
          }
        }
        const u = [1, 2]; u.unshift('s', 0.5);
        wrong || kinds(u) + sum(u)
        ",
    );
    assert_eq!(shown.unwrap(), "'sdii4.5'");
}

#[test]
fn a_splice_whose_argument_resizes_the_array_keeps_to_the_captured_length() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let shown = engine.eval_to_string(
        r#"
        const out = [];
        // Shrink to one element while `start` is coerced. The delete count is read at the captured
        // length, so the removed array holds the one survivor and holes, the receiver four long.
        { const a = new Array(64).fill(1.5); const r = a.splice({ valueOf() { a.length = 1; return 0; } }, 60);
          out.push(a.length + ":" + r.length + ":" + r[0] + ":" + r[1] + ":" + (5 in r)); }
        // Grow by a hundred while `start` is coerced. The delete count stays two of the captured
        // four, so the removed array is the two originals, the receiver `4 - 2 + 1` long.
        { const a = [1.5, 2.5, 3.5, 4.5]; const r = a.splice({ valueOf() { for (let i = 0; i < 100; i++) a.push(i + 0.25); return 1; } }, 2, 9.5);
          out.push(a.length + ":" + r.length + ":" + r[0] + ":" + r[1] + ":" + a[1] + ":" + a[2]); }
        out.join(" ")
        "#,
    );
    assert_eq!(
        shown.unwrap(),
        "'4:60:1.5:undefined:false 3:2:2.5:3.5:9.5:4.5'"
    );
}

#[test]
fn regexp_literal_replacement_preserves_matches_and_legacy_state() {
    let source = r"
        function change(text, re, replacement) { return text.replace(re, replacement); }
        function check() {
            const re = /(?<letter>[a-z])(\d)/dg;
            const text = change('a1 b2', re, 'X');
            const state = [text, re.lastIndex, RegExp.$1, RegExp.$2,
                RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext].join('|');
            const missed = change('---', re, 'Y');
            const remembered = RegExp.lastMatch;
            const wide = '\u{1f600}'.replace(/(?:)/gu, '-');
            const sticky = /a/y;
            sticky.lastIndex = 1;
            const once = 'baac'.replace(sticky, 'Z');
            const end = sticky.lastIndex;
            const stopped = 'abaa'.replace(/a/gy, 'Q');
            const kept = 'ab'.replace(Object.freeze(/a/), 'T');
            let frozen = false;
            try { 'ab'.replace(Object.freeze(/a/g), 'T'); }
            catch (error) { frozen = error instanceof TypeError; }
            return state === 'X X|0|b|2|b2|a1 |' && missed === '---' && remembered === 'b2'
                && wide === '-\u{1f600}-' && once === 'bZac' && end === 2
                && stopped === 'Qbaa' && kept === 'Tb' && frozen;
        }
        let correct = true;
        for (let i = 0; i < 800; i++) correct = check() && correct;
        correct
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
        if mode != 0 {
            assert!(
                engine.jit_counters().entered > 0,
                "replacement checks never reached generated code"
            );
        }
    }
}

#[test]
fn regexp_global_literal_replace_agrees_with_split_and_join() {
    let source = r"
        function check(round) {
            let ok = true;
            const units = ['ab', 'a', 'b', 'x', 'abab', 'é', 'あ'];
            let text = '';
            for (let i = 0; i < round % 23; i++) text += units[(i * 7 + round) % (round % 3 === 0 ? 7 : 5)];
            for (const piece of ['', '-', 'XYZ', 'é', 'あ', '$']) {
                for (const [re, needle] of [[/ab/g, 'ab'], [/a/g, 'a'], [/abab/g, 'abab'], [/あ/g, 'あ']]) {
                    ok = ok && text.replace(re, piece) === text.split(needle).join(piece) && re.lastIndex === 0;
                }
            }
            ok = ok && 'abx'.replace(/ab/g, '') === 'x' && 'ab'.replace(/ab/g, '') === '' && 'abc'.replace(new RegExp('', 'g'), '-') === '-a-b-c-';
            const left = 'xabyab-'.replace(/ab/g, '');
            return ok && left === 'xy-' && RegExp.lastMatch === 'ab' && RegExp.leftContext === 'xaby' && RegExp.rightContext === '-';
        }
        let correct = true;
        for (let i = 0; i < 300; i++) correct = check(i) && correct;
        correct
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
    }
}

#[test]
fn a_global_replace_of_a_two_byte_subject_keeps_its_wide_units_and_every_match() {
    // One-byte needles and pieces in two-byte subjects. The answer is two bytes a unit where a
    // unit it keeps needs that, and every match is replaced, the first past the start too.
    let source = r"
        const r = [];
        r.push('\u3042xab'.replace(/ab/g, ''));
        r.push('x\u3042abyab'.replace(/ab/g, '-'));
        r.push('\u2014xx#y#zz#y#'.replace(/#y#/g, ''));
        r.push('ab\u2014cdab'.replace(/\u2014/g, '+'));
        r.join('|')
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            "'\u{3042}x|x\u{3042}-y-|\u{2014}xxzz|ab+cdab'",
            "mode {mode}"
        );
    }
}

#[test]
fn regexp_global_replace_answers_an_unchanged_subject_and_spills_its_spans() {
    let mut engine = Engine::new();
    let shown = engine.eval_to_string(
        r"
        const trim = /^\s*|\s*$/g;
        [' a b c d e '.replace(/\s/g, ''), 'x y'.replace(/\s/g, ''), 'xy'.replace(/\s/g, '-'),
         'ab'.replace(trim, ''), RegExp.leftContext, trim.lastIndex, 'ab'.replace(trim, '-'), ' ab'.replace(trim, ''),
         'abc'.replace(new RegExp('', 'g'), ''), 'abc'.replace(new RegExp('', 'g'), '-'),
         'a '.repeat(70).replace(/\s/g, '').length].join('|')
        ",
    );
    assert_eq!(
        shown.unwrap(),
        "'abcde|xy|xy|ab|ab|0|-ab-|ab|abc|-a-b-c-|70'"
    );
}

#[test]
fn regexp_literal_replacement_rechecks_conversion_and_keeps_custom_exec_observable() {
    let source = r"
        const changed = /a/g, seen = [];
        const replacement = { toString() {
            changed.lastIndex = { valueOf() {
                seen.push('index');
                changed.exec = function() { seen.push('exec'); return null; };
                return 0;
            } };
            return 'X';
        } };
        const result = 'ab'.replace(changed, replacement);
        const other = /a/g;
        const converted = 'ab'.replace(other, { toString() {
            other.exec = function() { seen.push('converted'); return null; };
            return 'Y';
        } });
        const compiled = /a/;
        const single = 'aa'.replace(compiled, { toString() { compiled.compile('a', 'g'); return 'Z'; } });
        const once = /a/;
        once.lastIndex = { valueOf() {
            seen.push('index');
            once.exec = function() { seen.push('wrong'); return null; };
            return 0;
        } };
        const coerced = 'a'.replace(once, 'Q');
        const callback = 'a1-b2'.replace(/([a-z])(\d)/g, function() { return RegExp.$1; });
        const expanded = 'a1-b2'.replace(/(?<letter>[a-z])(\d)/g, '$<letter>:$2:$$:$&');
        const empty = /(?:)/g;
        let flagReads = 0;
        Object.defineProperty(empty, 'flags', {get() { flagReads++; return 'gu'; }});
        const whole = '\u{1f600}'.replace(empty, '-');
        result === 'Xb' && converted === 'ab' && seen.join(',') === 'converted,index'
            && single === 'ZZ' && compiled.lastIndex === 0 && coerced === 'Q' && callback === 'b-b'
            && expanded === 'a:1:$:a1-b:2:$:b2' && whole === '-\u{1f600}-' && flagReads === 1
    ";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
    }
}

#[test]
fn regexp_literal_plans_preserve_unicode_results_and_legacy_state() {
    let source = r"
        function test(re, text) { return re.test(text); }
        function check() {
            const text = 'ab' + 'c.a.b-é-Ω-\u{1f600}a';
            if (!test(/(?:a)bc/, text) || !test(/a\.b/, text)
                || !test(/\xE9/, text) || !test(/Ω/u, text)) return false;
            /(?<old>x)(y)/.exec('xy');
            const plain = /a\.b/d.exec(text);
            if (plain.length !== 1 || plain.index !== 4 || plain[0] !== 'a.b'
                || plain.input !== text || plain.groups !== undefined
                || plain.indices.length !== 1 || plain.indices[0].join() !== '4,7'
                || plain.indices.groups !== undefined || RegExp.$1 !== '' || RegExp.$2 !== ''
                || RegExp.lastMatch !== 'a.b' || RegExp.leftContext !== 'abc.'
                || RegExp.rightContext !== '-é-Ω-\u{1f600}a') return false;
            const pair = /\u{1f600}/uy;
            pair.lastIndex = 1;
            const hit = pair.exec('\u{1f600}a');
            if (hit.index !== 0 || pair.lastIndex !== 2 || pair.exec('\u{1f600}a') !== null
                || pair.lastIndex !== 0) return false;
            const low = /\uDE00/y;
            low.lastIndex = 1;
            if (!test(low, '\u{1f600}') || low.lastIndex !== 2
                || test(/\uDE00/u, '\u{1f600}') || !test(/\uDE00/u, '\uDE00')) return false;
            const global = /abc/g;
            global.lastIndex = 1;
            if (!test(global, 'abc abc') || global.lastIndex !== 7
                || test(global, 'abc abc') || global.lastIndex !== 0) return false;
            global.lastIndex = Infinity;
            if (test(global, text) || global.lastIndex !== 0) return false;
            if (!test(Object.freeze(/abc/), text)) return false;
            for (const input of ['abc', '---']) {
                let threw = false;
                try { test(Object.freeze(/abc/g), input); }
                catch (error) { threw = error instanceof TypeError; }
                if (!threw) return false;
            }
            return 'abc-abc'.match(/abc/g).join() === 'abc,abc'
                && 'abc-abc'.replace(/abc/g, 'X') === 'X-X'
                && 'a::b::c'.split(/::/).join() === 'a,b,c'
                && Array.from('abc-abc'.matchAll(/abc/g), m => m.index).join() === '0,4';
        }
        let correct = true;
        for (let i = 0; i < 600; i++) correct = check() && correct;
        correct
    ";
    for mode in 0..3 {
        let mut engine = Engine::new();
        engine.set_compiling(mode != 0);
        engine.stress_jit(1);
        if mode == 2 {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
        if mode != 0 {
            assert!(
                engine.jit_counters().entered > 0,
                "literal regexp checks never reached generated code"
            );
        }
    }
}

#[test]
fn regexp_exec_reads_current_matcher_after_last_index_conversion() {
    let source = r"
        const re = /old/;
        let calls = 0;
        re.lastIndex = { valueOf() { calls++; re.compile('(?<new>b)', 'dy'); return 1; } };
        const captured = re.exec('ab');
        const first = captured[0] === 'b' && captured[1] === 'b' && captured.index === 1
            && captured.groups.new === 'b' && captured.indices[1].join() === '1,2'
            && re.lastIndex === 2 && calls === 1;
        const other = /(old)/g;
        other.lastIndex = { valueOf() { other.compile('abc', ''); return 99; } };
        const literal = other.exec('abc');
        const second = literal.length === 1 && literal[0] === 'abc' && other.lastIndex === 0;
        const missed = /old/;
        missed.lastIndex = { valueOf() { missed.compile('abc', 'g'); return 8; } };
        const third = missed.exec('abc') === null && missed.lastIndex === 0;
        let frozen = 0;
        for (const input of ['abc', '---']) {
            const re = /abc/g;
            re.lastIndex = { valueOf() { Object.freeze(re); return 0; } };
            try { re.test(input); }
            catch (error) { if (error instanceof TypeError) frozen++; }
        }
        const nested = /abc/g;
        nested.lastIndex = { valueOf() { /(x)/.exec('x'); return 0; } };
        const fourth = nested.test('abc') && RegExp.lastMatch === 'abc' && RegExp.$1 === '';
        first && second && third && frozen === 2 && fourth
    ";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_gc(1);
        }
        assert_eq!(engine.eval_to_string(source).unwrap(), "true");
    }
}

#[test]
fn spread_and_destructuring() {
    shows("[...[1, 2], 3].length", "3");
    shows("const [a, b] = [1, 2]; a + b", "3");
    shows("const [a, ...rest] = [1, 2, 3]; rest.length", "2");
    shows("const {a, b} = {a: 1, b: 2}; a + b", "3");
    shows("const {a: x} = {a: 1}; x", "1");
    shows("const {a = 5} = {}; a", "5");
    shows("const [a = 5] = []; a", "5");
    shows("function f(...a) { return a.length } f(...[1, 2, 3])", "3");
    shows("const o = {...{a: 1}, b: 2}; o.a + o.b", "3");
    shows("let a, b; [a, b] = [1, 2]; a + b", "3");
    shows("const [[a]] = [[1]]; a", "1");
}

#[test]
fn many_weak_refs_read_in_one_job_keep_their_targets() {
    let source = r"
        const refs = [];
        for (let i = 0; i < 3000; i++) refs.push(new WeakRef({ i }));
        let sum = 0;
        for (const ref of refs) sum += ref.deref().i;
        for (const ref of refs) sum += ref.deref().i;
        sum;
    ";
    let mut engine = Engine::new();
    engine.stress_gc(1);
    assert_eq!(engine.eval_to_string(source).unwrap(), "8997000");
}

#[test]
fn typed_set_from_an_array_converts_as_the_long_way_does() {
    let source = r"
        const out = [];
        const show = (array) => out.push(Array.from(array).join());
        const numbers = [1, -1, 256.7, NaN, -0, 1e300, -Infinity, 0.5, 2.5, 3.5];
        for (const Kind of [Uint8Array, Uint8ClampedArray, Int16Array, Float32Array, Float64Array]) {
            const target = new Kind(12);
            target.set(numbers, 1);
            show(target);
        }
        const doubles = [0.25, 1.5, 2.75];
        const target = new Float64Array(5);
        target.set(doubles, 2);
        show(target);
        // A hole reads the prototype, and a value read later sees what an earlier one changed.
        Array.prototype[1] = 7;
        const holey = [1, , 3];
        const into = new Uint8Array(3);
        into.set(holey);
        delete Array.prototype[1];
        show(into);
        const changing = [1, { valueOf() { changing[2] = 9; return 2; } }, 3, 'x', '4'];
        const after = new Int8Array(5);
        after.set(changing);
        show(after);
        const long = Array.from({ length: 1000 }, (_, index) => index);
        const wide = new Uint16Array(1001);
        wide.set(long, 1);
        out.push(wide[1] + ',' + wide[1000] + ',' + wide.reduce((sum, value) => sum + value, 0));
        try { new Uint8Array(2).set([1, 2, 3]); } catch (error) { out.push(error.name); }
        try { new BigInt64Array(1).set([1]); } catch (error) { out.push(error.name); }
        out.join(' | ');
    ";
    let mut engine = Engine::new();
    engine.stress_gc(1);
    assert_eq!(
        engine.eval_to_string(source).unwrap(),
        "'0,1,255,0,0,0,0,0,0,2,3,0 | 0,1,0,255,0,0,255,0,0,2,4,0 | \
         0,1,-1,256,0,0,0,0,0,2,3,0 | 0,1,-1,256.70001220703125,NaN,0,Infinity,-Infinity,0.5,2.5,3.5,0 | \
         0,1,-1,256.7,NaN,0,1e+300,-Infinity,0.5,2.5,3.5,0 | 0,0,0.25,1.5,2.75 | 1,7,3 | \
         1,2,9,0,4 | 0,999,499500 | RangeError | TypeError'"
    );
}

#[test]
fn typed_set_from_ints_takes_each_byte_as_the_kind_converts_it() {
    // Ints go to a one-byte kind straight, wrapped or clamped, and a run past one chunk, a double
    // among them or a non-number after them still comes out as the conversion says.
    let source = "
        const out = [];
        const ints = [0, 1, -1, 255, 256, -129, 300, -5, 2147483647, -2147483648];
        for (const Kind of [Uint8Array, Int8Array, Uint8ClampedArray]) {
            const into = new Kind(ints.length);
            into.set(ints);
            out.push(into.join());
        }
        const long = Array.from({ length: 2500 }, (_, index) => index - 1000);
        long[1500] = 2.5;
        long[2100] = -0;
        for (const Kind of [Uint8Array, Uint8ClampedArray]) {
            const into = new Kind(2501);
            into.set(long, 1);
            const sum = into.reduce((total, value) => total + value, 0);
            out.push([into[1], into[1024], into[1025], into[1501], into[2101], sum].join());
        }
        const stops = [1, 2, { valueOf() { return 300; } }, 4];
        const into = new Uint8ClampedArray(4);
        into.set(stops);
        out.push(into.join());
        out.join(' | ');
    ";
    let mut engine = Engine::new();
    assert_eq!(
        engine.eval_to_string(source).unwrap(),
        "'0,1,255,255,0,127,44,251,255,0 | 0,1,-1,-1,0,127,44,-5,-1,0 | \
         0,1,0,255,255,0,255,0,255,0 | 24,23,24,2,0,317256 | 0,23,24,2,0,349352 | 1,2,255,4'"
    );
}

#[test]
fn typed_copy_within_preserves_nan_bits_and_overlapping_views() {
    let source = r"
        function verify(Words, Floats, values, shared) {
            const storage = shared ? new SharedArrayBuffer(6 * Words.BYTES_PER_ELEMENT)
                : new ArrayBuffer(6 * Words.BYTES_PER_ELEMENT);
            const words = new Words(storage);
            const zero = typeof values[0] === 'bigint' ? 0n : 0;
            words[0] = values[0]; words[5] = values[1];
            words[1] = values[0]; words[2] = values[1]; words[3] = zero;
            const view = new Floats(storage, Floats.BYTES_PER_ELEMENT, 4);
            view.copyWithin(1, 0, 3);
            if (words[2] !== values[0] || words[3] !== values[1] || words[4] !== zero)
                throw new Error('backward copy lost bits');
            view.copyWithin(0, 1, 4);
            if (words[1] !== values[0] || words[2] !== values[1] || words[3] !== zero)
                throw new Error('forward copy lost bits');
            if (words[0] !== values[0] || words[5] !== values[1]) throw new Error('escaped view');
        }
        for (const shared of [false, true]) {
            verify(Uint16Array, Float16Array, [0x7e42, 0xfeaa], shared);
            verify(Uint32Array, Float32Array, [0x7fc00042, 0xffc000aa], shared);
            verify(BigUint64Array, Float64Array, [0x7ff8000000000042n, 0xfff80000000000aan], shared);
        }
        'ok';
    ";
    let mut engine = Engine::new();
    engine.stress_gc(1);
    assert_eq!(engine.eval_to_string(source).unwrap(), "'ok'");
}

#[test]
fn a_typed_copy_within_of_nothing_asks_nothing_of_a_buffer_its_arguments_took() {
    let source = r"
        const answers = [];
        function attempt(make) {
            try { const [view, run] = make(); answers.push(run() === view); }
            catch (e) { answers.push(e.constructor.name); }
        }
        const detach = (view, index) => ({ valueOf() { view.buffer.transfer(); return index; } });
        const shrink = (view, index) => ({ valueOf() { view.buffer.resize(0); return index; } });
        attempt(() => { const v = new Int8Array(0); return [v, () => v.copyWithin(detach(v, 0), 0)]; });
        attempt(() => { const v = new Int8Array(8); return [v, () => v.copyWithin(detach(v, 8), 0)]; });
        attempt(() => { const v = new Int8Array(8); return [v, () => v.copyWithin(0, 0, detach(v, 0))]; });
        attempt(() => { const v = new Int8Array(8); return [v, () => v.copyWithin(0, detach(v, 4), 2)]; });
        attempt(() => { const v = new Int8Array(8); return [v, () => v.copyWithin(0, detach(v, 1))]; });
        attempt(() => {
            const v = new Int8Array(new ArrayBuffer(8, { maxByteLength: 16 }), 4, 2);
            return [v, () => v.copyWithin(0, shrink(v, 2))];
        });
        attempt(() => {
            const v = new Int8Array(new ArrayBuffer(8, { maxByteLength: 16 }), 4, 2);
            return [v, () => v.copyWithin(0, shrink(v, 1))];
        });
        answers.join();
    ";
    let mut engine = Engine::new();
    assert_eq!(
        engine.eval_to_string(source).unwrap(),
        "'true,true,true,true,TypeError,true,TypeError'"
    );
}

#[test]
fn prototypes() {
    shows("const proto = {x: 1}; Object.create(proto).x", "1");
    shows(
        "const o = Object.create(null); typeof o.toString",
        "'undefined'",
    );
    shows("function F() {} F.prototype.x = 1; new F().x", "1");
    shows("function F() { this.y = 2 } new F().y", "2");
    shows("function F() {} new F() instanceof F", "true");
    shows("[] instanceof Array", "true");
    shows("[] instanceof Object", "true");
    shows("Object.getPrototypeOf([]) === Array.prototype", "true");
    shows("({}).hasOwnProperty('toString')", "false");
    shows("({a: 1}).hasOwnProperty('a')", "true");
}

#[test]
fn classes() {
    shows("class A { m() { return 1 } } new A().m()", "1");
    shows("class A { constructor(x) { this.x = x } } new A(5).x", "5");
    shows("class A { static m() { return 1 } } A.m()", "1");
    shows("class A { get x() { return 1 } } new A().x", "1");
    shows(
        "class A {} class B extends A {} new B() instanceof A",
        "true",
    );
    shows(
        "class A { m() { return 1 } } class B extends A {} new B().m()",
        "1",
    );
    shows("class A {} typeof A", "'function'");
}

#[test]
fn only_a_sloppy_plain_function_answers_its_legacy_caller_and_arguments() {
    // A class extending a sloppy function inherits that function's accessors, and they refuse it,
    // as they refuse every receiver but a sloppy plain function.
    let source = "function B() {}
        const subjects = {
          sloppy: function () {}, strict: function () { 'use strict'; }, klass: class {},
          derived: class extends B {}, arrow: () => 1, asyncFn: async function () {},
          gen: function* () {}, bound: (function () {}).bind(null), native: Math.max,
          method: ({ m() {} }).m,
        };
        const out = [];
        for (const name in subjects) {
          const s = subjects[name];
          if (!Object.prototype.hasOwnProperty.call(s, 'caller')) Object.setPrototypeOf(s, B);
          const read = (p) => { try { return String(s[p]); } catch (e) { return e.constructor.name; } };
          out.push(name + '=' + read('caller') + '/' + read('arguments'));
        }
        out.join(' ')";
    shows(
        source,
        "'sloppy=null/null strict=TypeError/TypeError klass=TypeError/TypeError \
         derived=TypeError/TypeError arrow=TypeError/TypeError asyncFn=TypeError/TypeError \
         gen=TypeError/TypeError bound=TypeError/TypeError native=TypeError/TypeError \
         method=TypeError/TypeError'",
    );
}

#[test]
fn strings() {
    shows("'abc'.length", "3");
    shows("'abc'[1]", "'b'");
    shows("'abc'.charAt(1)", "'b'");
    shows("'abc'.charCodeAt(0)", "97");
    shows("'abc'.toUpperCase()", "'ABC'");
    shows("'ABC'.toLowerCase()", "'abc'");
    shows("'abc'.indexOf('b')", "1");
    shows("'abc'.includes('b')", "true");
    shows("'abc'.slice(1)", "'bc'");
    shows("'abc'.slice(-1)", "'c'");
    shows("'abc'.substring(1, 2)", "'b'");
    shows("'a,b'.split(',').length", "2");
    shows("'  a  '.trim()", "'a'");
    shows("' \\t\\n '.trimStart().length", "0");
    shows("' \\t\\n '.trimEnd().length", "0");
    shows("'\\u3000\\u2028'.trimStart().length", "0");
    shows("'\\u3000a\\u2028'.trimEnd()", "'\u{3000}a'");
    shows("'ab'.repeat(3)", "'ababab'");
    shows("'abc'.replace('b', 'X')", "'aXc'");
    shows("[...'abc'].length", "3");
    shows("'a' + 'b' + 'c'", "'abc'");
    shows("String(1)", "'1'");
    shows("String(null)", "'null'");
    shows("`a${1 + 1}b`", "'a2b'");
    shows("`${'x'}`", "'x'");
}

#[test]
fn numbers() {
    shows("(255).toString(16)", "'ff'");
    shows("(1.5).toFixed(2)", "'1.50'");
    shows("Number('1')", "1");
    shows("Number('')", "0");
    shows("Number('x')", "NaN");
    shows("Number.isInteger(1)", "true");
    shows("Number.isInteger(1.5)", "false");
    shows("parseInt('42px')", "42");
    shows("parseInt('0x10')", "16");
    shows("parseFloat('1.5x')", "1.5");
    shows("isNaN('x')", "true");
    shows("(1e21).toString()", "'1e+21'");
    shows("(1e20).toString()", "'100000000000000000000'");
}

#[test]
fn math() {
    shows("Math.max(1, 2, 3)", "3");
    shows("Math.min(1, 2, 3)", "1");
    shows("Math.abs(-1)", "1");
    shows("Math.floor(1.7)", "1");
    shows("Math.ceil(1.2)", "2");
    shows("Math.round(1.5)", "2");
    shows("Math.round(-1.5)", "-1");
    shows("Math.sqrt(9)", "3");
    shows("Math.pow(2, 10)", "1024");
    shows("Math.PI > 3.14", "true");
    shows("typeof Math.random()", "'number'");
    shows("Math.max()", "-Infinity");
}

#[test]
fn a_square_is_the_product_rounded_once() {
    // The exact square of 113735349 lies halfway between two doubles, and the product rounds to
    // the even one, which a `pow` through logarithms misses.
    shows(
        "[Math.pow(113735349, 2), 113735349 ** 2, (-113735349) ** 2, Math.pow(-0, 2), Math.pow(NaN, 2)].join()",
        "'12935729612151800,12935729612151800,12935729612151800,0,NaN'",
    );
    shows(
        "let wrong = 0; for (let i = 1; i < 20000; i++) { const y = ((i * 2654435761) | 0) ^ (i << 7); if (Math.pow(y, 2) !== y * y || (y / 7) ** 2 !== (y / 7) * (y / 7)) wrong++; } wrong",
        "0",
    );
}

#[test]
fn json() {
    shows("JSON.stringify(1)", "'1'");
    shows("JSON.stringify('a')", r#"'"a"'"#);
    shows("JSON.stringify([1, 2])", "'[1,2]'");
    shows("JSON.stringify({a: 1})", r#"'{"a":1}'"#);
    shows("JSON.stringify(undefined)", "undefined");
    shows("JSON.stringify({a: undefined})", "'{}'");
    shows("JSON.parse('1')", "1");
    shows("JSON.parse('[1,2]').length", "2");
    shows("JSON.parse('{\"a\":1}').a", "1");
    shows("JSON.parse(JSON.stringify({a: [1, 'b']})).a[1]", "'b'");
}

#[test]
fn object_statics() {
    shows("Object.keys({a: 1, b: 2}).join(',')", "'a,b'");
    shows("Object.values({a: 1}).join('')", "'1'");
    shows("Object.entries({a: 1})[0].join(':')", "'a:1'");
    shows("Object.assign({}, {a: 1}).a", "1");
    shows(
        "const o = {}; Object.defineProperty(o, 'x', {value: 1}); o.x",
        "1",
    );
    shows(
        "const o = {}; Object.defineProperty(o, 'x', {value: 1}); Object.keys(o).length",
        "0",
    );
    shows("Object.freeze({a: 1}); 'frozen'", "'frozen'");
    shows("const o = Object.freeze({a: 1}); o.a = 2; o.a", "1");
    shows("Object.isFrozen(Object.freeze({}))", "true");
    shows("Object.fromEntries([['a', 1]]).a", "1");
}

#[test]
fn property_order_is_the_one_the_specification_fixes() {
    // Integer keys ascending first, whatever order they were written in, then the string keys in
    // the order they were added.
    shows(
        "Object.keys({b: 1, 2: 1, a: 1, 1: 1}).join(',')",
        "'1,2,b,a'",
    );
}

#[test]
fn errors() {
    shows("new Error('x').message", "'x'");
    shows("new TypeError('x').name", "'TypeError'");
    shows("String(new Error('x'))", "'Error: x'");
    shows("new RangeError() instanceof Error", "true");
    shows(
        "try { undefined.x } catch (e) { e.constructor.name }",
        "'TypeError'",
    );
}

#[test]
fn a_bigint_key_is_its_value_not_its_cell() {
    // `SameValueZero` compares two BigInts by value, so the table has to hash them that way, two
    // cells holding the same number are one key.
    shows(
        "new Set([1n, 1n, BigInt(1), 2n ** 64n, 2n ** 64n]).size",
        "2",
    );
    shows("new Set([BigInt(0)]).has(BigInt(0))", "true");
    shows("new Map([[2n ** 70n, 'a']]).get(2n ** 70n)", "'a'");
    shows("new Set([-(2n ** 64n)]).has(2n ** 64n)", "false");
    shows("new Set([0n]).has(0)", "false");
}

#[test]
fn a_collection_built_from_an_array_holds_what_walking_it_would_add() {
    // The realm's adder writes an array's elements straight into the table.
    let show = "c => [...c].map(e => Array.isArray(e) ? e.join(':') : String(e)).join(',')";
    shows(&format!("({show})(new Set([1, , 3]))"), "'1,undefined,3'");
    shows(
        &format!("({show})(new Set([1.5, NaN, -0, 0, NaN, 2.5]))"),
        "'1.5,NaN,0,2.5'",
    );
    shows(
        &format!("({show})(new Map([[1, 'a'], [1, 'b'], [2, 'c']]))"),
        "'1:b,2:c'",
    );
    shows(
        &format!("({show})(new Map([[1, , ], [2, 'x']]))"),
        "'1:,2:x'",
    );
    shows(
        "try { new Map([[1, 2], 5]) } catch (e) { e.constructor.name }",
        "'TypeError'",
    );
}

#[test]
fn f_arguments_is_a_new_object_that_sees_the_current_parameters() {
    // `f.arguments` is built anew at each read, from the frame's parameter slots as they are now.
    shows(
        "function f(x) { x++; return g(f); } function g(h) { return [h.arguments === h.arguments, h.arguments[0], h.arguments.length].join(); } f(1, 2, 3)",
        "'false,2,3'",
    );
    // A closed-over parameter keeps what the caller wrote, as do non-simple lists, an assigned one
    // shows the assignment, and extra arguments are the call's.
    shows(
        "function g(h) { return Array.prototype.join.call(h.arguments, ','); } \
         function captured(x) { const k = () => x; x++; return g(captured); } \
         function defaulted(x, y = 5) { x++; return g(defaulted); } \
         function assigned(x) { x = 9; return g(assigned); } \
         [captured(1, 2), defaulted(1, 2), assigned(1, 2, 3)].join('|')",
        "'1,2|1,2|9,2,3'",
    );
}

#[test]
fn a_detached_buffer_has_no_room_to_grow_into() {
    shows(
        "const b = new ArrayBuffer(4, { maxByteLength: 8 }); const kept = b.transfer(); [b.byteLength, b.maxByteLength, b.resizable].join()",
        "'0,0,true'",
    );
}

#[test]
fn a_slice_copies_what_is_left_of_a_source_the_constructor_shrank() {
    shows(
        "let rab; let shrink = false; class M extends ArrayBuffer { constructor(...a) { super(...a); if (shrink) rab.resize(2); } } \
         rab = new M(4, { maxByteLength: 8 }); new Uint8Array(rab).fill(1); shrink = true; \
         const sliced = rab.slice(); [rab.byteLength, sliced.byteLength, new Uint8Array(sliced).join('')].join()",
        "'2,4,1100'",
    );
}

#[test]
fn a_trace_names_a_hot_function_by_the_name_the_parser_inferred() {
    // An anonymous function is named by what it was assigned to, compiled or interpreted, and one
    // with nothing inferred is a nameless frame.
    shows(
        "const handler = () => new Error('x').stack; let last; for (let i = 0; i < 300000; i++) last = handler(); \
         last.split('\\n')[1].trim().startsWith('at handler (')",
        "true",
    );
    shows(
        "let last; for (let i = 0; i < 300000; i++) last = (function () { return new Error('x').stack; })(); \
         last.split('\\n')[1].trim().startsWith('at ')",
        "true",
    );
}

#[test]
fn a_proxy_that_is_its_own_prototype_runs_out_of_stack_asking_whether_it_has_a_name() {
    // The forwarding has no trap and no call in it, so only the stack can end it, as a
    // `RangeError`.
    shows(
        "var p = new Proxy({}, {}); p.__proto__ = p; try { Reflect.has(p, 'foo') } catch (e) { e instanceof RangeError }",
        "true",
    );
}

#[test]
fn an_empty_slice_is_a_new_array_unless_the_species_says_otherwise() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            r#"
            var a = [], b = a.slice(), c = [1, 2, 3].slice(2, 1);
            class Kept extends Array {}
            var k = new Kept(), m = k.slice();
            var d = []; d.constructor = {[Symbol.species]: function (n) { return {made: n}; }};
            var e = d.slice();
            [b !== a, Array.isArray(b), b.length, Object.getPrototypeOf(b) === Array.prototype, c.length,
                m instanceof Kept, JSON.stringify(e)].join("|")
            "#,
        )
        .unwrap();
    assert_eq!(
        answer.trim_matches('\''),
        r#"true|true|0|true|0|true|{"made":0,"length":0}"#
    );
}

#[test]
fn a_primitive_receivers_wrapper_outlives_a_collection_before_its_frame() {
    for every in [1, 2, 3] {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine.stress_gc(every);
        let answer = engine
            .eval_to_string(
                "var seen; [11].forEach(function () { seen = this.valueOf() === false; }, false);
                 Number.prototype.shown = function () { return this.toString(); };
                 BigInt.prototype.toJSON = function () { return this.toString(); };
                 [seen, (7).shown(), JSON.stringify(0n), [1].map(function () { return typeof this.valueOf(); }, 'abc')[0]].join()",
            )
            .expect("the program completes");
        assert_eq!(
            answer.trim_matches('\''),
            r#"true,7,"0",string"#,
            "a collection every {every}"
        );
    }
}

#[test]
fn a_year_no_calendar_reaches_is_refused_not_clamped() {
    shows(
        "var kinds = new Set();
         for (var calendar of ['chinese', 'dangi', 'hebrew', 'islamic-umalqura', 'persian', 'indian', 'coptic', 'japanese', 'iso8601'])
           for (var year of [2 ** 31, -(2 ** 31), 2 ** 53, 1e21, 1e9, -1e9, 300000, -300000])
             for (var make of [Temporal.PlainDate, Temporal.PlainYearMonth, Temporal.PlainMonthDay, Temporal.PlainDateTime])
               for (var overflow of ['constrain', 'reject'])
                 try { make.from({year, month: 13, day: 31, calendar}, {overflow}); kinds.add('made'); } catch (e) { kinds.add(e.name); }
         [...kinds].sort().join()",
        "'RangeError,made'",
    );
}

#[test]
fn an_era_year_no_calendar_reaches_is_refused() {
    // The year an era and its year name was summed without a bound, so `eraYear: -(2 ** 63)` in
    // a before-era overflowed, and an arithmetic-checking build stopped there.
    shows(
        "var eras = { gregory: ['ce', 'bce', 'ad', 'bc'], japanese: ['reiwa', 'heisei', 'showa', 'taisho', 'meiji', 'ce', 'bce'],
           roc: ['roc', 'broc'], ethiopic: ['am', 'aa'], ethioaa: ['aa'], coptic: ['am'], buddhist: ['be'], indian: ['shaka'],
           persian: ['ap'], 'islamic-civil': ['ah', 'bh'], 'islamic-tbla': ['ah', 'bh'], 'islamic-umalqura': ['ah', 'bh'], hebrew: ['am'] };
         var kinds = new Set();
         for (var calendar in eras)
           for (var era of eras[calendar])
             for (var eraYear of [2 ** 63, -(2 ** 63), 1e21, -1e21, 2 ** 53, -(2 ** 53)])
               for (var make of [Temporal.PlainDate, Temporal.PlainYearMonth, Temporal.PlainDateTime])
                 try { make.from({ era, eraYear, month: 1, day: 1, calendar }); kinds.add('made'); } catch (e) { kinds.add(e.name); }
         [...kinds].join()",
        "'RangeError'",
    );
}

#[test]
fn alternatives_of_plain_text_match_as_the_list_of_them_does() {
    // A run of plain text alternatives is read as a tree of the starts they share, ordered by
    // their first characters. Each alternative put in a group of its own keeps the list, and the
    // two answer alike for every flag, every place an alternation can stand, case ignored, a
    // lookbehind reading backwards, and empty, astral and lone surrogate alternatives.
    shows(
        r"let seed = 7;
           const next = () => (seed = (seed * 1103515245 + 12345) % 2147483648) >> 8;
           const pieces = ['a', 'b', 'ab', 'A', 'c', '', '\u{1F600}', '\ud83d', 'é', '\\$'];
           const subjects = ['', 'a', 'ab', 'abc', 'Abab', 'ba$', 'cab\u{1F600}', '😀b', '\ud83da', 'aaabé', 'zab', 'x$ab'];
           const wraps = [(s) => s, (s) => '(' + s + ')b?', (s) => 'z?(?:' + s + ')(\\w*)', (s) => '(?=(' + s + '))', (s) => '(?:' + s + ')+$',
             (s) => '(?<=(\\w*)(?:' + s + '))', (s) => '(?i:' + s + ')', (s) => '(?:' + s + ')|a'];
           let asked = 0, wrong = 0;
           const differs = (words, flags, wrap, subject) => {
             const fast = new RegExp(wrap(words.join('|')), flags);
             const slow = new RegExp(wrap(words.map((word) => '(?:' + word + ')').join('|')), flags);
             const seen = (re) => { re.lastIndex = 0; const out = []; for (let i = 0; i < 4; i++) { const m = re.exec(subject); out.push(m && [m.index, ...m]); if (!m || !re.global && !re.sticky) break; if (m[0] === '') re.lastIndex++; } return JSON.stringify(out); };
             asked++;
             return seen(fast) !== seen(slow);
           };
           // Two first characters a case ignored makes one, and a surrogate a pair begins with.
           for (const [words, flags, wrap, subject] of [[['a', 'Ab', 'ab'], '', wraps[6], 'AB'], [['a', 'Ab', 'ab'], 'i', wraps[0], 'AB'],
               [['\u{1F600}', '\ud83d', '\ud83dx'], '', wraps[0], '\ud83d\ude00'], [['ab', 'a'], '', wraps[0], 'ab']])
             if (differs(words, flags, wrap, subject)) wrong++;
           // A literal astral character is one code point without `u` too, beside a lone half of it.
           const pair = '\ud83d\ude00';
           asked++;
           if (/😀|\ud83d|\ud83dx/.exec(pair)[0] !== /(?:😀)|(?:\ud83d)|(?:\ud83dx)/.exec(pair)[0]) wrong++;
           for (let round = 0; round < 4000; round++) {
             const words = Array.from({ length: 1 + next() % 8 }, () => Array.from({ length: next() % 4 }, () => pieces[next() % pieces.length]).join(''));
             const flags = ['', 'g', 'y', 'u', 'gu', 'v', 'i', 'iu', 'm'][next() % 9];
             const wrap = wraps[next() % wraps.length];
             try { new RegExp(wrap(words.join('|')), flags); } catch (e) { continue; }
             for (const subject of subjects) if (differs(words, flags, wrap, subject)) wrong++;
           }
           (asked > 40000) + ' ' + wrong",
        "'true 0'",
    );
}

#[test]
fn a_long_list_of_words_matches_in_time_linear_in_the_text() {
    // Twenty thousand words tried one after another at every position took a second where a tree
    // of their shared starts takes a few milliseconds.
    let mut engine = Engine::new();
    let started = thread_time();
    let found = engine
        .eval_to_string(
            "const words = Array.from({ length: 20000 }, (_, i) => 'w' + ((i * 7919) % 200000));
             (words.join(' ') + ' x').match(new RegExp(words.join('|'), 'g')).length",
        )
        .expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(found, "20000");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 400 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_pass_over_every_match_answers_as_exec_does_match_by_match() {
    // A global match, replace or split of a pattern with no groups goes on past each match in the
    // machine code where the code scans, sixty-four matches to a run, and where the engine scans
    // the attempts are laid out once. Either answers as `exec` match by match does, a pattern given
    // an `exec` of its own taking that path, empty matches, pairs and the legacy statics included.
    shows(
        r"const patterns = ['.+', '[^,]+', '[\\s\\S]{2}', '[^a]', '.(?=b)', '(?<=a).', '\\u{1F600}|.', '\\w+', '[a-z]+', 'b', '(?:)', 'a*', ',?'];
          const subjects = ['', 'ab', 'a,b,,c', 'ab'.repeat(200), 'a\u{1F600}b,'.repeat(70), '\ud83d' + 'ab,'.repeat(90), 'xyz\nab\r\nc'.repeat(30)];
          let asked = 0, wrong = 0;
          for (const pattern of patterns) for (const flags of ['g', 'gu', 'gm', 'gs', 'gv', 'gi']) {
            let fast, slow;
            try { fast = new RegExp(pattern, flags); slow = new RegExp(pattern, flags); } catch (e) { continue; }
            slow.exec = RegExp.prototype.exec;
            for (const subject of subjects) {
              const seen = (re) => {
                // Each one twice, the second search the one the machine code is compiled for.
                subject.match(re);
                const found = subject.match(re);
                const statics = [RegExp.lastMatch, RegExp.leftContext.length, RegExp.rightContext.length];
                return JSON.stringify([found, statics, subject.replace(re, '<$&>'), subject.split(re), re.lastIndex]);
              };
              asked++;
              if (seen(fast) !== seen(slow)) wrong++;
            }
          }
          (asked > 400) + ' ' + wrong",
        "'true 0'",
    );
}

#[test]
fn a_search_past_a_leading_run_finds_what_the_interpreter_finds() {
    // A failed attempt's scan goes on where its leading run ended, as the machine code noted it,
    // in the engine's scan and in the code's own that compiled JavaScript's searches take.
    // Searches of one pattern from places before and after an earlier one's, over subjects of one
    // and two bytes a unit, answer as the engine's own instructions do.
    let program = r"
        const patterns = ['\\w+$', '\\s+$', 'a+b', '\\d+px', '[a-z]+:', '^x|\\w+;', '\\w+\\s*=', 'a*c', '\\w*$', '[^,]+,$', '\\w+(?=;)', 'b+(?<=ab)', '(?<k>\\w+)\\s'];
        const subjects = ['', 'ab', 'aaab aab ab;', 'x=1; yy = 22;', 'aaaa'.repeat(30) + ' c', '12px 3 px44px', 'a,b,,cc,', 'k: v, kk:', 'abc€ ab; € a ', 'aab'.repeat(40) + '\u{1F600}b', 'aa;c'];
        const all = (re, subject, from) => {
          re.lastIndex = from;
          const found = [];
          for (let m; (m = re.exec(subject)) && found.length < 400;) {
            found.push(m.index, m[0].length);
            if (!re.global && !re.sticky) break;
            if (m[0] === '') re.lastIndex++;
          }
          return found.join(',');
        };
        const out = [];
        for (let round = 0; round < 2; round++) for (const pattern of patterns) for (const flags of ['g', 'gu', 'gi', 'gm', 'y']) {
          const re = new RegExp(pattern, flags);
          for (const subject of subjects) for (const from of [0, 7, 3, 0]) out.push(all(re, subject, from));
        }
        out.join(';')";
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        regexp_native: false,
        ..rockjumper::host::Config::default()
    });
    let expected = interpreted.eval_to_string(program).expect("it runs");
    assert!(expected.len() > 4000, "{}", expected.len());
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        assert_eq!(engine.eval_to_string(program).expect("it runs"), expected);
    }
}

#[test]
fn a_failed_search_behind_a_long_run_reads_the_run_once() {
    // Each failed attempt's scan goes on past its leading run, so a word as long as the text is
    // read once, by the engine's scan and by the machine code's own that compiled JavaScript's
    // searches take, a unit of one byte or two.
    let program = "const word = 'a'.repeat(20000);
        const find = (re, text) => re.exec(text) === null ? 0 : 1;
        let found = 0;
        for (let i = 0; i < 30; i++) for (const text of [word + ' x', word + '\\u20ac x']) {
          for (const re of [/\\w+$/, /a+\\s$/, /[a-z]+;/, /a+$/u, /a+x/]) found += find(re, text);
        }
        found";
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        let started = thread_time();
        assert_eq!(engine.eval_to_string(program).expect("it runs"), "60");
        let took = thread_time().saturating_sub(started);
        let most = std::time::Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 2 });
        assert!(took < most, "{took:?}");
    }
}

#[test]
fn a_global_literal_replace_takes_each_match_after_the_one_before() {
    // A literal's matches side by side, one overlapping the one before, at either end, many in a
    // long subject, after a first compiled code found, beside a two-byte subject and a sticky
    // search, with the statics and `lastIndex` they leave, cold and hot.
    let program = r"
        const aa = /aa/g, d2 = /d2/g, q = /'/g;
        const text = 'xd2yd2d2zd2'.repeat(5);
        const run = () => {
          const out = [];
          out.push('aaaa'.replace(aa, '-') + ' ' + 'aaa'.replace(aa, '-') + ' ' + 'baab'.replace(/aa/g, '') + ' ' + 'xyz'.replace(aa, '-'));
          out.push(text.replace(d2, '').length + text.replace(/d2/g, '#').slice(0, 12) + RegExp.lastMatch + RegExp.leftContext.length + d2.lastIndex);
          aa.exec('caab');
          out.push('caab caab'.replace(aa, '+') + RegExp.rightContext + aa.lastIndex);
          out.push(`it's 'q'`.replace(q, '') + ' ' + escape('\u4e00aa\u4e00aa'.replace(aa, '-') + '\u4e00aaa'.replace(aa, '-')) + 'a\u{1F600}b\u{1F600}'.replace(/\u{1F600}/gu, '-') + ' ' + 'aab'.replace(/a/gy, '-') + 'aba'.replace(/a/gy, '-'));
          return out.join(' ');
        };
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "-- -a bb xyz 15x#y##z#x#y##d2530 c+b c+bb0 its q %u4E00-%u4E00-%u4E00-aa-b- --b-ba";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_global_literal_replace_that_finds_nothing_writes_only_last_index() {
    // A literal searched for as text and found nowhere answers the subject itself, `lastIndex` 0
    // whatever it was where the literal is global, the statics of the match before kept, and a
    // match at the first place, a sticky one, an astral one and a two-byte subject still found,
    // cold and hot.
    let program = r"
        const run = () => {
          const out = [];
          const q = /q/g; q.lastIndex = 3;
          out.push('abc'.replace(q, 'X') + q.lastIndex);
          const n = /q/; n.lastIndex = 3;
          out.push('abc'.replace(n, 'X') + n.lastIndex);
          /(b)(c)/.exec('abc');
          'abc'.replace(/zz/g, 'X');
          out.push(RegExp.$1 + RegExp.$2 + RegExp.lastMatch);
          out.push('qbc'.replace(/q/g, 'X') + 'aqa'.replace(/a/gy, '-') + 'qqa'.replace(/q/gy, '-'));
          out.push('a\u{1F0A1}b'.replace(/\u{1F0A1}/gu, '-') + '\u4e00q'.replace(/q/g, '-') + '\u4e00x'.replace(/q/g, '-'));
          out.push(escape('\ud83d\udc00'.replace(/\udc00/g, '-') + '\ud83d\udc00'.replace(/\udc00/gu, '-')));
          return out.join(' ');
        };
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "abc0 abc3 bcbc Xbc-qa--a a-b\u{4e00}-\u{4e00}x %uD83D-%uD83D%uDC00";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_replace_of_one_match_keeps_the_subject_around_the_replacement() {
    // One match replaced in a short subject and a long one, at its start, its end, and as all of
    // it, a two-byte subject or replacement, a sticky search and the statics, by a literal and by
    // a class, cold and hot.
    let program = r"
        const long = 'y'.repeat(70) + 'q' + 'z';
        const run = () => {
          const out = [];
          for (const [a, b] of [[/a/, /[a]/], [/c/, /[c]/], [/\u4e00/, /[\u4e00]/], [/q/, /[q]/]]) {
            out.push('abc'.replace(a, '') + '|' + 'abc'.replace(b, '-'));
          }
          out.push('9.0  e115'.replace(/(\s)+e/, ''));
          out.push('ab'.replace(/a/, '') + 'ab'.replace(/[a]/, '') + 'a'.replace(/a/, '') + 'a'.replace(/[a]/, '') + '.');
          out.push(escape('a\u4e00b'.replace(/\u4e00/, 'x') + 'a\u4e00b'.replace(/[\u4e00]/, 'x') + 'ab'.replace(/b/, '\u4e00') + 'ab'.replace(/[b]/, '\u4e01')));
          const l1 = long.replace(/q/, '-'), l2 = long.replace(/[q]/, '--');
          out.push(l1.length + l1.slice(68) + l2.length + l2.slice(68));
          const st = /[b]/y; st.lastIndex = 1;
          out.push('abc'.replace(st, 'X') + st.lastIndex);
          /(r)(s)/.exec('rs');
          out.push('pq'.replace(/[q]/, 'Q') + RegExp.lastMatch + RegExp.$1);
          out.push('abc'.replace(/[b]/, '[$&]') + escape('abc'.replace(/[b]/, '\u4e00$&')) + 'abc'.replace(/b/, '<$`>'));
          return out.join(' ');
        };
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "bc|-bc ab|ab- abc|abc abc|abc 9.0115 bb. axbaxba%u4E00a%u4E01 72yy-z73yy--z aXc2 pQq \
        a[b]ca%u4E00bca<a>c";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_global_replace_goes_on_past_its_first_match_only_where_one_can_begin() {
    // Past a first match compiled code found, a rest with no unit a match begins with, and rests
    // where a `^` path cannot match but another can, under `m`, behind a lookbehind, sticky, with
    // empty matches, with groups and the statics they leave, over one-byte and two-byte subjects,
    // cold and hot.
    let program = r"
        const trim = /^\s+|\s+$/g, start = /^a|b/g, lines = /^\w|z/gm, behind = /(?<=a)b|^a/g, both = /^(\s+)|(\s+)$/g, space = /\s|^a/g, sticky = /\s|^a/gy, blank = /^\s*|\s*$/g;
        const run = () => {
          const out = [];
          out.push('[' + ' qg'.replace(trim, '') + '|' + ' qg '.replace(trim, '') + '|' + '  '.replace(trim, '') + '|' + 'qg'.replace(trim, '') + ']');
          out.push('aab'.replace(start, '-') + ' ' + 'x\ny'.replace(lines, '-').replace('\n', '/') + ' ' + 'ab ab'.replace(behind, '-') + ' ' + 'a b'.replace(space, '-') + 'ab c'.replace(sticky, '-') + 'Cuk'.replace(blank, '') + 'Cu '.replace(blank, '.'));
          out.push('  x  '.replace(both, '') + '<' + RegExp.$2 + '>' + RegExp.lastMatch.length + trim.lastIndex);
          out.push(escape(' 一 '.replace(trim, '')) + escape('　x'.replace(trim, '')));
          return out.join(' ');
        };
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "[qg|qg||qg] -a- -/- -- a- --b-b cCuk.Cu.. x<  >20 %u4E00x";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_global_replace_of_a_short_subject_answers_as_its_searches_do() {
    // A short subject is scanned for where a match can first begin before the replace sets its
    // search up, and not searched where nowhere can. Against the same replace made of `exec`, over
    // every short subject of a few units, anchored, behind a lookbehind, longer than one unit, after
    // an alternative with `^`, matching nothing, sticky, astral, and either side of the length past
    // which nothing is scanned first.
    let program = r"
        const by_exec = (subject, re) => {
          const copy = new RegExp(re.source, re.flags);
          let out = '', from = 0, m;
          copy.lastIndex = 0;
          while ((m = copy.exec(subject))) {
            out += subject.slice(from, m.index) + 'X';
            from = m.index + m[0].length;
            if (m[0].length === 0) copy.lastIndex = m.index + (copy.unicode && subject.codePointAt(m.index) > 0xffff ? 2 : 1);
            if (!copy.global) break;
          }
          return out + subject.slice(from);
        };
        const patterns = [/%2s/gi, /[ \t]+$/g, /b+c/g, /^ab/g, /(?<=a)b/g, /\bc\w/g, /c[ab]{2}/g,
          /(?:^|;)ab/g, /a*/g, /a/gy, /[ab]c/gy, /\b/g, /(?=b)/g, /a?/g, /(?:)/g, /a*$/g, /$/g,
          /\u{1F0A1}+/gu,
          /(b)(c)/g, /é/g];
        const units = ['a', 'b', 'c', ' ', ';', '%', '2', 'S', 'é', '\u{1F0A1}'];
        const subjects = [''];
        for (let length = 1; length <= 4; length++)
          for (let n = 0; n < units.length ** length; n++) {
            let text = '';
            for (let k = 0, m = n; k < length; k++, m = Math.floor(m / units.length)) text += units[m % units.length];
            subjects.push(text);
          }
        for (const length of [62, 63, 64, 65, 66]) {
          subjects.push('-'.repeat(length - 3) + 'cab', '-'.repeat(length - 2) + '%2', 'ab' + '-'.repeat(length - 2));
        }
        let differ = 0, seen = 0;
        for (const re of patterns) for (const subject of subjects) {
          seen++;
          if (subject.replace(re, 'X') !== by_exec(subject, re)) differ++;
        }
        seen + ' ' + differ";
    let mut native = Engine::new();
    let answer = native.eval_to_string(program).expect("it runs");
    assert!(answer.ends_with(" 0'"), "{answer}");
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        regexp_native: false,
        ..rockjumper::host::Config::default()
    });
    assert_eq!(
        interpreted.eval_to_string(program).expect("it runs"),
        answer
    );
}

#[test]
fn an_optional_body_that_must_consume_is_tried_before_going_on_without_it() {
    // A body taken once or not at all, tried first and given up for its other ways and then for
    // none, beside an optional body that can match nothing, a lazy one, one inside a loop and a
    // lookbehind, and bodies taken exactly once and up to twice, cold and hot.
    let program = r"
        const show = (m) => m === null ? 'null' : m.map(x => x === undefined ? '-' : x).join(',');
        const run = () => [
          show(/(a*)?b/.exec('b')),
          show(/(ab|a)?b/.exec('ab')),
          show(/(a)?a/.exec('a')),
          show(/x(?:(y)|z)?$/.exec('xz')),
          show(/(a|b)?\1c/.exec('aac')),
          show(/(a)??a/.exec('aa')),
          show(/(?:(x)?y)+/.exec('xyy')),
          show(/(?<=(a)?b)c/.exec('bc')),
          show(/(?<=(a)?b)c/.exec('abc')),
          show(/(ax){1}a/.exec('axbab')),
          show(/(?:xy)?z/.exec('z')),
          show(/(?:(a)b){0,2}c/.exec('ababc')),
        ].join(' ');
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "b,- ab,a a,- xz,- aac,a a,- xyy,- c,- c,a null z ababc,a";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_group_taken_at_most_once_finds_its_captures_unset() {
    // Groups inside a body taken at most once, under a loop that takes it again, given back by a
    // turn that fails, and beside a body taken twice whose second turn hides the first's, cold and
    // hot.
    let program = r"
        const show = (m) => m === null ? 'null' : m.map(x => x === undefined ? '-' : x).join(',');
        const run = () => [
          show(/(?:((a)|b)?;)*/.exec('a;b;')),
          show(/(?:(a)b)?a/.exec('a')),
          show(/((a)|(b))?c/.exec('bc')),
          show(/(?:(a)|b){2}/.exec('ab')),
          show(/(?:(a)|b){1,2}/.exec('ab')),
          show(/(?:(a)|b){1}c/.exec('bc')),
          show(/(?:x((a)|b)??y)+/.exec('xayxyxby')),
          show(/(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?/.exec('uggc://jjj.snprobbx.pbz:80/ybtva.cuc?k=1#gbc')),
          show(/(((\w+):\/\/)([^\/:]*)(:(\d+))?)?([^#?]*)(\?([^#]*))?(#(.*))?/.exec('uggc:/jjj')),
          show(/(?:(a)|(b)\1)?c/.exec('bc')),
        ].join(' ');
        let last;
        for (let k = 0; k < 3000; k++) last = run();
        run() + ' | ' + last";
    let mut engine = Engine::new();
    let half = "a;b;,b,- a,- bc,b,-,b ab,- ab,- bc,- xayxyxby,b,- \
        uggc://jjj.snprobbx.pbz:80/ybtva.cuc?k=1#gbc,uggc://jjj.snprobbx.pbz:80,uggc://,uggc,\
        jjj.snprobbx.pbz,:80,80,/ybtva.cuc,?k=1,k=1,#gbc,gbc uggc:/jjj,-,-,-,-,-,-,uggc:/jjj,-,-,-,- \
        bc,-,b";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        format!("'{half} | {half}'")
    );
}

#[test]
fn a_repeated_group_that_is_the_whole_body_captures_its_last_turn() {
    // Such a group's turn writes its start as it begins, its end where the turn before left it, so
    // the turn needs no clear. Each case run hot and cold, by machine code and by the engine's own
    // instructions, and against the same body in a group of its own, which keeps the clear, over
    // every short subject.
    let program = r"
        const show = (m) => m ? m.index + '|' + Array.from(m, (part) => part === undefined ? '-' : part).join('|') : 'null';
        const cases = [
          [/([a-zA-Z]|\s)+/, 'Fubpxjnir Synfu 9.0  e115'], [/(a|b)+b/, 'aab'], [/(a?)+b/, 'aab'],
          [/(ab|a)+c/, 'abaac'], [/(?:(\d)|\s)+/, '1 2 '], [/(?<=(a|b)+)c/, 'abc'], [/(x|y)+?z/, 'xyz'],
          [/(\1a|b)+/, 'bba'], [/(a\1)+/, 'aaa'], [/((a)|b)+/, 'ab'],
        ];
        const out = [];
        for (const [re, subject] of cases) {
          let last;
          for (let k = 0; k < 300; k++) last = show(re.exec(subject));
          out.push(last);
        }
        const bodies = ['a|b', 'a?', 'ab|a', '\\1a|b', 'a\\1', 'a|\\1b', '(?=a)a|b', 'b*', '[ab]'];
        const subjects = [''];
        for (let length = 1; length <= 5; length++)
          for (let n = 0; n < 3 ** length; n++) {
            let text = '';
            for (let k = 0, m = n; k < length; k++, m = Math.floor(m / 3)) text += 'abc'[m % 3];
            subjects.push(text);
          }
        let differ = 0;
        for (const body of bodies) for (const [head, tail] of [['', ''], ['', 'c'], ['', '$'], ['', 'b'], ['(?<=', ')c'], ['', '?c']]) {
          const own = new RegExp(head + '(' + body + ')+' + tail), held = new RegExp(head + '(?:(' + body + '))+' + tail);
          for (const subject of subjects) for (let k = 0; k < 3; k++) if (show(own.exec(subject)) !== show(held.exec(subject))) differ++;
        }
        out.push(differ);
        out.join(';')";
    let expected = "'0|Fubpxjnir Synfu | ;0|aab|a;0|aab|a;0|abaac|a;0|1 2 |-;2|c|a;0|xyz|y;0|bba|a;0|aaa|a;0|ab|b|-;0'";
    let mut native = Engine::new();
    assert_eq!(native.eval_to_string(program).expect("it runs"), expected);
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        regexp_native: false,
        ..rockjumper::host::Config::default()
    });
    assert_eq!(
        interpreted.eval_to_string(program).expect("it runs"),
        expected
    );
}

#[test]
fn a_scan_past_a_vector_of_units_none_can_begin_finds_what_the_interpreter_finds() {
    // The machine code's own scan passes a vector's stretch at a time where no unit in it can begin
    // a match. A unit that can, at every place of subjects shorter and longer than a vector, one
    // and two bytes a unit, beginning a match or an attempt that fails, answers as the engine's own
    // instructions do.
    let program = r"
        const patterns = ['[zq]', 'zebra|quagga', '(?:zebra|quagga)\\d', '[a-c]x', '[a-cx-z]y', 'q', '[zé]u', 'z\\b'];
        const pieces = ['zebra7', 'zeb', 'q', 'bx', 'b', 'xy', 'éu', 'z'];
        const out = [];
        for (const pattern of patterns) for (const flags of ['', 'g']) {
          const re = new RegExp(pattern, flags);
          for (const filler of ['--', '-一']) for (const length of [0, 1, 7, 15, 16, 17, 31, 40, 64, 100]) {
            const blank = filler.repeat(length).slice(0, length);
            for (const piece of pieces) for (let at = -1; at < length; at++) {
              const subject = at < 0 ? blank : blank.slice(0, at) + piece + blank.slice(at);
              re.lastIndex = 0;
              const found = [];
              for (let m; (m = re.exec(subject)) && found.length < 20;) {
                found.push(m.index);
                if (!re.global) break;
              }
              out.push(found.join(','));
            }
          }
        }
        out.join(';')";
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        regexp_native: false,
        ..rockjumper::host::Config::default()
    });
    let expected = interpreted.eval_to_string(program).expect("it runs");
    assert!(expected.len() > 40000, "{}", expected.len());
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        assert_eq!(engine.eval_to_string(program).expect("it runs"), expected);
    }
}

#[test]
fn a_buffers_maximum_past_what_it_may_hold_is_refused_after_new_targets_prototype() {
    // `ToIndex` refuses only past `2^53 - 1`. A maximum no block could be made for is refused once
    // the object is made, after `new.target`'s `prototype` getter has run.
    shows(
        "const r = [];
         const t = (f) => { try { r.push(f()); } catch (e) { r.push(e.name); } };
         const late = function () {}.bind();
         Object.defineProperty(late, 'prototype', { get() { throw new SyntaxError(); } });
         for (const S of [ArrayBuffer, SharedArrayBuffer]) {
           t(() => Reflect.construct(S, [0, { maxByteLength: 2 ** 40 }], late));
           t(() => Reflect.construct(S, [0, { maxByteLength: 2 ** 53 }], late));
           t(() => new S(0, { maxByteLength: 2 ** 40 }));
           t(() => new S(0, { maxByteLength: 2 ** 20 }).maxByteLength);
         }
         r.join()",
        "'SyntaxError,RangeError,RangeError,1048576,SyntaxError,RangeError,RangeError,1048576'",
    );
}

#[test]
fn a_date_difference_compares_the_start_s_own_day_and_weeks_rounded_to_stay_weeks() {
    // `ISODateSurpasses` compares the start's day as it is, February 31st past February 28th, so
    // January 31st to February 28th is 28 days. Weeks rounded to are not bubbled into months, and
    // a duration shown to the nanosecond is shown as it is, not balanced.
    shows(
        "const P = Temporal.PlainDate, D = Temporal.Duration;
         [P.from('2019-01-31').until('2019-02-28', { largestUnit: 'month' }),
          P.from('2024-12-31').until('2025-02-28', { largestUnit: 'month' }),
          P.from('2020-02-29').until('2021-02-28', { largestUnit: 'year' }),
          P.from('2019-02-28').since('2019-01-31', { largestUnit: 'month' }),
          P.from('2024-01-01').until('2024-02-27', { largestUnit: 'month', smallestUnit: 'week', roundingIncrement: 5, roundingMode: 'halfExpand' }),
          D.from('-P100Y7MT365S').toString({ fractionalSecondDigits: 9 }),
          D.from('P1DT48H').toString({ smallestUnit: 'nanosecond' }),
          D.from('PT1H59M59.9S').toString({ fractionalSecondDigits: 0, roundingMode: 'expand' }),
          D.from('P1MT10H').round({ smallestUnit: 'months', roundingMode: 'expand', relativeTo: '2020-01-31' }),
          D.from('P1MT10H').total({ unit: 'months', relativeTo: '2020-01-31' })].map(String).join(' ')",
        "'P28D P1M28D P11M30D P28D P1M5W -P100Y7MT365.000000000S P1DT48H0.000000000S PT2H0S P2M 1.0134408602150538'",
    );
}

#[test]
fn a_proxys_descriptor_is_completed_before_it_is_checked_against_the_target() {
    // `enumerable` left out of the trap's answer is `false`, which the target's non-configurable,
    // enumerable property cannot be reported as. A writable left out of a frozen one is `false`
    // too, which it is.
    shows(
        "const target = Object.freeze({ a: 1 });
         const ask = (answer) => {
           try { return JSON.stringify(Reflect.getOwnPropertyDescriptor(new Proxy(target, { getOwnPropertyDescriptor: () => answer }), 'a')); }
           catch (e) { return e.name; }
         };
         [ask({ value: 1, writable: false, configurable: false }),
          ask({ value: 1, enumerable: true, configurable: false }),
          ask({ get() { return 1; }, enumerable: true, configurable: false })].join(' ')",
        "'TypeError {\"value\":1,\"writable\":false,\"enumerable\":true,\"configurable\":false} TypeError'",
    );
}

#[test]
fn a_frozen_or_sealed_string_object_lists_its_length_once() {
    // Freezing restates `length` and the characters, which are the string's, and makes nothing.
    shows(
        "const frozen = Object.freeze(new String('ab'));
         const sealed = Object.seal(new String('c'));
         [Reflect.ownKeys(frozen).join(), Object.getOwnPropertyNames(sealed).join(),
          frozen[0] + frozen.length, Object.isFrozen(frozen), Object.isSealed(sealed),
          JSON.stringify(Object.getOwnPropertyDescriptor(frozen, 'length'))].join(' ')",
        "'0,1,length 0,length a2 true true {\"value\":2,\"writable\":false,\"enumerable\":false,\"configurable\":false}'",
    );
    // What it cannot restate it still refuses, and its other keys keep their order.
    shows(
        "const s = new String('ab');
         const refused = [{ value: 3 }, { writable: true }, { configurable: true }, { enumerable: true }]
           .map((d) => Reflect.defineProperty(s, 'length', d)).join();
         const index = [{ value: 'z' }, { writable: true }, { enumerable: false }].map((d) => Reflect.defineProperty(s, 0, d)).join();
         let threw = 'no';
         try { Object.defineProperty(s, 'length', { value: 1 }); } catch (e) { threw = e.name; }
         s.x = 1; s[5] = 1; Object.freeze(s);
         [refused, index, threw, Reflect.ownKeys(s).join(), s.length, s[0]].join(' ')",
        "'false,false,false,false false,false,false TypeError 0,1,5,length,x 2 a'",
    );
}

#[test]
fn a_duration_string_takes_only_an_ascii_sign() {
    // `ASCIISign`, as every other Temporal string, so `U+2212 MINUS SIGN` is no minus.
    shows(
        "['\\u2212P1Y', '-P1Y', '+P1Y', 'P1Y'].map((text) => {
           try { return Temporal.Duration.from(text).toString(); } catch (e) { return e.name; }
         }).join()",
        "'RangeError,-P1Y,P1Y,P1Y'",
    );
}

#[test]
fn an_object_of_its_own_layout_takes_new_names_in_time_linear_in_their_count() {
    // The global object's layout is its own, and the table handed out for it was copied whole
    // every 64 names, so half a million globals took more than a second, two million sixteen.
    let program = "for (let i = 0; i < 500000; i++) globalThis['name_' + i] = i;
        globalThis.name_499999 + Object.keys(globalThis).length % 1";
    let mut engine = Engine::new();
    let started = thread_time();
    let answer = engine.eval_to_string(program).expect("it runs");
    let took = thread_time().saturating_sub(started);
    assert_eq!(answer, "499999");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 600 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_class_with_many_private_names_compiles_in_time_linear_in_their_count() {
    // Each name was looked for among those before it, so a hundred thousand took more than a second
    // and a page could hold the engine for minutes with one class. The least of three runs, since a
    // loaded machine, or a virtual one's host, stretches one in bursts.
    let program =
        "const names = Array.from({ length: 100000 }, (_, i) => '#f' + i + ' = ' + i + ';');
        const C = (0, eval)('(class { ' + names.join(' ') + ' last() { return this.#f99999; } })');
        new C().last()";
    let took = (0..3)
        .map(|_| {
            let mut engine = Engine::new();
            let started = thread_time();
            let answer = engine.eval_to_string(program).expect("it runs");
            let took = thread_time().saturating_sub(started);
            assert_eq!(answer, "99999");
            took
        })
        .min()
        .expect("three runs");
    let most = std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 500 });
    assert!(took < most, "{took:?}");
}

#[test]
fn a_chain_of_classes_or_literals_each_on_the_last_builds_in_time_linear_in_its_depth() {
    // A class's constructor and a literal under construction are new objects no chain can hold, so
    // giving one its prototype looks for no cycle. The chains still read as built, and `new` passes
    // over the made constructors that only construct their parents.
    let program = "let C = class {};
        for (let i = 0; i < 20000; i++) C = class extends C { level() { return i; } };
        let o = { level: -1 };
        for (let i = 0; i < 20000; i++) o = { __proto__: o, [i % 2 ? 'odd' : 'even']: i };
        let depth = 0;
        for (let at = C; at !== Function.prototype; at = Object.getPrototypeOf(at)) depth++;
        [depth, new C().level(), o.odd, o.even, Object.getPrototypeOf(o).odd].join()";
    // Compiled as the engine compiles, compiled at once, and never compiled.
    for run in 0..3 {
        let mut engine = if run == 2 {
            Engine::with_config(rockjumper::host::Config {
                jit: false,
                ..rockjumper::host::Config::default()
            })
        } else {
            Engine::new()
        };
        if run == 1 {
            engine.stress_jit(1);
        }
        let started = thread_time();
        let built = engine.eval_to_string(program).expect("it runs");
        let took = thread_time().saturating_sub(started);
        assert_eq!(built, "'20001,19999,19999,19998,19997'");
        let most =
            std::time::Duration::from_millis(if cfg!(debug_assertions) { 8000 } else { 400 });
        assert!(took < most, "{took:?}");
    }
}

#[test]
fn a_chain_of_classes_with_fields_past_the_stack_throws_rather_than_ending_the_thread() {
    // A made constructor with fields constructs its parent from a native frame of its own, so a
    // chain deep enough reaches the end of the machine stack.
    let answer = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            run("let C = class {};
                 for (let i = 0; i < 20000; i++) C = class extends C { x = i; };
                 try { new C().x } catch (e) { e instanceof RangeError ? 'too deep' : String(e) }")
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    assert_eq!(answer, "'too deep'");
}

#[test]
fn a_collection_in_every_callback_position_frees_nothing_still_held() {
    // Every conversion, getter, iterator, trap, comparator, reviver and species a built-in calls
    // collects and fills the freed room again, interpreted and compiled, and each answer is the
    // one node gives.
    let scripts = [
        (
            include_str!("data/gc-in-callbacks.js"),
            include_str!("data/gc-in-callbacks.expected"),
        ),
        (
            include_str!("data/gc-in-callbacks-held.js"),
            include_str!("data/gc-in-callbacks-held.expected"),
        ),
        (
            include_str!("data/gc-in-callbacks-fresh.js"),
            include_str!("data/gc-in-callbacks-fresh.expected"),
        ),
    ];
    for (script, expected) in scripts {
        for compiled in [false, true] {
            let mut engine = Engine::new();
            if compiled {
                engine.stress_jit(1);
            } else {
                engine.set_compiling(false);
            }
            engine.define_host_function("gc", 0, |engine, _, _| {
                engine.collect_major();
                Ok(rockjumper::Value::UNDEFINED)
            });
            engine
                .eval("var printed = ''; var print = (text) => { printed = text; };")
                .expect("the printer");
            engine.eval(script).expect("the script runs");
            engine.run_jobs();
            let printed = engine.eval("printed").expect("the answers");
            let printed = rockjumper::Api::to_rust_string(&mut engine, printed).expect("a string");
            assert_eq!(printed, expected.trim_end(), "compiled {compiled}");
        }
    }
}

#[test]
fn a_renamed_native_shows_the_name_it_was_made_with_after_collections() {
    // A built-in's source text names its `[[InitialName]]`, not what its `name` property became.
    // Once `name` is redefined that string is the state's alone and must survive collections, and
    // two thousand of them keep a stale stack word from hiding a loss.
    let mut engine = Engine::new();
    engine.define_host_function("native", 1, |engine, _, args| {
        let index = args
            .first()
            .and_then(|value| value.to_number())
            .unwrap_or(0.0);
        let made = engine.make_host_function(&format!("fresh{index}"), 0, |_, _, _| {
            Ok(rockjumper::Value::UNDEFINED)
        });
        Ok(rockjumper::Value::from_object(made))
    });
    engine.define_host_function("minor", 0, |engine, _, _| {
        engine.collect();
        Ok(rockjumper::Value::UNDEFINED)
    });
    engine.define_host_function("major", 0, |engine, _, _| {
        engine.collect_major();
        Ok(rockjumper::Value::UNDEFINED)
    });
    let out = engine
        .eval_to_string(
            "const made = [];
             for (let i = 0; i < 2000; i++) {
               const f = native(i);
               Object.defineProperty(f, 'name', { value: 'a b' });
               made.push(f);
             }
             const churn = () => {
               const kept = [];
               for (let i = 0; i < 4000; i++) kept.push('fresh' + String.fromCharCode(97 + i % 26, 97 + (i / 26 | 0) % 26));
               return kept.length;
             };
             for (let i = 0; i < 4; i++) { minor(); churn(); }
             major(); churn();
             const kept = made.filter((f, i) => String(f) === 'function fresh' + i + '() { [native code] }').length;
             Object.defineProperty(Math.max, 'name', { value: 'x y' });
             delete Math.min.name;
             const size = Object.getOwnPropertyDescriptor(Map.prototype, 'size').get;
             Object.defineProperty(size, 'name', { value: 'zz' });
             [kept, made[7].name].concat([Math.max, Math.min, size].map(String)).join('|')",
        )
        .expect("shown");
    assert_eq!(
        out,
        "'2000|a b|function max() { [native code] }|function min() { [native code] }|\
         function get size() { [native code] }'"
    );
}

#[test]
fn a_proxy_revoked_by_its_own_trap_keeps_its_target_for_the_checks_after_it() {
    // A revoked proxy no longer holds its target, which the checks after the trap still read. A
    // target that is a proxy runs traps of its own between those reads, and they collect.
    let mut engine = Engine::new();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(rockjumper::Value::UNDEFINED)
    });
    let program = "let revoke = null;
        const churn = () => { for (let i = 0; i < 500; i++) ({ i }); gc(); };
        const inner = {
          getOwnPropertyDescriptor(t, k) { churn(); return Reflect.getOwnPropertyDescriptor(t, k); },
          isExtensible(t) { churn(); return Reflect.isExtensible(t); },
          getPrototypeOf(t) { churn(); return Reflect.getPrototypeOf(t); },
        };
        const outer = {
          deleteProperty() { revoke(); return true; },
          has() { revoke(); return false; },
          defineProperty() { revoke(); return true; },
          ownKeys() { revoke(); return ['y']; },
          getPrototypeOf() { revoke(); return Object.prototype; },
        };
        const made = sealed => {
          const target = sealed ? Object.preventExtensions({}) : { y: 1 };
          const pair = Proxy.revocable(new Proxy(target, inner), outer);
          revoke = pair.revoke;
          return pair.proxy;
        };
        const field = { value: 2, writable: true, enumerable: true, configurable: true };
        [
          Reflect.deleteProperty(made(false), 'y'),
          Reflect.has(made(false), 'y'),
          Reflect.defineProperty(made(false), 'y', field),
          Reflect.ownKeys(made(false)).join(),
          Reflect.getPrototypeOf(made(true)) === Object.prototype,
        ].join()";
    assert_eq!(
        engine.eval_to_string(program).expect("it runs"),
        "'true,false,true,y,true'"
    );
}

#[test]
fn an_own_keys_answer_is_refused_at_its_first_element_that_is_no_key() {
    // As it is read, before any after it, so a getter later in it never runs, and an answer that
    // claims a length it never had is refused at once.
    shows(
        "const read = [];
         const answer = { length: 3 };
         for (const at of [0, 1, 2]) {
           Object.defineProperty(answer, at, { get() { read.push(at); return at === 0 ? 1 : 'k'; } });
         }
         let thrown = '';
         try { Reflect.ownKeys(new Proxy({}, { ownKeys: () => answer })); } catch (e) { thrown = e.name; }
         try { Reflect.ownKeys(new Proxy({}, { ownKeys: () => ({ length: 2 ** 24 }) })); } catch (e) { thrown += ' ' + e.name; }
         `${thrown} ${read}`",
        "'TypeError TypeError 0'",
    );
}

#[test]
fn what_find_answers_outlives_the_close_of_its_iterator() {
    // The answer came from a getter, and nothing else holds it while the iterator's `return` runs,
    // which collects.
    let mut engine = Engine::new();
    engine.define_host_function("gc", 0, |engine, _, _| {
        engine.collect_major();
        Ok(rockjumper::Value::UNDEFINED)
    });
    let program = "let ok = 0;
        for (let round = 0; round < 20; round++) {
          const it = {
            __proto__: Iterator.prototype,
            next() { return { done: false, get value() { return { fresh: round }; } }; },
            return() { for (let i = 0; i < 500; i++) ({ i }); gc(); return {}; },
          };
          const found = it.find(() => true);
          for (let i = 0; i < 200; i++) ({ other: i });
          if (found.fresh === round) ok++;
        }
        ok";
    assert_eq!(engine.eval_to_string(program).expect("it runs"), "20");
}

#[test]
fn drop_reads_no_value_of_what_it_skips() {
    // Each result counts the reads of its `value`, and only the three past the dropped two count.
    let program = "let reads = 0, i = 0;
        const it = {
          __proto__: Iterator.prototype,
          next() { const n = i++; return { done: n >= 5, get value() { reads++; return n; } }; },
        };
        const kept = it.drop(2).toArray();
        const past = { __proto__: Iterator.prototype, next() { return { done: true, get value() { throw 1; } }; } };
        kept.join() + ' ' + reads + ' ' + past.drop(3).toArray().length";
    assert_eq!(run(program), "'2,3,4 3 0'");
}

#[test]
fn a_pass_over_every_match_goes_on_where_the_engine_looked_in_between() {
    // An engine a host can interrupt looks every few thousand steps, which ends a run of the
    // machine code there, at times past the end of a match the run wrote.
    let mut engine = Engine::new();
    let _interrupt = engine.interrupt();
    shows_in(
        &mut engine,
        "const lines = Array.from({ length: 200 }, (_, i) => 'line number ' + i).join('\\n');
         const csv = Array.from({ length: 300 }, (_, i) => 'field' + i).join(',');
         let counted = 0;
         for (let round = 0; round < 400; round++)
           counted += lines.match(/.+/g).length + csv.match(/[^,]+/g).length + lines.split(/[^\\n]+/).length;
         counted",
        "280400",
    );
}

#[test]
fn a_collection_walks_as_its_model_does_whatever_was_deleted_before() {
    // Every walk begins at the first entry that may be live, a delete of the first moving it on,
    // in the interpreter and in compiled code. Against a model of the specification's list of
    // entries, holes kept, for maps and sets, iterators begun before and after deletes, partly
    // walked, a clear among them.
    const MODEL: &str = r"
        let seed = 11;
        const next = () => (seed = (seed * 1103515245 + 12345) % 2147483648) >> 8;
        let asked = 0, wrong = 0;
        for (let round = 0; round < 300; round++) {
          const set = round % 2 === 1;
          const real = set ? new Set() : new Map();
          const list = [];
          const walks = [];
          const live = (key) => list.find((entry) => !entry.gone && entry.key === key);
          const step = (walk) => {
            while (!walk.done && walk.at < list.length && list[walk.at].gone) walk.at++;
            // A walk that ended stays ended, whatever is added after.
            const entry = walk.done ? undefined : list[walk.at++];
            if (!entry) walk.done = true;
            const got = walk.real.next();
            asked++;
            const want = entry ? (set ? entry.key : entry.key + '=' + entry.value) : 'done';
            const seen = got.done ? 'done' : (set ? got.value : got.value[0] + '=' + got.value[1]);
            if (want !== seen) wrong++;
          };
          for (let op = 0; op < 120; op++) {
            const key = next() % 12, pick = next() % 100;
            if (pick < 40) {
              const held = live(key);
              if (held) held.value = op; else list.push({ key, value: op, gone: false });
              set ? real.add(key) : real.set(key, op);
            } else if (pick < 75) {
              const held = live(key);
              if (held) held.gone = true;
              real.delete(key);
            } else if (pick < 77) {
              for (const entry of list) entry.gone = true;
              real.clear();
            } else if (pick < 85) {
              walks.push({ real: set ? real.values() : real.entries(), at: 0 });
            } else if (walks.length) {
              step(walks[next() % walks.length]);
            }
          }
          for (const walk of walks) for (let i = 0; i < 14; i++) step(walk);
        }
        return asked + ' ' + wrong;";
    let model = format!("(() => {{ {MODEL} }})()");
    shows(&model, "'44095 0'");
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    shows_in(&mut interpreted, &model, "'44095 0'");
}

#[test]
fn a_cache_that_drops_its_oldest_entry_takes_time_linear_in_its_turns() {
    // A delete of the first entry left a hole every walk stepped over from the start, so a map kept
    // as a cache of a hundred thousand by its first key took seconds, in the interpreter and in
    // compiled code alike.
    let lru = "const m = new Map(); for (let i = 0; i < 100000; i++) m.set(i, i);
               let k = 100000;
               for (let i = 0; i < 200000; i++) { m.delete(m.keys().next().value); m.set(k++, i); }
               const s = new Set([1, 2, 3]); for (let i = 0; i < 100000; i++) s.add(i + 10);
               for (let i = 0; i < 200000; i++) { s.delete(s.values().next().value); s.add(k++); }
               // The first key by a loop that stops at it, the walk compiled code steps itself.
               for (let i = 0; i < 200000; i++) { let first; for (const key of m.keys()) { first = key; break; } m.delete(first); m.set(k++, i); }
               m.size + ' ' + m.keys().next().value + ' ' + s.size";
    for compile in [true, false] {
        let mut engine = Engine::with_config(rockjumper::host::Config {
            jit: compile && rockjumper::host::Config::default().jit,
            ..rockjumper::host::Config::default()
        });
        let started = thread_time();
        let answer = engine.eval_to_string(lru).expect("it runs");
        let took = thread_time().saturating_sub(started);
        assert_eq!(answer, "'100000 600000 100003'");
        let most = std::time::Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 3 });
        assert!(took < most, "{took:?}");
    }
}

#[test]
fn legacy_caller_never_names_a_non_caller_across_compiled_frames() {
    let mut engine = Engine::new();
    engine.stress_jit(1);
    let answer = engine
        .eval_to_string(
            "var seen = 'unset';
             function fun(){ (new Function(\"function ff(){ seen = ff.caller; } function f(){ ff(); } f();\"))(); }
             fun();
             seen === null ? 'null' : (seen === fun ? 'WRONG:fun' : (typeof seen === 'function' && /ff\\s*\\(\\)/.test('' + seen) ? 'caller-f' : 'other:' + seen))",
        )
        .expect("the program completes");
    assert!(
        matches!(answer.trim_matches('\''), "null" | "caller-f"),
        "{answer}"
    );
}

#[test]
fn a_typed_array_is_searched_as_its_elements_would_be() {
    let source = r"
const out = [];
const u8 = new Uint8Array([5, 0, 7, 255, 7, 9]);
out.push(u8.indexOf(7), u8.indexOf(7, 3), u8.indexOf(7, -1), u8.indexOf(7, -2), u8.indexOf(256), u8.indexOf(-1), u8.indexOf(7.5), u8.indexOf('7'), u8.indexOf(undefined), u8.indexOf(-0));
out.push(u8.includes(255), u8.includes(255, 4), u8.includes(NaN), u8.includes('5'), u8.includes(0, -5), u8.includes(-0));
const i16 = new Int16Array([-3, 300, -300, 0]);
out.push(i16.indexOf(-300), i16.indexOf(65236), i16.includes(300), i16.includes(-0));
const f64 = new Float64Array([1.5, NaN, -0, Infinity, 1e300]);
out.push(f64.indexOf(NaN), f64.includes(NaN), f64.indexOf(0), f64.indexOf(-0), f64.includes(0), f64.indexOf(Infinity), f64.includes(1e300, 4), f64.includes(NaN, 2));
const f32 = new Float32Array([0.5, 0.1, 16777217]);
out.push(f32.indexOf(0.1), f32.indexOf(Math.fround(0.1)), f32.includes(16777216), f32.includes(16777217));
const clamped = new Uint8ClampedArray([300, -5, 1.5]);
out.push(clamped.indexOf(255), clamped.indexOf(0), clamped.includes(2), clamped.includes(1.5));
const part = new Uint8Array(u8.buffer, 2, 3);
out.push(part.indexOf(7), part.indexOf(5), part.includes(9), part.indexOf(7, 1));
const big = new BigInt64Array([1n, -2n, 3n]);
out.push(big.indexOf(-2n), big.indexOf(3), big.includes(3n), big.includes(-2));
const empty = new Uint8Array(0);
out.push(empty.indexOf(0), empty.includes(0), u8.indexOf(5, 6), u8.includes(5, Infinity), u8.indexOf(5, -Infinity));
// A length that shrinks while the search's start is being converted.
const buffer = new ArrayBuffer(8, { maxByteLength: 16 });
const tracking = new Uint8Array(buffer);
tracking.set([1, 2, 3, 4, 5, 6, 7, 8]);
out.push(tracking.indexOf(7, { valueOf() { buffer.resize(4); return 0; } }), tracking.indexOf(3, 0), tracking.includes(undefined, { valueOf() { buffer.resize(2); return 0; } }), tracking.includes(2));
out.join()
";
    shows(
        source,
        "'2,4,-1,4,-1,-1,-1,-1,-1,1,true,false,false,false,true,true,2,-1,true,true,-1,true,2,2,true,3,true,false,-1,1,true,false,0,1,true,false,0,-1,\
         false,2,1,-1,true,false,-1,false,-1,false,0,-1,2,true,true'",
    );
}

#[test]
fn a_case_change_in_compiled_code_is_the_engine_s() {
    shows(
        r"
const flat = (s) => JSON.parse(JSON.stringify(s));
const words = ['abc', 'ABC', 'aBc', '', 'a', 'Z', 'z', 'A', 'x1_y2', 'X1_Y2', '@[`{', '\x7f~ !', 'sixteen-chars-ok', 'SIXTEEN-CHARS-OK', 'seventeen-chars-ok', 'Seventeen-chars-oK', 'abcdefghijklmnopqrstuvwxyz0123456789', 'abcdefghijklmnopqrstuvwxyZ0123456789', 'stra\xdfe', '\xc0b', '\xb5', '\xff', '\xe9t\xe9', '\xc9T\xc9', 'a\x80', 'İ', 'ΣαΣ', 'olá 世界', 'kı', '😀a', 'x' + flat('Yz'), flat('qrs').slice(1), ('left-' + flat('RIGHT')), String(1e21), String(255)];
function lower(s) { return s.toLowerCase(); }
function upper(s) { return s.toUpperCase(); }
const show = (s) => Array.from(s, (c) => c.charCodeAt(0).toString(16)).join('.');
let last = '';
for (let round = 0; round < 3000; round++) {
  const out = [];
  for (let i = 0; i < words.length; i++) out.push(show(lower(words[i])) + '/' + show(upper(words[i])));
  last = out.join(' ');
}
last
",
        "'61.62.63/41.42.43 61.62.63/41.42.43 61.62.63/41.42.43 / 61/41 7a/5a 7a/5a 61/41 78.31.5f.79.32/58.31.5f.59.32 78.31.5f.79.32/58.31.5f.59.32 40.5b.60.7b/40.5b.60.7b 7f.7e.20.21/7f.7e.20.21 73.69.78.74.65.65.6e.2d.63.68.61.72.73.2d.6f.6b/53.49.58.54.45.45.4e.2d.43.48.41.52.53.2d.4f.4b 73.69.78.74.65.65.6e.2d.63.68.61.72.73.2d.6f.6b/53.49.58.54.45.45.4e.2d.43.48.41.52.53.2d.4f.4b 73.65.76.65.6e.74.65.65.6e.2d.63.68.61.72.73.2d.6f.6b/53.45.56.45.4e.54.45.45.4e.2d.43.48.41.52.53.2d.4f.4b 73.65.76.65.6e.74.65.65.6e.2d.63.68.61.72.73.2d.6f.6b/53.45.56.45.4e.54.45.45.4e.2d.43.48.41.52.53.2d.4f.4b 61.62.63.64.65.66.67.68.69.6a.6b.6c.6d.6e.6f.70.71.72.73.74.75.76.77.78.79.7a.30.31.32.33.34.35.36.37.38.39/41.42.43.44.45.46.47.48.49.4a.4b.4c.4d.4e.4f.50.51.52.53.54.55.56.57.58.59.5a.30.31.32.33.34.35.36.37.38.39 61.62.63.64.65.66.67.68.69.6a.6b.6c.6d.6e.6f.70.71.72.73.74.75.76.77.78.79.7a.30.31.32.33.34.35.36.37.38.39/41.42.43.44.45.46.47.48.49.4a.4b.4c.4d.4e.4f.50.51.52.53.54.55.56.57.58.59.5a.30.31.32.33.34.35.36.37.38.39 73.74.72.61.df.65/53.54.52.41.53.53.45 e0.62/c0.42 b5/39c ff/178 e9.74.e9/c9.54.c9 e9.74.e9/c9.54.c9 61.80/41.80 69.307/130 3c3.3b1.3c2/3a3.391.3a3 6f.6c.e1.20.4e16.754c/4f.4c.c1.20.4e16.754c 6b.131/4b.49 d83d.61/d83d.41 78.79.7a/58.59.5a 72.73/52.53 6c.65.66.74.2d.72.69.67.68.74/4c.45.46.54.2d.52.49.47.48.54 31.65.2b.32.31/31.45.2b.32.31 32.35.35/32.35.35'",
    );
    shows(
        r"
function lower(s) { return s.toLowerCase(); }
function upper(s) { return s.toUpperCase(); }
let same = 0, total = 0;
const names = ['n', 'i', 'total', 'x9', 'a$', 'N', 'I', 'TOTAL', 'X9', 'A$'];
for (let round = 0; round < 20000; round++) {
  const s = names[round % names.length];
  if (lower(s) === s) same++;
  if (upper(s) === s) same += 100;
  total += lower(s).length + upper(s).charCodeAt(0);
}
same + '|' + total
",
        "'1010000|1596000'",
    );
    shows(
        r"
function lower(s) { return s.toLowerCase(); }
const out = [];
for (let round = 0; round < 20000; round++) lower('warm');
for (const value of [42, true, null, undefined, { toString() { return 'ObJ'; } }, ['A', 'b'], Symbol.iterator]) {
  try { out.push(String.prototype.toLowerCase.call(value)); } catch (e) { out.push(e.constructor.name); }
  try { out.push(lower(value)); } catch (e) { out.push(e.constructor.name); }
}
out.join('|')
",
        "'42|TypeError|true|TypeError|TypeError|TypeError|TypeError|TypeError|obj|TypeError|a,b|TypeError|TypeError|TypeError'",
    );
    shows(
        r"
function upper(s) { return s.toUpperCase(); }
let n = 0;
for (let round = 0; round < 30000; round++) {
  if (round === 20000) String.prototype.toUpperCase = function () { return 'mine'; };
  n += upper('ab').length + upper('AB').length;
}
n + '|' + upper('AB')
",
        "'160000|mine'",
    );
}

#[test]
fn a_set_or_its_iterator_made_an_array_is_what_stepping_it_makes() {
    shows(
        r"
const out = [];
const s = new Set([3, 'a', 1.5, null, undefined, NaN, -0]);
out.push([...s].map((v) => typeof v + ':' + String(v)).join(), Array.from(s).length, Array.from(s.values()).join(), Array.from(s.keys()).join(), [...s.values()].length, Object.is([...s][6], 0));
const m = new Map([['k1', 1], ['k2', 2], [3, 'three']]);
out.push(Array.from(m.keys()).join(), Array.from(m.values()).join(), [...m.keys()].join(), [...m.values()].join(), Array.from(m).map((p) => p.join('=')).join(), [...m.entries()].map((p) => p.join('=')).join(), Array.from(s.entries()).slice(0, 2).map((p) => p.join('=')).join());
out.push(Array.from(new Set()).length, [...new Set()].length, [...new Map().keys()].length, Array.from(new Map().values()).length);
const d = new Set([1, 2, 3, 4]); d.delete(2); d.add(2); d.delete(1);
out.push([...d].join(), Array.from(d).join());
const it = d.values(); it.next();
out.push(Array.from(it).join(), it.next().done, Array.from(it).length, [...it].length);
const g = new Set([1]), gi = g.values();
out.push([...gi].join()); g.add(2); out.push(gi.next().done, [...gi].length, [...g].join());
const big = new Set(); for (let i = 0; i < 100; i++) big.add(i);
const bi = big.values(); bi.next(); bi.next();
for (let i = 100; i < 300; i++) big.add(i);
for (let i = 0; i < 50; i++) big.delete(i);
out.push(Array.from(bi).length, [...big].length, Array.from(big)[0], bi.next().done);
const mi = m.values(); mi.next(); m.delete('k2'); m.set('k4', 4);
out.push([...mi].join(), Array.from(mi).length);
out.push(Array.from(s, (v, i) => typeof v + i).join());
const r1 = Array.from(d), r2 = Array.from(d); r1.push(9);
out.push(r2.length, Array.isArray(r1), r1 !== r2);
out.push(Math.max(...new Set([4, 9, 2])), [0, ...d, 5, ...m.keys()].join());
function C() { this.made = true; }
const c = Array.from.call(C, new Set([7, 8]));
out.push(c.made, c.length, c[1], c instanceof C);
out.push([...Object.freeze(new Set([1, 2]))].join(), Array.from(new Set('hello')).join(''));
out.join('|')
",
        "'number:3,string:a,number:1.5,object:null,undefined:undefined,number:NaN,number:0|7|3,a,1.5,,,NaN,0|3,a,1.5,,,NaN,0|7|true|k1,k2,3|1,2,three|k1,k2,3|1,2,three|k1=1,k2=2,3=three|k1=1,k2=2,3=three|3=3,a=a|0|0|0|0|3,4,2|3,4,2|4,2|true|0|0|1|true|0|1,2|250|250|50|true|three,4|0|number0,string1,number2,object3,undefined4,number5,number6|3|true|true|9|0,3,4,2,5,k1,3,k4|true|2|8|true|1,2|helo'",
    );
    shows(
        r"const s = new Set([1, 2]); s[Symbol.iterator] = function* () { yield 'own'; }; [[...s].join(), Array.from(s).join(), Array.from(s.values()).join()].join('|')",
        "'own|own|1,2'",
    );
    shows(
        r"class S extends Set { *[Symbol.iterator]() { yield 'sub'; } } const s = new S([1, 2]); [[...s].join(), Array.from(s).join(), [...s.values()].join()].join('|')",
        "'sub|sub|1,2'",
    );
    shows(
        r"class S extends Set {} const s = new S([1, 2]); [[...s].join(), Array.from(s).join()].join('|')",
        "'1,2|1,2'",
    );
    shows(
        r"const s = new Set([1]); const before = [...s].join(); Set.prototype[Symbol.iterator] = function* () { yield 'proto'; }; [before, [...s].join(), Array.from(s).join(), Array.from(s.values()).join()].join('|')",
        "'1|proto|proto|1'",
    );
    shows(
        r"const proto = Object.getPrototypeOf(new Set().values()), next = proto.next; let calls = 0; const s = new Set([1, 2]); const before = Array.from(s).join(); proto.next = function () { calls++; return next.call(this); }; [before, [...s].join(), Array.from(s).join(), Array.from(s.values()).join(), calls].join('|')",
        "'1,2|1,2|1,2|1,2|9'",
    );
    shows(
        r"const proto = Object.getPrototypeOf(new Map().keys()), next = proto.next; let calls = 0; const m = new Map([[1, 2], [3, 4]]); const before = Array.from(m.keys()).join(); proto.next = function () { calls++; return next.call(this); }; [before, [...m.keys()].join(), Array.from(m.values()).join(), [...new Set([5])].join(), calls].join('|')",
        "'1,3|1,3|2,4|5|6'",
    );
    shows(
        r"const s = new Set([1, 2, 3]), it = s.values(); it.next = function () { return { done: true }; }; [Array.from(it).length, [...it].length, [...s].length].join('|')",
        "'0|0|3'",
    );
    shows(
        r"const it = new Set([1, 2]).values(); it[Symbol.iterator] = function () { return [9][Symbol.iterator](); }; [Array.from(it).join(), [...it].join(), it.next().value].join('|')",
        "'9|9|1'",
    );
    shows(
        r"const ip = Object.getPrototypeOf(Object.getPrototypeOf(new Set().values())); const m = new Map([[1, 2]]); const before = Array.from(m.keys()).join(); ip[Symbol.iterator] = function () { return ['ip'][Symbol.iterator](); }; [before, Array.from(m.keys()).join(), [...m.values()].join(), [...new Set([5])].join(), Array.from(new Set([6]).values()).join()].join('|')",
        "'1|ip|ip|5|ip'",
    );
    shows(
        r"const mp = Object.getPrototypeOf(new Map().keys()); mp[Symbol.iterator] = function () { return ['mp'][Symbol.iterator](); }; [Array.from(new Map([[1, 2]]).keys()).join(), [...new Map([[1, 2]]).values()].join(), [...new Set([3]).values()].join()].join('|')",
        "'mp|mp|3'",
    );
    shows(
        r"const sp = Object.getPrototypeOf(new Set().values()); Object.setPrototypeOf(sp, { [Symbol.iterator]() { return ['x'][Symbol.iterator](); } }); [Array.from(new Set([1]).values()).join(), [...new Set([1]).keys()].join(), [...new Set([2])].join()].join('|')",
        "'x|x|2'",
    );
    shows(
        r"let asked = 0; const values = Set.prototype.values; Object.defineProperty(Set.prototype, Symbol.iterator, { get() { asked++; return values; }, configurable: true }); const s = new Set([1, 2]); [[...s].join(), Array.from(s).join(), asked].join('|')",
        "'1,2|1,2|2'",
    );
    shows(
        r"const p = new Proxy(new Set([1]), {}); let a; try { a = [...p].join(); } catch (e) { a = e.constructor.name; } let b; try { b = Array.from(p).join(); } catch (e) { b = e.constructor.name; } a + '|' + b",
        "'TypeError|TypeError'",
    );
    shows(
        r"const m = new Map([[1, 2]]); const a = Array.from(m.entries()), b = [...m], c = [...m.entries()]; [a[0] !== b[0], b[0] !== c[0], a[0].join(), Array.isArray(c[0])].join('|')",
        "'true|true|1,2|true'",
    );
    shows(
        r"let a; try { a = [...new WeakSet()].length; } catch (e) { a = e.constructor.name; } let b; try { b = Array.from(new WeakMap()).length; } catch (e) { b = e.constructor.name; } a + '|' + b",
        "'TypeError|0'",
    );
    shows(
        r"const s = new Set([1, 2]); Array.from(s, (v) => { if (v < 4) s.add(v + 2); return v; }).join()",
        "'1,2,3,4,5'",
    );
    shows(
        r"const s = new Set([1, 2]); delete Set.prototype[Symbol.iterator]; let a; try { a = [...s].join(); } catch (e) { a = e.constructor.name; } let b = Array.from(s).length; a + '|' + b + '|' + Array.from(s.values()).join()",
        "'TypeError|0|1,2'",
    );
    shows(
        r"const o = Object.create(Set.prototype); let a; try { a = [...o].join(); } catch (e) { a = e.constructor.name; } a",
        "'TypeError'",
    );
    shows(
        r"const s = new Set([1, 2]); Object.setPrototypeOf(s, { [Symbol.iterator]: function* () { yield 'moved'; } }); [...s].join() + '|' + Array.from(s).join()",
        "'moved|moved'",
    );
    shows(
        r"function f() { const s = new Set([1, 2, 3]); let n = 0; for (let i = 0; i < 20000; i++) { n += [...s].length + Array.from(s.values())[2]; if (i === 15000) Set.prototype[Symbol.iterator] = function* () { yield 7; yield 8; }; } return n; } f()",
        "115001",
    );
}

#[test]
fn a_match_answered_in_compiled_code_is_the_engine_s() {
    shows(
        r"
function f(re, s) { return re.exec(s); }
const re = /(a+)?(b)?(c*)(x)?-(\d\d+)/;
const long = 'abccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc-11';
const subjects = ['aab-12', 'b-345', 'ccc-67', 'xx aacx-890', '-00', 'no match', long, 'é-99 ', '-01'];
const shown = (m) => Array.from(m).map((v) => v === undefined ? 'U' : v.length > 60 ? '<' + v.length + '>' : '<' + v + '>').join('');
let out = '';
for (let i = 0; i < 20007; i++) {
  const s = subjects[i % subjects.length];
  const m = f(re, s);
  if (i >= 19998) out += m === null ? 'null;' : [m.length, m.index, m.input === s, m.groups, Object.getOwnPropertyNames(m).join(), shown(m), Array.isArray(m), Object.keys(m).length, m.hasOwnProperty('groups')].join('|') + ';';
}
out
",
        "'6|0|true||0,1,2,3,4,5,length,index,input,groups|<aab-12><aa><b><>U<12>|true|9|true;6|0|true||0,1,2,3,4,5,length,index,input,groups|<b-345>U<b><>U<345>|true|9|true;6|0|true||0,1,2,3,4,5,length,index,input,groups|<ccc-67>UU<ccc>U<67>|true|9|true;6|3|true||0,1,2,3,4,5,length,index,input,groups|<aacx-890><aa>U<c><x><890>|true|9|true;6|0|true||0,1,2,3,4,5,length,index,input,groups|<-00>UU<>U<00>|true|9|true;null;6|0|true||0,1,2,3,4,5,length,index,input,groups|<76><a><b><71>U<11>|true|9|true;6|1|true||0,1,2,3,4,5,length,index,input,groups|<-99>UU<>U<99>|true|9|true;6|0|true||0,1,2,3,4,5,length,index,input,groups|<-01>UU<>U<01>|true|9|true;'",
    );
    shows(
        r#"
function scan(re, s) { const out = []; re.lastIndex = 0; let m; while ((m = re.exec(s)) !== null) out.push(m[0] + '@' + m.index + '>' + re.lastIndex); return out.join(','); }
function probe(re, s) { return re.test(s); }
const g = /(\w)(\w*)/g, y = /\s*(\d+)|\s*([a-z]+)/y;
let out = '';
for (let i = 0; i < 20000; i++) {
  const a = scan(g, 'ab c  def');
  const b = scan(y, '12 ab 3');
  y.lastIndex = 0;
  const t = probe(y, i % 2 ? ' 7x' : '   ');
  if (i >= 19998) out += [a, b, t, y.lastIndex, RegExp.$1, RegExp.$2, RegExp.lastMatch, RegExp['$`'], RegExp["$'"], RegExp.lastParen, RegExp.input, RegExp.$9, RegExp['$_'], RegExp['$&'], RegExp['$+']].join('|') + ';';
}
out
"#,
        "'ab@0>2,c@3>4,def@6>9|12@0>2, ab@2>5, 3@5>7|false|0|3|| 3|12 ab|||12 ab 3||12 ab 3| 3|;ab@0>2,c@3>4,def@6>9|12@0>2, ab@2>5, 3@5>7|true|2|7|| 7||x|| 7x|| 7x| 7|;'",
    );
    shows(
        r"
function f(re, s) { return re.exec(s); }
function t(re, s) { return re.test(s); }
const twelve = /(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)(l)/, two = /(x)(y)?/, none = /z+/;
const statics = () => [RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$8, RegExp.$9, RegExp.lastParen, RegExp.lastMatch, RegExp.leftContext, RegExp.rightContext, RegExp.input].join(',');
let out = '';
for (let i = 0; i < 20000; i++) {
  const m = f(twelve, '<abcdefghijkl>');
  const a = i >= 19999 ? statics() + '/' + m.length + m[12] + m.index : '';
  f(two, 'wx!');
  const b = i >= 19999 ? statics() : '';
  t(twelve, '..abcdefghijkl');
  const c = i >= 19999 ? statics() : '';
  t(none, 'qzzq');
  const d = i >= 19999 ? statics() : '';
  f(none, 'nothing here');
  t(two, 'nothing here');
  const e = i >= 19999 ? statics() : '';
  if (i >= 19999) out += [a, b, c, d, e].join(';');
}
out
",
        "'a,b,c,h,i,l,abcdefghijkl,<,>,<abcdefghijkl>/13l1;x,,,,,,x,w,!,wx!;a,b,c,h,i,l,abcdefghijkl,..,,..abcdefghijkl;,,,,,,zz,q,q,qzzq;,,,,,,zz,q,q,qzzq'",
    );
    shows(
        r"
function f(re, s) { return re.exec(s); }
const named = /(?<year>\d{4})-(?<month>\d\d)/, indices = /(a)(b)?/d, ahead = /a(?=(bc))/, behind = /(?<=(x))y/, uni = /(.)(\d)/u;
const wide = 'π 2024-05 ab xy abc a1', flat = '2024-05 ab xy abc a1';
const view = ('.'.repeat(80) + 'xy abc 1999-12 a1').slice(70);
let out = '';
for (let i = 0; i < 20000; i++) {
  const rope = ('20' + (i % 90 + 10)) + '-05 ab xy abc a1 ' + i;
  const last = i >= 19999;
  for (const s of [flat, wide, view, rope]) {
    const n = f(named, s), d = f(indices, s), a = f(ahead, s), b = f(behind, s), u = f(uni, s);
    if (last) out += [n.groups.year, n.groups.month, n.index, n[0], d.indices.join('/'), d.indices.length, d[2], a[0], a[1], a.index, b[0], b[1], b.index, u[0], u[1], u.index, u.groups].join('|') + ';';
  }
}
out
",
        "'2024|05|0|2024-05|8,10/8,9/9,10|3|b|a|bc|14|y|x|12|20|2|0|;2024|05|2|2024-05|10,12/10,11/11,12|3|b|a|bc|16|y|x|14| 2| |1|;1999|12|17|1999-12|13,15/13,14/14,15|3|b|a|bc|13|y|x|11| 1| |16|;2029|05|0|2029-05|8,10/8,9/9,10|3|b|a|bc|14|y|x|12|20|2|0|;'",
    );
    shows(
        r"
function one(s, re) { return s.match(re); }
const plain = /(\d+)-(\d+)?/, global = /\d+/g, sticky = /(a)(b)?/y;
let out = '';
for (let i = 0; i < 20000; i++) {
  const m = one('tel 555-0199 x', plain), n = one('a-b', plain), all = one('1 22 333', global);
  sticky.lastIndex = 2;
  const s = one('..ab', sticky), at = sticky.lastIndex, miss = one('..xb', sticky), after = sticky.lastIndex;
  if (i >= 19999) out += [m.length, m[0], m[1], m[2], m.index, m.input, m.groups, n, all.join('+'), all.index, s[0], s[1], s[2], s.index, at, miss, after, RegExp.lastMatch, RegExp.$1].join('|');
}
out
",
        "'3|555-0199|555|0199|4|tel 555-0199 x|||1+22+333||ab|a|b|2|4||0|ab|a'",
    );
    shows(
        r"
function f(re, s) { return re.exec(s); }
const re = /(\d)(\d)?/;
let out = '';
for (let i = 0; i < 20000; i++) {
  const m = f(re, i % 3 ? 'n7' : 'n42');
  if (i === 15000) { m.index = 1.5; m.groups = { a: 1 }; m.input = 7; m[0] = 3; m.push(1.5); m.extra = 1; }
  if (i === 15001) { delete m.index; Object.freeze(m); }
  if (i === 15002) { m.index = 'x'; m.length = 1; }
  if (i > 19996) out += [m.index, typeof m.input, m.groups, m[0], m[1], m[2], m.length, Object.isFrozen(m), Object.getOwnPropertyDescriptor(m, 'index').writable, Object.getOwnPropertyDescriptor(m, '0').enumerable].join('|') + ';';
}
out
",
        "'1|string||7|7||3|false|true|true;1|string||42|4|2|3|false|true|true;1|string||7|7||3|false|true|true;'",
    );
    shows(
        r"
function f(re, s) { return re.exec(s); }
const re = /b+/g, other = /(c)/;
let out = '';
const seen = (m) => m === null ? 'null' : m[0] + '@' + m.index;
for (let i = 0; i < 20000; i++) {
  if (i === 15000) re.lastIndex = 1.5;
  if (i === 15500) re.lastIndex = '1';
  if (i === 16000) re.lastIndex = -3;
  if (i === 16500) re.lastIndex = 99;
  if (i === 17000) Object.defineProperty(re, 'lastIndex', { writable: false });
  if (i === 18000) other.exec = function (s) { return ['own ' + s]; };
  if (i === 19000) RegExp.prototype.exec = function (s) { return ['proto ' + s]; };
  let got;
  try { got = seen(f(re, 'abbb bb')); } catch (e) { got = e.constructor.name; }
  const c = seen(f(other, 'abc'));
  if ([14999, 15000, 15001, 15500, 15501, 16000, 16001, 16500, 16501, 17000, 17001, 18000, 19000].includes(i)) out += got + '>' + re.lastIndex + '|' + c + ';';
}
out
",
        "'null>0|c@2;bbb@1>4|c@2;bb@5>7|c@2;bbb@1>4|c@2;bb@5>7|c@2;bbb@1>4|c@2;bb@5>7|c@2;null>0|c@2;bbb@1>4|c@2;TypeError>4|c@2;TypeError>4|c@2;TypeError>4|own abc@undefined;proto abbb bb@undefined>4|own abc@undefined;'",
    );
    shows(
        r"
function f(re, s, on) { return on ? re.exec(s) : null; }
const re = /(a)(b)?(q)?/;
let out = '';
for (let i = 0; i < 20000; i++) {
  const m = f(re, 'xab', i >= 15000);
  if (i > 19997) out += m.index + m[0] + m[1] + m[2] + m[3] + m.length + ';';
}
out
",
        "'1ababundefined4;1ababundefined4;'",
    );
}

#[test]
fn a_search_under_i_admits_above_ascii_only_what_folds() {
    let source = r"
// Case-insensitive searches where a unit above ASCII may begin a match, every pattern and flag set
// over subjects holding the folding characters early, late and past a long run.
const patterns = ['s12', 'k12', 'S12', 'K12', '##yv20##', 'yv20##', 'ab1234', '[a-z]12', '\\w12', '12s', '12k', 'xs', 'sx', '[sk]#', 'st', '\\bks', 's+k', '(s|k)1', 'ſ1', '\\u212a1', 'é1', 'µ1', 'ÿ1', 'ss', '[^a]12'];
const flagSets = ['i', 'gi', 'iu', 'giu', 'iv', 'im', 'iy', 'is', ''];
const cores = ['s12', 'ſ12', 'K12', '\u212a12', 'k12', 'S12', '12ſ', '12\u212a', 'xſ', 'ſx', 'ſt', 'ſ#', '\u212a#', '##YV20##', '##yv20##', 'Yv20##', 'aB1234', 'é1', 'É1', 'µ1', 'Μ1', 'ÿ1', 'Ÿ1', 'ß1', 'SS', 'ſſ', ' \u212aſ', 'Q12'];
const pads = ['', 'zzz', '-'.repeat(70), 'ÿ'.repeat(70), 'Ω'.repeat(70), '-'.repeat(300)];
let lines = 0, hash = 0;
const out = [];
for (const source of patterns) {
  for (const flags of flagSets) {
    let re;
    try { re = new RegExp(source, flags); } catch (e) { out.push(source + '/' + flags + ' ' + e.constructor.name); continue; }
    const row = [];
    for (const core of cores) {
      for (const pad of pads) {
        for (const subject of [pad + core, pad + core + pad, core + pad]) {
          re.lastIndex = 0;
          const m = re.exec(subject);
          const s = subject.search(re);
          const answer = (m ? m.index + ':' + m[0] : '-') + '/' + s;
          for (let i = 0; i < answer.length; i++) hash = (hash * 31 + answer.charCodeAt(i)) | 0;
          row.push(m ? m.index : -1);
          lines++;
        }
      }
    }
    out.push(source + '/' + flags + ' ' + row.filter(x => x >= 0).length + ' ' + (row.reduce((a, b) => (a * 33 + b + 7) | 0, 0)));
  }
}
lines + ' answers, hash ' + hash
";
    assert_eq!(run(source), "'113400 answers, hash 1263524002'");
}

#[test]
fn legacy_caller_names_a_compiled_caller_the_hot_path_inlined() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            "var seen;
             function ff(){ seen = ff.caller; }
             function f(){ ff(); }
             for (var i = 0; i < 100000; i++) f();
             seen === f ? 'f' : (seen === null ? 'null' : 'other')",
        )
        .expect("the program completes");
    assert_eq!(answer.trim_matches('\''), "f");
}

#[test]
fn legacy_caller_is_null_for_a_strict_compiled_caller() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            "var seen = 'unset';
             function gg(){ seen = gg.caller; }
             function g(){ 'use strict'; gg(); }
             for (var i = 0; i < 100000; i++) g();
             seen === null ? 'null' : 'LEAK'",
        )
        .expect("the program completes");
    assert_eq!(answer.trim_matches('\''), "null");
}

#[test]
fn legacy_caller_is_null_for_a_compiled_callback_of_a_builtin() {
    let mut engine = Engine::new();
    let answer = engine
        .eval_to_string(
            "var seen = 'unset';
             function cb(){ seen = cb.caller; return 0; }
             for (var i = 0; i < 100000; i++) [1].map(cb);
             seen === null ? 'null' : 'LEAK'",
        )
        .expect("the program completes");
    assert_eq!(answer.trim_matches('\''), "null");
}

#[test]
fn a_builtin_constructed_by_a_plain_new_answers_as_the_general_way_does() {
    let source = r#"
        const out = [];
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        for (let round = 0; round < 3; round++) {
            const s = new String(7 + round);
            out.push(typeof s, s.length, s.valueOf(), Object.getPrototypeOf(s) === String.prototype);
            out.push(t(() => new String(Symbol("x"))), t(() => new String({ toString() { throw new RangeError("no"); } })));
            out.push(new Number("12").valueOf() + round, new Boolean(0).valueOf(), new Date(2020, 0, 1 + round).getDate());
            const keys = [];
            const m = new Map(function* () { for (let i = 0; i < 40; i++) { keys.push({ i }); yield [keys[i], "v" + i]; } }());
            out.push(m.size, m.get(keys[39]), new Set([1, 1, 2]).size, new Error("e" + round).message);
            class Mine extends String {}
            const mine = Reflect.construct(String, ["abc"], Mine);
            out.push(mine instanceof Mine, mine.length, new Mine("xy") instanceof Mine);
            out.push(t(() => new (String.bind(null, "bound"))()), t(() => Reflect.construct(String, ["z"], Object).constructor === String));
        }
        out.join()"#;
    shows(
        source,
        "'object,1,7,true,TypeError,RangeError,12,false,1,40,v39,2,e0,true,3,true,bound,false,object,1,8,true,TypeError,RangeError,13,false,2,40,v39,2,e1,true,3,true,bound,false,object,1,9,true,TypeError,RangeError,14,false,3,40,v39,2,e2,true,3,true,bound,false'",
    );
}

#[test]
fn a_string_wrappers_length_in_a_hot_loop_is_its_strings() {
    let source = r#"
        function measure(n) {
            let total = 0, other = 0;
            for (let i = 0; i < n; i++) {
                const w = new String("ab" + (i & 3));
                total += w.length;
                const five = new Number(5);
                if (five.length !== undefined) other++;
                if (i === n - 1) { w.extra = 7; other += w.extra + w.length; }
            }
            return total + ":" + other;
        }
        measure(30000) + "|" + measure(10)"#;
    shows(source, "'90000:10|30:10'");
}

#[test]
fn a_string_wrappers_primitive_is_its_string_until_something_on_the_way_is_touched() {
    let source = r#"
        const out = [];
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const join = (w) => "<" + w + ">" + `${w}` + (w + 1);
        for (let i = 0; i < 3; i++) out.push(join(new String("a" + i)));
        const own = new String("own"); own.valueOf = () => "V"; out.push(join(own));
        const text = new String("txt"); text.toString = () => "T"; out.push(join(text));
        const sym = new String("sym"); sym[Symbol.toPrimitive] = (hint) => "P" + hint; out.push(join(sym));
        const bare = Object.setPrototypeOf(new String("bare"), null); out.push(t(() => join(bare)));
        const other = Object.setPrototypeOf(new String("oth"), { valueOf() { return 7; } }); out.push(t(() => join(other)));
        const keepValueOf = String.prototype.valueOf;
        String.prototype.valueOf = function () { return "PV"; };
        out.push(join(new String("b")));
        String.prototype.valueOf = keepValueOf;
        out.push(join(new String("c")));
        const keepToString = String.prototype.toString;
        String.prototype.toString = function () { return "PT"; };
        out.push(join(new String("d")));
        String.prototype.toString = keepToString;
        String.prototype[Symbol.toPrimitive] = function (hint) { return "SP" + hint; };
        out.push(join(new String("e")));
        delete String.prototype[Symbol.toPrimitive];
        out.push(join(new String("f")));
        Object.prototype[Symbol.toPrimitive] = function (hint) { return "OP" + hint; };
        out.push(join(new String("g")));
        delete Object.prototype[Symbol.toPrimitive];
        out.push(join(new String("h")), join(new Number(4)), join(new Boolean(true)));
        out.join()"#;
    shows(
        source,
        "'<a0>a0a01,<a1>a1a11,<a2>a2a21,<V>ownV1,<txt>Ttxt1,<Pdefault>PstringPdefault1,TypeError,<7>[object String]8,<PV>bPV1,<c>cc1,<d>PTd1,<SPdefault>SPstringSPdefault1,<f>ff1,<OPdefault>OPstringOPdefault1,<h>hh1,<4>45,<true>true2'",
    );
}

#[test]
fn text_a_program_put_together_keeps_a_lone_surrogate() {
    // Each of these joins a program's strings with its own text, unit by unit.
    let lone = r"var s = '\ud800', show = (x) => x.split('').map((c) => c.charCodeAt(0).toString(16)).join(' ');";
    let cases = [
        ("show(String(new Error(s)))", "'45 72 72 6f 72 3a 20 d800'"),
        (
            "show(String(Object.assign(new Error('m'), { name: s })))",
            "'d800 3a 20 6d'",
        ),
        ("show(String(Symbol(s)))", "'53 79 6d 62 6f 6c 28 d800 29'"),
        (
            "show(Symbol(s).toString())",
            "'53 79 6d 62 6f 6c 28 d800 29'",
        ),
        ("show(String(new RegExp(s)))", "'2f d800 2f'"),
        (
            "show(Object.prototype.toString.call({ [Symbol.toStringTag]: s }))",
            "'5b 6f 62 6a 65 63 74 20 d800 5d'",
        ),
        ("show(new Uint8Array(2).join(s))", "'30 d800 30'"),
        ("show('ab'.replace(/b/, '$&' + s))", "'61 62 d800'"),
        (
            "show('xyz'.replace(/(?<n>y)/g, '$<n>' + s))",
            "'78 79 d800 7a'",
        ),
        (
            "Number.prototype.toLocaleString = function () { return s; }; show(new Uint8Array(2).toLocaleString())",
            "'d800 2c d800'",
        ),
        (
            "show(new Intl.ListFormat('en').format([s, s + 'x']))",
            "'d800 20 61 6e 64 20 d800 78'",
        ),
        (
            "show(new Intl.ListFormat('en').formatToParts(['a', s])[2].value)",
            "'d800'",
        ),
    ];
    for (source, expected) in cases {
        shows(&format!("{lone} {source}"), expected);
    }
}

#[test]
fn a_string_longer_than_a_string_may_be_is_refused_not_made() {
    // Refused before anything is written where the separators alone pass the longest string.
    shows(
        "try { new Uint8Array(1 << 17).join('x'.repeat(4096)); 'made' } catch (e) { e.name }",
        "'RangeError'",
    );
    shows(
        "try { String(new Error('e'.repeat((1 << 29) - 30)) + 'x'.repeat(10)); 'made' } catch (e) { e.name }",
        "'RangeError'",
    );
    shows(
        "var m = new Error('e'.repeat((1 << 29) - 30)); m.name = 'longname'; try { String(m); 'made' } catch (e) { e.name }",
        "'RangeError'",
    );
    // A pattern's source escapes each `/`, and a built function's text wraps what it was given.
    shows(
        "try { new RegExp('/'.repeat((1 << 28) + 10)); 'made' } catch (e) { e.name }",
        "'RangeError'",
    );
    shows(
        "try { Function('a'.repeat((1 << 29) - 30), ''); 'made' } catch (e) { e.name }",
        "'RangeError'",
    );
}

#[test]
fn a_message_quoting_a_name_near_the_string_limit_is_cut_not_overlong() {
    // Each error quotes the name or the pattern, which alone is nearly the longest string.
    shows(
        "var s = 'x'.repeat((1 << 29) - 30), lengths = [];
         for (var f of [() => null[s], () => s in 1, () => new RegExp(s + '('),
                        () => Object.defineProperty(Object.freeze({ [s]: 1 }), s, { value: 2 })]) {
             try { f(); lengths.push('none'); } catch (e) { lengths.push(e.message.length < 70000); }
         }
         lengths.join()",
        "'true,true,true,true'",
    );
}

#[test]
fn a_text_made_around_a_name_near_the_string_limit_is_refused_not_made() {
    // A locale's keywords, a canonical tag a few units longer than its text, an eval origin quoting
    // its caller's name, and a wasm exception's trace, each past the limit by what is added.
    let refused = |source: &str| format!("try {{ {source}; 'made' }} catch (e) {{ e.name }}");
    shows(
        &refused(
            "var v = 'abcdefgh' + '-abcdefgh'.repeat((1 << 25) - 1); \
             String(new Intl.Locale('en', { calendar: v, collation: v }))",
        ),
        "'RangeError'",
    );
    shows(
        &refused("Intl.getCanonicalLocales('sh-x-a' + '-a'.repeat(268435440))"),
        "'RangeError'",
    );
    shows(
        &refused(
            "function f() { return eval('new Error()').stack; } \
             Object.defineProperty(f, 'name', { value: 'x'.repeat(2 ** 29 - 24) }); \
             Error.prepareStackTrace = (_, sites) => sites; f()[0].getEvalOrigin()",
        ),
        "'RangeError'",
    );
    shows(
        &refused(
            "Error.prepareStackTrace = () => '\\n' + 'a'.repeat(2 ** 29 - 25); \
             new WebAssembly.Exception(new WebAssembly.Tag({ parameters: [] }), [], { traceStack: true })",
        ),
        "'RangeError'",
    );
}

#[test]
fn a_frame_whose_receiver_has_no_prototype_is_still_written_out() {
    shows(
        "function f() { return new Error('x').stack.split('\\n')[2].trim().split(' (')[0]; } \
         var o = Object.create(null); o.run = function run() { return f(); }; \
         var p = Object.create(null); p['.js'] = function () { return f(); }; \
         o.run() + '|' + p['.js']()",
        "'at Object.run|at p..js'",
    );
    shows(
        "Error.prepareStackTrace = (_, sites) => sites; \
         function f() { return new Error('x').stack[1]; } \
         var o = Object.create(null); o.run = function run() { return f(); }; \
         var site = o.run(); site.getFunctionName() + '|' + site.getTypeName()",
        "'run|Object'",
    );
}

#[test]
fn a_global_replace_by_a_template_lets_each_match_go_as_it_is_replaced() {
    shows(
        "var s = 'ab'.repeat(1 << 16).replace(/a/g, '[$&]'); s.length + ':' + s.slice(0, 8)",
        "'262144:[a]b[a]b'",
    );
    shows(
        "'aXbXc'.replace(/X/g, \"[$`|$']\") + 'john smith'.replace(/(\\w+)\\s(\\w+)/, '$2, $1')",
        "'a[a|bXc]b[aXb|c]csmith, john'",
    );
    shows(
        "'aaa'.replace(/a*?/g, '-') + '|' + 'abc'.replace(/(b)/g, '$01$10$2') + '|' + 'abc'.replace(/b/g, '$$')",
        "'-a-a-a-|abb0$2c|a$c'",
    );
}

#[test]
fn a_sparse_join_whose_pieces_pass_the_longest_string_throws() {
    // The separators alone are one short of the longest string, the one piece takes it past.
    let source = r#"
        const a = [];
        a.length = 2 ** 29 - 24;
        a[0] = "abc";
        try { a.join(); "joined" } catch (e) { e instanceof RangeError ? e.message : String(e) }
    "#;
    assert_eq!(
        run(source).trim_matches(['"', '\'']),
        "Invalid string length"
    );
}

#[test]
fn replacements_that_pass_the_longest_string_throw() {
    // The rest after a match, a template's `$'` many times over and a replaceAll's sum, each past
    // the longest string, refused before the text is made.
    let source = r#"
        const MAX = 2 ** 29 - 24;
        const s = "a" + "x".repeat(MAX - 1);
        const re = /a/;
        re.exec = RegExp.prototype.exec;
        const tries = [
            () => s.replace(/a/, () => "bb"),
            () => s.replace(re, "bb"),
            () => "a".repeat(1 << 20).replace("a", "$'".repeat(520)),
            () => "a".repeat(1 << 16).replaceAll("a", "$'$'"),
        ];
        tries.map((f) => {
            try { f(); return "made"; } catch (e) { return e instanceof RangeError ? "range" : String(e); }
        }).join()
    "#;
    assert_eq!(
        run(source).trim_matches(['"', '\'']),
        "range,range,range,range"
    );
}

#[test]
fn group_by_steps_its_iterator_whatever_lies_on_the_callers_stack() {
    // The extra `true` is the word on top of the stack while the built-in runs.
    let source = "[Map.groupBy([1, 2, 3], (x) => x % 2, true).size, \
                  Object.keys(Object.groupBy([1, 2, 3], (x) => x % 2, true)).length].join()";
    assert_eq!(run(source).trim_matches(['"', '\'']), "2,2");
}

#[test]
fn a_typed_array_species_changed_after_many_plain_slices_is_still_asked() {
    // Each change comes after slices that found the species plain, so a remembered answer would
    // miss it.
    let warm = "for (let i = 0; i < 1000; i++) { a.subarray(1); a.slice(1); }";
    let made = "function Made(...args) { return new Uint8Array(...args); } ";
    shows(
        &format!(
            "{made} var a = new Uint8Array(8); {warm} a.constructor = {{ [Symbol.species]: Made }};\n\
             a.subarray(1) instanceof Uint8Array && a.slice(1).length"
        ),
        "7",
    );
    shows(
        &format!(
            "var a = new Uint8Array(8), seen = 0; {warm}\n\
             Uint8Array.prototype.constructor = function () {{}};\n\
             Object.defineProperty(Uint8Array.prototype.constructor, Symbol.species, \
             {{ get() {{ seen++; return undefined; }} }});\n\
             a.subarray(1); a.slice(1); seen"
        ),
        "2",
    );
    shows(
        &format!(
            "var a = new Float64Array(8), seen = 0; {warm}\n\
             Object.defineProperty(Float64Array, Symbol.species, \
             {{ get() {{ seen++; return Float64Array; }} }});\n\
             a.subarray(1); a.slice(1); seen"
        ),
        "2",
    );
    shows(
        &format!(
            "var a = new Int16Array(8), seen = 0; {warm}\n\
             var TypedArray = Object.getPrototypeOf(Int16Array);\n\
             Object.defineProperty(TypedArray, Symbol.species, \
             {{ get() {{ seen++; return this; }} }});\n\
             a.subarray(1); a.slice(1); seen"
        ),
        "2",
    );
}

#[test]
fn a_slice_copies_what_the_source_still_holds_and_zeros_the_rest() {
    shows(
        "var rab = new ArrayBuffer(8, { maxByteLength: 16 }); var a = new Uint8Array(rab);\n\
         a.set([1, 2, 3, 4, 5, 6, 7, 8]);\n\
         var r = a.slice(2, { valueOf() { rab.resize(5); return 7; } });\n\
         [Array.from(r).join(), new Int16Array([1, -2, 3]).slice(-2).join(),\n\
          new Float64Array(new SharedArrayBuffer(16)).slice(1).length].join(' | ')",
        "'3,4,5,0,0 | -2,3 | 1'",
    );
}

#[test]
fn a_pattern_no_latin1_unit_can_begin_fails_at_once_on_latin1_text_only() {
    shows(
        "var hi = /[\\u0100-\\uffff]/g, text = 'caf\\u00e9 '.repeat(50);\n\
         hi.lastIndex = 3; var first = hi.exec(text) === null && hi.lastIndex === 0;\n\
         var wide = 'abc\\u0100d'; var found = /[\\u0100-\\uffff]/.exec(wide);\n\
         var sticky = /[\\u{1F600}-\\u{1F64F}]/uy; sticky.lastIndex = 1;\n\
         [first, found.index, sticky.test('a\\u00ff'), sticky.lastIndex,\n\
          /[\\u0178]/i.test('\\u00ff'), /[\\u00a0-\\u00ff]x/.test('\\u00e9x'),\n\
          /\\s/.test('a\\u00a0b'), /[^\\x00-\\xff]/.test('\\u00ff'.repeat(9)),\n\
          /^a+$/.test('aaa'), /^(?:[\\u0100-\\uffff]|a)/.test('ab')].join()",
        "'true,3,false,0,true,true,true,false,true,true'",
    );
}

#[test]
fn a_fresh_string_that_spells_an_index_reads_and_writes_the_element() {
    // Warm, so compiled code's keyed reads and writes meet strings made at run time. A hole reads
    // through the chain, `01` and an index past an int stay names.
    shows(
        r"var out = [];
var arr = [10, , 30]; Array.prototype[1] = 'proto';
var keys = ['0', '1', '2', '3', '01', '4294967295', '2147483648'].map(function (k) { return k + ''; });
for (var round = 0; round < 3000; round++) {
  var o = { '0': 'a', '01': 'b', '2147483648': 'big' };
  var t = new Uint8Array(4); var s = new String('xyz');
  var k = keys[round % keys.length];
  var made = String(round % 3);
  arr[made] = round; t[made] = round & 255; o[made] = round;
  if (round === 2999) out.push(arr[keys[0]], arr[keys[1]], arr[keys[2]], arr[keys[3]], o[keys[4]], o[keys[6]], t[made], s[made], o[keys[0]], String(arr.length));
}
delete Array.prototype[1];
out.join();",
        "'2997,2998,2999,,b,big,183,z,a,3'",
    );
}

#[test]
fn object_keys_answers_each_layout_after_another_was_asked() {
    // Two layouts in turn, then layouts that grew, shrank or hide a name from the one asked last.
    shows(
        "var out = []; for (var r = 0; r < 2000; r++) { var a = {x: 1, y: 2};\n\
         var b = {y: 1, x: 2, z: 3}; out[r % 4] = Object.keys(r & 1 ? a : b).join(''); }\n\
         var c = {x: 1, y: 2}; Object.defineProperty(c, 'h', {value: 1, enumerable: false});\n\
         var d = {x: 1, y: 2}; delete d.x; var e = {x: 1, y: 2}; e.w = 3;\n\
         [out.join(','), Object.keys(c).join(''), Object.keys(d).join(''),\n\
          Object.keys(e).join(''), Object.keys({x: 1, y: 2}).join('')].join('|')",
        "'yxz,xy,yxz,xy|xy|y|xyw|xy'",
    );
}

#[test]
fn a_typed_array_keeps_its_bytes_when_its_buffer_is_asked_for_late() {
    // Arrays made with bytes of their own, compiled loops over them, then `.buffer` asked of some,
    // whose bytes then belong to that buffer, seen through every view, kept past collections.
    shows(
        r"var out = [];
function sum(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s; }
function fill(a, v) { for (var i = 0; i < a.length; i++) a[i] = v + i; }
var keep = [];
for (var round = 0; round < 2000; round++) {
  var a = new Uint8Array(16);
  fill(a, round & 7);
  var before = sum(a);
  if (round % 97 === 0) {
    var buffer = a.buffer;
    var same = a.buffer === buffer;
    var b = new Uint8Array(buffer);
    b[0] = 200;
    fill(a, 1);
    a[1] = 100;
    var sub = a.subarray(2, 4);
    keep.push([a, buffer, sub]);
    if (round === 0) out.push(same, before, sum(a), b[0], b[1], sub.length, sub[0], buffer.byteLength);
  }
}
var held = [];
for (var i = 0; i < 300; i++) { var c = new Int16Array(8); c[3] = i; held.push(c.buffer); c = null; }
for (var g = 0; g < 50; g++) { var junk = []; for (var j = 0; j < 2000; j++) junk.push(new Float64Array(4)); }
out.push(new Int16Array(held[299])[3], new Int16Array(held[7])[3]);
var t = new Uint32Array([1, 2, 3]);
var moved = t.buffer.transfer();
out.push(t.length, t.byteLength, new Uint32Array(moved)[2]);
var last = keep[keep.length - 1];
out.push(sum(last[0]), new Uint8Array(last[1])[1], last[2][1]);
var plain = new Float32Array(4); plain[2] = 1.5;
out.push(plain[2], Object.prototype.toString.call(plain), ArrayBuffer.isView(plain));
out.join();",
        "'true,120,234,1,100,2,3,16,299,7,0,0,3,234,100,4,1.5,[object Float32Array],true'",
    );
}

#[test]
fn an_empty_collection_still_asks_for_a_callable_and_then_calls_nothing() {
    for collection in [
        "new Set()",
        "new Map()",
        "new Set([1]).difference(new Set([1]))",
    ] {
        shows(
            &format!(
                "try {{ {collection}.forEach(1); 'called' }} catch (e) {{ e.constructor.name }}"
            ),
            "'TypeError'",
        );
        shows(
            &format!("var n = 0; [{collection}.forEach(() => n++), n].join()"),
            "',0'",
        );
    }
    // Emptied before the walk, then filled by nothing, and one entry walked once while another
    // is added after it.
    shows(
        "var s = new Set([1]); s.delete(1); var n = 0; s.forEach(() => n++); \
         var t = new Set([1]); var seen = []; t.forEach(v => { seen.push(v); if (v < 3) t.add(v + 1); }); \
         [n, seen.join(' ')].join()",
        "'0,1 2 3'",
    );
}

#[test]
fn what_a_built_in_converted_outlives_the_code_a_later_conversion_runs() {
    // A search's needle, a collator's first string and a typed array's wrapped source are fresh,
    // and held while a program's `valueOf`, `toString` or getter runs. In the interpreter no frame
    // of the built-in is a root, so a collection there freed them and their cells were refilled.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    engine.stress_gc(1);
    shows_in(
        &mut engine,
        r"const churn = () => { const keep = new Map(); for (let k = 0; k < 64; k++) keep.set(k, ('zq' + k).repeat(3)); return keep.size; };
const fresh = (text) => ({ toString() { return text.split('').join(''); } });
const later = (n) => ({ valueOf() { churn(); return n; } });
const subject = 'xx' + 'abcd'.repeat(4) + 'yy';
const out = [];
for (let i = 0; i < 8; i++) {
  out.push(subject.indexOf(fresh('cdab'), later(1)), subject.lastIndexOf(fresh('cdab'), later(100)),
    subject.includes(fresh('dabc'), later(0)), subject.startsWith(fresh('abcd'), later(2)),
    subject.endsWith(fresh('cdyy'), later(100)),
    new Intl.Collator().compare(fresh('abc'), { toString() { churn(); return 'abd'; } }));
}
const pile = () => { const keep = new Map(); for (let k = 0; k < 64; k++) keep.set(k, { k }); return keep.size; };
const view = new Float64Array(6);
Object.defineProperty(Object.prototype, 'length', { configurable: true, get() { return this instanceof Symbol ? 4 : undefined; } });
for (let i = 0; i < 4; i++) Object.defineProperty(Object.prototype, i, { configurable: true, get() { return { valueOf() { pile(); return i + 1; } }; } });
let typed = '';
for (let i = 0; i < 5; i++) { view.set(Symbol('s'), 1); typed += ' ' + view.join(','); }
delete Object.prototype.length;
for (let i = 0; i < 4; i++) delete Object.prototype[i];
out.join(',') + typed;",
        "'4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1,4,12,true,true,true,-1 0,1,2,3,4,0 0,1,2,3,4,0 0,1,2,3,4,0 0,1,2,3,4,0 0,1,2,3,4,0'",
    );
}

#[test]
fn a_proxy_holds_what_it_was_handed_while_a_program_looks_its_trap_up() {
    // A handler that is a proxy itself runs a program for every trap looked up on it. The proxy a
    // write pops, a target cut loose, a converted key, a value to write or define, a wrapper and
    // the answer of an earlier trap stay held while it runs. Each case has a key of its own, which
    // nothing else holds.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    engine.stress_gc(1);
    engine
        .eval(r"const churn = () => { const keep = new Map(); for (let k = 0; k < 64; k++) keep.set(k, { k, s: 'zq' + k }); return keep.size; };
const made = new WeakSet();
var bad = [], ran = [], expect, mark, value, current;
const want = (what, got, wanted) => { if (got !== wanted) bad.push(what); };
const traps = {
  get: (t, k, r) => { ran.push('get'); want('get key', k, expect); want('get target', t.mark, mark); want('get receiver', made.has(r) || r === current, true); return 1; },
  set: (t, k, v, r) => {
    ran.push('set');
    if (k !== 'length') { want('set key', k, expect); want('set value', v.v, value); }
    want('set receiver', made.has(r), true);
    return true;
  },
  has: (t, k) => { ran.push('has'); want('has key', k, expect); want('has target', t.mark, mark); return true; },
  deleteProperty: (t, k) => { ran.push('delete'); want('delete key', k, expect); want('delete target', t.mark, mark); return true; },
  getOwnPropertyDescriptor: (t, k) => { ran.push('own'); want('own key', k, expect); return undefined; },
  defineProperty: (t, k, d) => { ran.push('define'); want('define value', d.value.v, value); return true; },
  isExtensible: (t) => { ran.push('extensible'); return Reflect.isExtensible(t); },
};
const meta = new Proxy({}, { get(_, name) { churn(); return traps[name]; } });
const cut = new Proxy({}, { get(_, name) { Object.setPrototypeOf(current, null); churn(); return traps[name]; } });
const make = (i) => { const p = new Proxy({ mark: 'T' + i }, meta); made.add(p); return p; };
const key = (text) => ({ toString() { return text.split('').join(''); } });
var prototypes = [];
for (let i = 0; i < 4; i++) {
  mark = 'T' + i; value = 'V' + i;
  expect = 'x'; make(i).x;
  expect = 'e' + i; make(i)[key(expect)];
  expect = 'r' + i; Reflect.get(make(i), key(expect));
  mark = 'C' + i; expect = 'x'; current = Object.create(new Proxy({ mark }, cut)); current.x; current = undefined; mark = 'T' + i;
  const p = make(i);
  expect = 's' + i; p[key(expect)] = { v: value };
  expect = 'y'; make(i).y = { v: value };
  expect = 'a'; Object.assign(p, { get a() { return { v: value }; } });
  expect = 'h' + i; key(expect) in make(i);
  expect = 'd' + i; delete make(i)[key(expect)];
  expect = 'o' + i; Object.getOwnPropertyDescriptor(p, key(expect));
  Array.from.call(function () { return p; }, { length: 1, 0: 0 }, () => ({ v: value }));
  const q = new Proxy(make(i), { getPrototypeOf() { return { mark: 'P' + i }; } });
  prototypes.push(Object.getPrototypeOf(q).mark);
}
const chain = new Proxy({}, { getPrototypeOf() { churn(); let o = null; for (let k = 0; k < 256; k++) o = Object.create(o); return o; } });
var claimed = 0;
for (let i = 0; i < 16; i++) if (Object.prototype.isPrototypeOf.call(i, chain)) claimed++;")
        .expect("it runs");
    let round = "get,get,get,get,set,set,set,has,delete,own,define,set,extensible";
    shows_in(
        &mut engine,
        "[bad.join(), ran.join(), prototypes.join(), claimed].join('|')",
        &format!("'|{}|P0,P1,P2,P3|0'", [round; 4].join(",")),
    );
}

#[test]
fn a_sort_holds_what_it_read_while_the_next_read_runs_a_program() {
    // An object that is not a packed array is read element by element before anything is compared,
    // and each read may run a getter. What was read before it was held by nothing.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    engine.stress_gc(1);
    shows_in(
        &mut engine,
        r"const churn = () => { const keep = new Map(); for (let k = 0; k < 64; k++) keep.set(k, { k, s: 'zq' + k }); return keep.size; };
const out = [];
for (let round = 0; round < 4; round++) {
  const seen = {};
  const o = { length: 8 };
  for (let k = 0; k < 8; k++) {
    Object.defineProperty(o, k, {
      get() { churn(); return { v: (k * 5 + round) % 8 }; },
      set(v) { seen[k] = v.v; },
    });
  }
  Array.prototype.sort.call(o, (a, b) => a.v - b.v);
  out.push(Object.keys(seen).map((k) => seen[k]).join(''));
}
out.join()",
        "'01234567,01234567,01234567,01234567'",
    );
}

#[test]
fn a_webassembly_error_called_without_new_makes_a_new_error() {
    // Called as a function, the four classes made an error of whatever `this` was, an array's or
    // a map's own data overwritten, and a compact record stopped the engine.
    let mut engine = Engine::new();
    shows_in(
        &mut engine,
        r"const out = [];
for (const name of ['CompileError', 'LinkError', 'RuntimeError', 'SuspendError']) {
  const C = WebAssembly[name];
  if (!C) continue;
  class K { constructor() { this.k = 1; } }
  const holder = new K(), list = [1, 2, 3], map = new Map([[1, 2]]);
  const made = [C.call(holder, 'a'), C.call(list, 'b'), C.call(map, 'c'), C('d')];
  out.push([made[0] !== holder, made[1] !== list, made[2] !== map,
    made.every((e) => e instanceof C && Error.isError(e)), made.map((e) => e.message).join(''),
    Error.isError(holder), Array.isArray(list), list.length, map.get(1), holder.k].join(':'));
}
out.length + ' ' + out.join('|')",
        &format!(
            "'{} {}'",
            4,
            ["true:true:true:true:abcd:false:true:3:2:1"; 4].join("|")
        ),
    );
}

#[test]
fn a_finally_step_s_thunk_outlives_the_then_getter_it_reads() {
    // `finally` reads `then` off the promise it waits for, which a getter may answer, collecting
    // the thunk it is about to hand over unless held.
    let mut engine = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    engine.stress_gc(1);
    engine
        .eval(r"const then = Promise.prototype.then;
const churn = () => { const keep = new Map(); for (let k = 0; k < 64; k++) keep.set(k, { k }); return keep.size; };
Object.defineProperty(Promise.prototype, 'then', { configurable: true, get() { churn(); return then; } });
var seen = [];
for (let i = 0; i < 6; i++) {
  then.call(Promise.resolve(i).finally(() => 0), (v) => seen.push(v), (e) => seen.push('E' + e));
  then.call(Promise.reject(i).finally(() => 0), (v) => seen.push(v), (e) => seen.push('E' + e));
}")
        .expect("it runs");
    shows_in(
        &mut engine,
        "seen.join()",
        "'0,E0,1,E1,2,E2,3,E3,4,E4,5,E5'",
    );
}

#[test]
fn a_slice_of_mapped_arguments_reads_each_element_as_the_parameter_holds_it() {
    // A sloppy function's `arguments` shares its elements with the parameters. A parameter written
    // since is what the slice reads, an element deleted, redefined or past a shortened `length` is
    // read the general way, up the chain where it is a hole.
    let program = "
        function written(x, y) { x = 'X'; return Array.prototype.slice.call(arguments, 0).join('|'); }
        function from(x, y) { return [].slice.call(arguments, 1).join('|'); }
        function deleted(x) { delete arguments[0]; return [].slice.call(arguments).join('|'); }
        function inherited(x) { delete arguments[0]; return [].slice.call(arguments).join('|'); }
        function shortened(x, y) { arguments.length = 1; return [].slice.call(arguments).join('|'); }
        function lengthened(x) {
            arguments.length = 3;
            const out = [].slice.call(arguments);
            return out.length + ':' + out.join('|');
        }
        function frozen(x) {
            Object.defineProperty(arguments, '0', { value: 9, writable: false });
            x = 5;
            return [].slice.call(arguments).join('|');
        }
        function through(x) { arguments[0] = 7; return x + ':' + [].slice.call(arguments).join('|'); }
        function getter(x, y) {
            Object.defineProperty(arguments, '1', { get() { return 'G'; } });
            return [].slice.call(arguments).join('|');
        }
        const out = [];
        for (let i = 0; i < 300; i++) {
            out.push(written(1, 2, 3), from(1, 2, 3), deleted(1, 2), shortened(1, 2), lengthened(1),
                frozen(1), through(1), getter(1, 2));
            Object.prototype[0] = 'P';
            out.push(inherited(1, 2));
            delete Object.prototype[0];
        }
        const first = out.slice(0, 9).join(',');
        out.every((said, at) => said === out[at % 9]) ? first : 'differs'";
    let expected = "'X|2|3,2|3,|2,1,3:1||,9,7:7,1|G,P|2'";
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    assert_eq!(
        interpreted.eval_to_string(program).expect("it runs"),
        expected
    );
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        assert_eq!(engine.eval_to_string(program).expect("it runs"), expected);
    }
}

#[test]
fn a_splice_that_takes_and_puts_nothing_answers_as_the_general_one() {
    // An emptied queue spliced again, a frozen array whose length may not be set, and a subclass
    // whose species makes the answer.
    let program = "
        class Sub extends Array {}
        const out = [];
        const queue = [];
        for (let i = 0; i < 300; i++) {
            queue.push(i);
            queue.splice(0, queue.length);
            const first = queue.splice(0, queue.length);
            const second = queue.splice(0, 0);
            const kept = [1, 2, 3];
            const none = kept.splice(1, 0);
            let frozen;
            try { Object.freeze([]).splice(0, 0); frozen = 'ran'; } catch (e) { frozen = e.constructor.name; }
            const sub = new Sub().splice(0, 0);
            out.push([first.length, second.length, first !== second, kept.join(), none.length,
                frozen, sub instanceof Sub, queue.length].join('|'));
        }
        out.every(said => said === out[0]) ? out[0] : 'differs'";
    let expected = "'0|0|true|1,2,3|0|TypeError|true|0'";
    let mut interpreted = Engine::with_config(rockjumper::host::Config {
        jit: false,
        ..rockjumper::host::Config::default()
    });
    assert_eq!(
        interpreted.eval_to_string(program).expect("it runs"),
        expected
    );
    for stress in [false, true] {
        let mut engine = Engine::new();
        if stress {
            engine.stress_jit(1);
        }
        assert_eq!(engine.eval_to_string(program).expect("it runs"), expected);
    }
}

#[test]
fn hex_and_base64_text_is_read_in_code_units_at_either_width() {
    // A character past the basic plane is two code units, which the specification counts. `ab😀`
    // is four, even, so its first pair is written before the error. Text stored two bytes a unit is
    // read in place as one stored a byte a unit is.
    let hex = run("const out = [];
        for (const s of ['ab\\u{1F600}', 'abcd\\u{1F600}', 'ab\\uD800']) {
          const a = new Uint8Array(4); let r;
          try { r = JSON.stringify(a.setFromHex(s)); } catch (e) { r = e.name; }
          out.push(r + ':' + a.join(','));
        }
        out.join(' | ')");
    assert_eq!(
        hex,
        "'SyntaxError:171,0,0,0 | SyntaxError:171,205,0,0 | SyntaxError:0,0,0,0'"
    );
    let wide = run("const wide = (s) => (s + '\\u0100').slice(0, s.length);
        [Uint8Array.fromBase64(wide('QUJD')).join(), Uint8Array.fromHex(wide('abcd')).join(),
         JSON.stringify(new Uint8Array(3).setFromBase64(wide('QUJD')))].join(' | ')");
    assert_eq!(wide, "'65,66,67 | 171,205 | {\"read\":4,\"written\":3}'");
}

#[test]
fn zoned_rounding_at_the_range_s_ends_asks_only_for_the_day_it_measures() {
    // Rounding measures one day from where a duration lands, toward its sign, a duration of nothing
    // forwards, and the zone is asked for both ends of that day only. A nanosecond at a time rounds
    // nothing and asks for no day.
    let answer = run("const max = new Temporal.ZonedDateTime(86400_0000_0000_000_000_000n, '+23:59');
        const t = (f) => { try { return String(f()); } catch (e) { return e.constructor.name; } };
        const hourBefore = new Temporal.ZonedDateTime(86400_0000_0000_000_000_000n - 3600_000_000_000n, 'UTC');
        const last = new Temporal.ZonedDateTime(86400_0000_0000_000_000_000n, 'UTC');
        [t(() => new Temporal.Duration(0, 0, 0, 0, -1).round({ largestUnit: 'day', smallestUnit: 'hour', relativeTo: max })),
         t(() => new Temporal.Duration(0, 0, 0, 0, -1).total({ unit: 'day', relativeTo: max })),
         t(() => new Temporal.Duration(0, 0, 0, 0, 1).round({ largestUnit: 'day', smallestUnit: 'hour', relativeTo: max })),
         t(() => hourBefore.since(last, { largestUnit: 'day', smallestUnit: 'hour' })),
         t(() => hourBefore.until(last, { largestUnit: 'day', smallestUnit: 'hour' })),
         t(() => new Temporal.Duration(0).total({ unit: 'day', relativeTo: '+275760-09-12T00:00:01+00:00[UTC]' })),
         t(() => new Temporal.Duration(0).total({ unit: 'day', relativeTo: '+275760-09-12T00:00:00+00:00[UTC]' })),
         t(() => new Temporal.Duration(0).round({ largestUnit: 'year', relativeTo: '+275760-09-12T23:59:59+00:00[UTC]' })),
         t(() => new Temporal.Duration(0).round({ largestUnit: 'day', smallestUnit: 'day', relativeTo: '+275760-09-12T00:00:01+00:00[UTC]' }))].join(' | ')");
    assert_eq!(
        answer,
        "'-PT1H | -0.041666666666666664 | RangeError | RangeError | RangeError | RangeError | 0 | PT0S | RangeError'"
    );
}

#[test]
fn every_numeric_key_set_on_an_immutable_buffer_is_refused_unconverted() {
    // Only an index the array has was refused, so `ta[10] = v` and `ta["1.5"] = v` reported success
    // over an immutable buffer, as a mutable one's out-of-range write does, and through the
    // prototype chain every write was let to fall through.
    let answer = run("const seen = [];
        const value = { valueOf() { seen.push('converted'); return 1; } };
        const ta = new Uint8Array(new ArrayBuffer(2).transferToImmutable());
        const heir = Object.create(ta);
        const keys = ['0', '1', '10', '-0', '-1', '1.5', 'Infinity', 'NaN'];
        const own = keys.map((key) => Reflect.set(ta, key, value)).join();
        const inherited = keys.map((key) => Reflect.set(heir, key, value)).join();
        const mutable = new Uint8Array(2);
        [own, inherited, seen.length, Reflect.set(mutable, '10', 1), Object.keys(heir).length].join(' | ')");
    assert_eq!(
        answer,
        "'false,false,false,false,false,false,false,false | false,false,false,false,false,false,false,false | 0 | true | 0'"
    );
}

#[test]
fn a_wait_async_answer_has_two_enumerable_properties() {
    // `async` and `value` were defined as a built-in's methods are, not enumerable, where the
    // specification makes both with CreateDataPropertyOrThrow, for not equal, timed out and
    // waiting.
    let answer = run("const ia = new Int32Array(new SharedArrayBuffer(8));
        const all = [Atomics.waitAsync(ia, 0, 1), Atomics.waitAsync(ia, 0, 0, 0), Atomics.waitAsync(ia, 0, 0)];
        Atomics.notify(ia, 0);
        all.map((r) => Object.keys(r).join('+') + ':' + JSON.stringify(Object.getOwnPropertyDescriptor(r, 'value')).replace(/\"value\":[^,]*,/, '')).join(' | ')");
    let each = r#"async+value:{"writable":true,"enumerable":true,"configurable":true}"#;
    assert_eq!(answer, format!("'{each} | {each} | {each}'"));
}

#[test]
fn a_template_replace_too_long_is_refused_as_its_length_is_counted() {
    // The answer's length is counted a match a step before anything is written, and refused as it
    // passes the longest string, at the first match here, the search having taken a step a match.
    let mut engine = Engine::new();
    engine.set_step_budget(100_000);
    let out = engine.eval_to_string(
        "let r; try { 'x'.repeat(2 ** 16).replace(/x/g, \"$'\".repeat(2 ** 14)); } catch (e) { r = e.name; } r",
    );
    assert_eq!(
        out.map_err(|error| error.to_string()),
        Ok("'RangeError'".to_string())
    );
}

#[test]
fn a_template_replace_is_refused_where_the_text_after_the_last_match_passes_the_budget() {
    // Every match fits, the answer with the subject's rest does not.
    let mut engine = Engine::new();
    engine.set_memory_budget(64 << 20);
    let out = engine
        .eval_to_string(
            "let r; try { ('a' + 'x'.repeat(2e7)).replace(/a/, \"$'\"); r = 'made'; } catch (e) { r = e.message; } r",
        )
        .expect("refused");
    assert!(
        out.starts_with("'out of memory: the replaced string"),
        "{out}"
    );
}

#[test]
fn a_replace_or_a_join_written_out_past_half_the_budget_is_refused() {
    // What is written out lies outside the heap, so it is refused past half the budget, a short
    // answer at a time as much as one long one.
    let mut engine = Engine::new();
    engine.set_memory_budget(64 << 20);
    let out = engine
        .eval_to_string(
            "const t = (f) => { try { f(); return 'made'; } catch (e) { return e.message; } };
             const short = 'x'.repeat(40);
             [t(() => 'a'.repeat(1e6).replace(/a/g, () => short)),
              t(() => Array.prototype.join.call({ length: 1e6, __proto__: Array(1e6).fill(short) }))].join()",
        )
        .expect("refused");
    assert_eq!(
        out,
        "'out of memory: the replaced string is larger than the heap,out of memory: the joined string is larger than the heap'"
    );
}

#[test]
fn a_join_of_anything_but_an_array_keeps_its_separators_units() {
    // A lone surrogate in the separator is kept, and the separators are measured in units, not in
    // the bytes of their UTF-8.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "const a = Array(20).fill('a');
             const lone = (s) => [...s].filter((c) => c.length === 1 && c >= '\\uD800' && c <= '\\uDFFF').length;
             const holes = [];
             holes[2 ** 27 + 2 ** 26] = 'z';
             [lone(new Proxy(a, {}).join('x\\uD800y')),
              lone(Array.prototype.join.call({ length: 20, __proto__: a }, '\\uDC00')),
              holes.join('あ').length].join()",
        )
        .expect("joined");
    assert_eq!(out, "'19,19,201326593'");
    // Separators past the longest string are refused before the first element is read.
    let mut engine = Engine::new();
    engine.set_step_budget(1_000_000);
    let out = engine
        .eval_to_string(
            "let r; try { Array.prototype.join.call({ length: 2 ** 32 - 1 }, 'xyz'); } catch (e) { r = e.name; } r",
        )
        .expect("refused");
    assert_eq!(out, "'RangeError'");
}

#[test]
fn a_stacks_first_line_keeps_a_lone_surrogate_of_the_errors_name_and_message() {
    // A lone surrogate in the error's name or message is kept in its stack.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "const unit = (s, i) => s.charCodeAt(i).toString(16);
             const e = new Error('m\\uD800');
             e.name = 'N\\uDC00';
             const f = new Error('\\uDE00\\uD83D');
             [unit(e.stack, 1), unit(e.stack, 5), unit(f.stack, 7), unit(f.stack, 8),
              e.stack.split('\\n')[0] === 'N\\uDC00: m\\uD800'].join()",
        )
        .expect("shown");
    assert_eq!(out, "'dc00,d800,de00,d83d,true'");
}

#[test]
fn a_template_through_a_programs_exec_reads_in_order_and_writes_once() {
    // A template's pieces are read in the specification's order, a named group's getter at its
    // match, and written once the answer's length is known.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            r#"const log = [];
               const r = /b/g;
               r.exec = function (t) {
                 const m = RegExp.prototype.exec.call(this, t);
                 if (m) m.groups = { get n() { log.push('n' + m.index); return 'N' + m.index; } };
                 return m;
               };
               const a = 'abcabc'.replace(r, "[$&|$`|$'|$<n>|$<x>|$$|$1|$10|$<]");
               const over = /./g;
               let k = 0;
               over.exec = function () { k++; if (k > 3) return null; return { 0: 'zz', index: k === 2 ? 0 : 1, length: 1 }; };
               const b = 'hello'.replace(over, '<$&>');
               const streamed = 'xaxax'.replace(/a/g, { toString() { return "($&$`$')"; } });
               const wide = 'āb\uD800c'.replace(/b|c/g, { toString() { return '{$`}'; } });
               [a, log.join(), b, streamed, wide === 'ā{ā}\uD800{āb\uD800}'].join(' # ')"#,
        )
        .expect("replaced");
    assert_eq!(
        out,
        "'a[b|a|cabc|N1||$|$1|$10|$<]ca[b|abca|c|N4||$|$1|$10|$<]c # n1,n4 # h<zz>lo # \
         x(axxax)x(axaxx)x # true'"
    );
    // The strings a streamed template names are held past each match's collection.
    let mut engine = Engine::new();
    engine.stress_gc(1);
    let out = engine
        .eval_to_string(
            "const subject = Array.from({ length: 200 }, (_, i) => 'ā' + i + ';').join('');
             const got = subject.replace(/(ā\\d+);/g, { toString() { return '$1,'; } });
             got === Array.from({ length: 200 }, (_, i) => 'ā' + i + ',').join('')",
        )
        .expect("replaced");
    assert_eq!(out, "true");
    // An empty group named millions of times plans nothing.
    let mut engine = Engine::new();
    engine.set_memory_budget(16 << 20);
    let out = engine
        .eval_to_string(
            "const r = /(x?)a/g;
             r.exec = function (t) { return RegExp.prototype.exec.call(this, t); };
             'a'.replace(r, '$1'.repeat(2 ** 22)).length",
        )
        .expect("replaced");
    assert_eq!(out, "0");
}

#[test]
fn an_atomic_stores_an_infinity_or_a_huge_value_modulo_its_width() {
    // The value is stored as its integer modulo the element's width, an infinity as zero.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "const r = [];
             for (const v of [Infinity, -Infinity, 2 ** 64 + 2 ** 32 + 5, 2 ** 63, -(2 ** 63) - 4096, 1e300]) {
               const a = new Int32Array(new SharedArrayBuffer(4));
               Atomics.store(a, 0, v);
               const b = new Int32Array(1);
               Atomics.add(b, 0, v);
               const c = new Uint8Array(1);
               Atomics.exchange(c, 0, v);
               const d = new Int16Array(1);
               Atomics.compareExchange(d, 0, 0, v);
               r.push([a[0], b[0], c[0], d[0]].join('/'));
             }
             r.join(' ')",
        )
        .expect("ran");
    assert_eq!(
        out,
        "'0/0/0/0 0/0/0/0 0/0/0/0 0/0/0/0 -4096/-4096/0/-4096 0/0/0/0'"
    );
}

#[test]
fn a_join_past_the_longest_string_is_refused_as_one() {
    // Its length alone, before the heap's budget, decides it, as for every other join.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "let r; try { Array(20000).fill('x'.repeat(1e6)).join(); } catch (e) { r = e.message; } r",
        )
        .expect("refused");
    assert_eq!(out, "'Invalid string length'");
}

#[test]
fn long_answers_of_a_replace_or_a_join_are_joined_in_their_places() {
    // A piece of 64 units or more is joined as it is, the text written out before it first, so
    // short and long pieces, the gaps between matches and the separators must keep their order.
    let mut engine = Engine::new();
    let out = engine
        .eval_to_string(
            "const L = 'L'.repeat(64), M = 'M'.repeat(100) + '\\u0101', l = L.slice(1);
             const want = [
               ['a' + L + 'bzc' + M + 'd', 'a1b2c3d'.replace(/\\d/g, (d) => d === '1' ? L : d === '2' ? 'z' : M)],
               [L + l + M + 'q', 'xyzq'.replace(/(?<k>[xyz])/g, (k) => k === 'x' ? L : k === 'y' ? l : M)],
               ['-' + L + '-q--' + M, new Proxy(['', L, 'q', , M], {}).join('-')],
               [L + ',' + l + ',,' + M, Array.prototype.join.call({ length: 4, 0: L, 1: l, 3: M })],
               ['ya$byxc', 'yxc'.replace(/x/g, 'a$$b$`$&')],
               ['[x$]yx$y[x$]xy$', 'xyx'.replaceAll('x', `[$&$$]$\\`$'$`)],
             ];
             want.map(([w, g], i) => w === g ? 'ok' : i + ':' + g.length + '/' + w.length).join()",
        )
        .expect("made");
    assert_eq!(out, "'ok,ok,ok,ok,ok,ok'");
}

#[test]
fn many_functions_named_by_one_long_key_share_it() {
    // A getter's, setter's or symbol-keyed method's name was a copy of its key with the prefix.
    // A thousand named by one megabyte held a gigabyte of copies, refused under a budget d8 never
    // nears.
    let mut engine = Engine::new();
    engine.set_memory_budget(256 << 20);
    let out = engine
        .eval_to_string(
            "const k = 'g'.repeat(1 << 20), s = Symbol('d'.repeat(1 << 20)), made = [];
             for (let i = 0; i < 1000; i++) {
               const o = { get [k]() { return i; }, set [k](v) {}, [s]() {} };
               const d = Object.getOwnPropertyDescriptor(o, k);
               made.push(d.get, d.set, o[s]);
             }
             [made.length, made[0].name.length, made[1].name.slice(0, 5), made[2].name.length].join()",
        )
        .expect("made");
    assert_eq!(out, "'3000,1048580,set g,1048578'");
}

#[test]
fn a_data_view_s_byte_length_and_offset_answer_zero_once_its_buffer_is_detached_or_too_short() {
    // Out of bounds, both answer zero, as a typed array's do and as the specification asks.
    shows(
        "const tryIt = (f) => {
           try { return String(f()); } catch (e) { return `${e.name}: ${e.message}`; }
         };
         const b = new ArrayBuffer(8), d = new DataView(b, 2), t = new Uint8Array(b, 2);
         b.transfer();
         const r = new ArrayBuffer(8, { maxByteLength: 16 });
         const short = new DataView(r, 4), whole = new DataView(r), fixed = new DataView(r, 1, 4);
         r.resize(2);
         [tryIt(() => d.byteLength), tryIt(() => d.byteOffset), t.byteLength, t.byteOffset,
          tryIt(() => short.byteLength), tryIt(() => short.byteOffset),
          tryIt(() => fixed.byteLength), tryIt(() => fixed.byteOffset),
          whole.byteLength, whole.byteOffset].join(' | ')",
        "'0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2 | 0'",
    );
}
