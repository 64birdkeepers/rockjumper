// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// The cases of the optimizing tier's test binaries (`wasm_opt.rs`, `wasm_plan.rs`, `wasm_tier.rs`),
// included by each, which differ in how the tier takes a body and plans it, and in nothing else.

use rockjumper::Api;
use rockjumper::{Attributes, Engine, Property};

/// Loops, `select`, `br_table`, `f64` arithmetic and comparisons, a trap, `data/wasm-opt.wat`.
const OPT: &[u8] = include_bytes!("../data/wasm-opt.wasm");
/// Memory, globals and calls, `data/wasm-opt-memory.wat`.
const MEMORY: &[u8] = include_bytes!("../data/wasm-opt-memory.wasm");
/// `i64`, `data/wasm-opt-i64.wat`.
const I64: &[u8] = include_bytes!("../data/wasm-opt-i64.wasm");
/// A loop whose way round is a conditional branch, `data/wasm-opt-loops.wat`.
const LOOPS: &[u8] = include_bytes!("../data/wasm-opt-loops.wasm");
/// Calls through a table, the memory's shims, loops with invariants, `data/wasm-opt-tables.wat`.
const TABLES: &[u8] = include_bytes!("../data/wasm-opt-tables.wasm");
/// `f32` and the conversions, `data/wasm-opt-f32.wat`.
const F32: &[u8] = include_bytes!("../data/wasm-opt-f32.wasm");
/// Vectors, `data/wasm-opt-v128.wat`.
const V128: &[u8] = include_bytes!("../data/wasm-opt-v128.wasm");
/// Structs, arrays, casts, `i31`, null traps, cross-call references, `data/wasm-opt-gc.wat`.
const GC: &[u8] = include_bytes!("../data/wasm-opt-gc.wasm");
/// Float splats, extracts and lane replacements, `data/wasm-opt-lanes.wat`.
const LANES: &[u8] = include_bytes!("../data/wasm-opt-lanes.wasm");
/// `any_true`, `all_true`, `bitmask` and `bitselect`, `data/wasm-opt-reduce.wat`.
const REDUCE: &[u8] = include_bytes!("../data/wasm-opt-reduce.wasm");
/// Exceptions, `data/wasm-opt-exceptions.wat` and `data/wasm-opt-legacy-exceptions.wat`.
const EXCEPTIONS: &[u8] = include_bytes!("../data/wasm-opt-exceptions.wasm");
const LEGACY_EXCEPTIONS: &[u8] = include_bytes!("../data/wasm-opt-legacy-exceptions.wasm");
/// Callees written out in place, and traps in them, `data/wasm-opt-inline.wat`.
const INLINE: &[u8] = include_bytes!("../data/wasm-opt-inline.wasm");
/// Array loops whose bounds checks go, and the ones that must stay, `data/wasm-opt-bounds.wat`.
const BOUNDS: &[u8] = include_bytes!("../data/wasm-opt-bounds.wasm");
/// Arrays made in line, of every width and every way, `data/wasm-opt-arrays.wat`.
const ARRAYS: &[u8] = include_bytes!("../data/wasm-opt-arrays.wasm");
/// Calls to JavaScript with ten arguments of every kind, past the argument registers.
///
/// See `data/wasm-opt-host.wat`.
const HOST: &[u8] = include_bytes!("../data/wasm-opt-host.wasm");
/// Field chains read for addresses, casts of nullable fields, a reference leaving whole.
///
/// See `data/wasm-opt-handles.wat`.
const HANDLES: &[u8] = include_bytes!("../data/wasm-opt-handles.wasm");
/// Calls through a table into another instance, and `popcnt`, `data/wasm-opt-cross.wat`.
const CROSS: &[u8] = include_bytes!("../data/wasm-opt-cross.wasm");
/// Shifts taken in by their reader, `mvn`, multiplies by shifts, `data/wasm-opt-shifts.wat`.
const SHIFTS: &[u8] = include_bytes!("../data/wasm-opt-shifts.wasm");
const FLOATS: &[u8] = include_bytes!("../data/wasm-opt-floats.wasm");
/// Loops taken round by `br_on_null`, `br_on_non_null`, `br_on_cast` or a catch clause.
///
/// See `data/wasm-opt-rounds.wat`.
const ROUNDS: &[u8] = include_bytes!("../data/wasm-opt-rounds.wasm");
/// Comparisons with zero and sums with float constants, `data/wasm-opt-nought.wat`.
const NOUGHT: &[u8] = include_bytes!("../data/wasm-opt-nought.wasm");
/// `charCodeAt` and `test` of the js-string builtins, `data/wasm-opt-strings.wat`.
const STRINGS: &[u8] = include_bytes!("../data/wasm-opt-strings.wasm");
/// Indices that wrap round thirty-two bits, `data/wasm-opt-wraps.wat`.
const WRAPS: &[u8] = include_bytes!("../data/wasm-opt-wraps.wasm");
/// Doubles kept across calls, in a caller and in what it calls, `data/wasm-opt-kept.wat`.
const KEPT: &[u8] = include_bytes!("../data/wasm-opt-kept.wasm");
/// A global of an object, one of an aggregate, a table of objects, `data/wasm-young.wat`.
const YOUNG: &[u8] = include_bytes!("../data/wasm-young.wasm");

/// An engine with the twelve modules' bytes as globals and the trap handler in.
///
/// The tier compiles only a guarded memory's accesses.
fn engine() -> Engine {
    configure();
    assert!(rockjumper::enable_wasm_trap_handler(), "the trap handler is in");
    let mut engine = Engine::new();
    for (name, bytes) in [("OPT", OPT), ("MEMORY", MEMORY), ("I64", I64), ("LOOPS", LOOPS), ("TABLES", TABLES), ("F32", F32), ("V128", V128), ("GC", GC), ("LANES", LANES), ("REDUCE", REDUCE), ("EXCEPTIONS", EXCEPTIONS), ("LEGACY_EXCEPTIONS", LEGACY_EXCEPTIONS), ("INLINE", INLINE), ("BOUNDS", BOUNDS), ("ARRAYS", ARRAYS), ("HOST", HOST), ("HANDLES", HANDLES), ("CROSS", CROSS), ("SHIFTS", SHIFTS), ("FLOATS", FLOATS), ("ROUNDS", ROUNDS), ("NOUGHT", NOUGHT), ("STRINGS", STRINGS), ("WRAPS", WRAPS), ("KEPT", KEPT), ("YOUNG", YOUNG)] {
        let buffer = engine.new_array_buffer(bytes.to_vec());
        let global = engine.global_object();
        let key = engine.key(name);
        engine.define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT)).expect("the bytes");
    }
    engine
}

fn run(engine: &mut Engine, source: &str) -> String {
    match engine.eval(source) {
        Ok(value) => engine.to_rust_string(value).expect("a printable result"),
        Err(thrown) => {
            let text = engine.to_rust_string(thrown).unwrap_or_else(|_| "something unprintable".into());
            panic!("`{source}` threw {text}");
        }
    }
}

#[test]
fn float_arguments_in_registers_the_allocation_gives_out_answer_as_d8_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(FLOATS));
        let last = '';
        // Often enough that the optimizing tier's code answers, where the bodies tier up.
        for (let i = 0; i < 300; i++) {
            last = [e.swap(1.5, 10), e.rotate(1, 2, 3, 4), e.weigh(1, 2, 3, 4, 5, 6, 7, 8), e.pressure(7, 0.25), e.crowd(0.75), e.crowd(-2)].join();
        }
        last";
    assert_eq!(run(&mut engine, source), "8.5,3214,1795,1512394932833546.5,178776.890625,-29664");
}

#[test]
fn bodies_that_only_compute_answer_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(OPT));
        const out = [];
        out.push(e.sum(10), e.sum(1000), e.pick(1, 2, 0), e.pick(1, 2, 5));
        out.push([0, 1, 2, 3, 4, -1, 100].map(e.sw).join(':'));
        out.push(e.hyp(3, 4), e.fmin(-0, 0), Object.is(e.fmin(0, -0), -0), e.fmin(NaN, 1));
        out.push(e.cmp(1, 2), e.cmp(2, 1), e.cmp(NaN, 1), e.cmp(1, 1), e.trap(0));
        try { e.trap(1); } catch (x) { out.push(x.constructor.name, /wasm-function\\[6\\]:0x/.test(x.stack)); }
        out.push(e.shifts(-16, 2), e.shifts(0x80000000, 31), e.shifts(-1, 33), e.conv(-1), e.conv(5));
        out.join()";
    let want = "285,332833500,2,1,10:20:30:40:40:40:40,5,0,true,NaN,3,6,2,4,7,RuntimeError,true,-1073741824,-2,-2147483648,4294967294,10";
    assert_eq!(run(&mut engine, source), want);
}

/// Whether this is the child running the test under `ROCKJUMPER_GC_VERIFY_HEAP`.
///
/// So a cell a minor collection left unmarked panics there. The parent asserts the child passed.
fn in_verified_child(test: &str) -> bool {
    if std::env::var_os("YOUNG_VERIFY_CHILD").is_some() {
        return true;
    }
    let done = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", test, "--nocapture"])
        .env("YOUNG_VERIFY_CHILD", "1")
        .env("ROCKJUMPER_GC_VERIFY_HEAP", "1")
        .output()
        .expect("the child runs");
    assert!(done.status.success(), "{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    false
}

#[test]
fn a_global_the_optimized_code_wrote_keeps_what_it_holds_through_a_minor_collection() {
    if !in_verified_child("a_global_the_optimized_code_wrote_keeps_what_it_holds_through_a_minor_collection") {
        return;
    }
    let mut engine = engine();
    engine.host_function("minor", 0, |engine, _, _| {
        engine.collect();
        Ok(rockjumper::Value::UNDEFINED)
    });
    assert_eq!(run(&mut engine, include_str!("../data/wasm-young.js")), "40");
}

#[test]
fn doubles_a_wasm_body_keeps_across_calls_come_back_where_they_were() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(KEPT));
        const steps = [x => x * 0.5, x => x / 3];
        function two(a, b, k) { const f = steps[k]; const x = a * 1.25, y = b * 0.75; const s = f(a) + f(b); return s + x * 3 - y * 7; }
        function three(a, b, c, k) { const f = steps[k]; const x = a * 1.25, y = b * 0.75, z = c * 2.5; const s = f(a) + f(b) + f(c); return s + x * 3 - y * 7 + z * 11; }
        function five(a, b, c, d, g, k) {
            const f = steps[k];
            const x = a * 1.25, y = b * 0.75, z = c * 2.5, w = d * 0.125, v = g * 9.5;
            const s = f(a) + f(b) + f(c) + f(d) + f(g);
            return s + x * 3 - y * 7 + z * 11 - w * 13 + v * 17;
        }
        function outer(p, q, r, t, u, mid, k) {
            const p2 = p * 2.5, q2 = q * 3.5, r2 = r * 4.5, t2 = t * 5.5, u2 = u * 6.5;
            const v = mid === 2 ? two(p, q, k) : mid === 3 ? three(p, q, r, k) : five(p, q, r, t, u, k);
            return v + p2 * 2 - q2 * 3 + r2 * 5 - t2 * 7 + u2 * 11;
        }
        let got = 0, want = 0;
        // Often enough that the optimizing tier's code answers, where the bodies tier up.
        for (let i = 0; i < 3000; i++) {
            const args = [i + 0.1, i * 0.7 + 0.2, 3.3 - i, i / 7, 1 / (i + 1), 2 + i % 3, i % 2];
            got += e.outer(...args);
            want += outer(...args);
        }
        [got === want, got.toFixed(4)].join()";
    assert_eq!(run(&mut engine, source), "true,-216613327.4732");
}

#[test]
fn an_index_that_wraps_round_lands_where_it_wraps_to() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(WRAPS));
        e.fill();
        let last = '';
        // Often enough that the optimizing tier's code answers, where the bodies tier up.
        for (let i = 0; i < 300; i++) {
            const out = [e.add(-16, 32), e.sub(8, -8), e.mul(0x80000008 | 0, 2), e.shl(0x40000004, 2), e.shlk(0x40000004)];
            out.push(e.addk(-8), e.subk(-8), e.big(0x80000020 | 0), e.mulk(0x55555558), e.round(16, 4), e.round(16, 8));
            out.push(e.pick(-16, 32, 1), e.pick(8, -8, 0), e.float(-8, 32), e.offset(-24, 32), e.called(16));
            out.push(e.store(-16, 32, 7654321 - i), e.store(-16, 32, 1234567));
            last = out.join();
        }
        last";
    let want = "1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,1234567,2.5,1234567,1234567,7654022,1234567";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn memory_globals_and_calls_answer_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(MEMORY), { env: { host: (i, x) => i * 10 + x } });
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(e.fib(20), t(() => e.memo(100)), t(() => e.memo(65533)), t(() => e.memo(65532)), t(() => e.memo(-1)));
            out.push(e.fmem(200, 2.5), t(() => e.fmem(65528, 1)), e.callhost(3), t(() => e.big(16)));
            const zeros = (at) => t(() => e.zeros(at, at, at, at, at, at));
            out.push(zeros(300 + round), zeros(65504), zeros(65505));
            for (const k of [0, 1, 2, 3]) out.push(t(() => e.div(-7, 2, k)), t(() => e.div(7, 0, k)), t(() => e.div(-2147483648, -1, k)));
            out.push(e.bits(0x00f0, 4), e.bits(-1, 31), e.ext(0x1880), e.uns(-1, 2), e.uns(0, -1), e.fl(2.5), e.fl(3.5), e.fl(-0.5));
        }
        out.push(e.glob(1), e.glob(2));
        out.join()";
    let want = "6765,128,RuntimeError,128,RuntimeError,591724801.5,RuntimeError,31.25,RuntimeError,-280929515798657,-280929515798657,RuntimeError,-3,RuntimeError,RuntimeError,2147483644,RuntimeError,RuntimeError,-1,RuntimeError,RuntimeError,1,RuntimeError,RuntimeError,2839,0,6144,10,5,17.5,36.5,0.5,6765,128,RuntimeError,128,RuntimeError,591724801.5,RuntimeError,31.25,RuntimeError,-280929515798657,-280929515798657,RuntimeError,-3,RuntimeError,RuntimeError,2147483644,RuntimeError,RuntimeError,-1,RuntimeError,RuntimeError,1,RuntimeError,RuntimeError,2839,0,6144,10,5,17.5,36.5,0.5,6765,128,RuntimeError,128,RuntimeError,591724801.5,RuntimeError,31.25,RuntimeError,-280929515798657,-280929515798657,RuntimeError,-3,RuntimeError,RuntimeError,2147483644,RuntimeError,RuntimeError,-1,RuntimeError,RuntimeError,1,RuntimeError,RuntimeError,2839,0,6144,10,5,17.5,36.5,0.5,9,14";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn calls_out_to_javascript_convert_every_argument_and_answer() {
    let mut engine = engine();
    let source = "
        const box = { v: 2 };
        const seen = [];
        const env = {
            wide(a, b, c, d, r, e, f, g, h, k) {
                if (a === -7) throw new Error('seven');
                if (a === -8) return '2.5';
                if (a === 1) seen.push(String(b), typeof c, Object.is(k, -0), r === box);
                return a + Number(b % 1000n) + c + d + r.v + e + f + g + (h === 2147483647 ? 1 : 0) + (Object.is(k, -0) ? 100 : 0);
            },
            big: (i) => BigInt(i) * 4294967296n,
            ref: (i) => (i ? { v: i } : null),
        };
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(HOST), { env });
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(e.wide(1, box), e.sum(100, box), e.wide(-8, box));
            try { e.wide(-7, box); } catch (x) { out.push(x.message); }
            out.push(e.big(3), e.big(-1), e.ref(5).v, e.ref(0));
        }
        out.push(seen.join(':'));
        out.join()";
    let round = "-885.25,10750,2.5,seven,12884901888,-4294967296,5,";
    // `sum` passes one as its last `a`, with a bigint of its own and no `-0`.
    let seen = "-9007199254740993:number:true:true:1:number:false:true";
    let want = format!("{round},{round},{round},{seen}:{seen}:{seen}");
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn integer_parameters_past_the_registers_arrive_in_the_callers_words() {
    let mut engine = engine();
    // Nine integers, past both machines' argument registers, by self-calls, a table and an entry
    // from JavaScript, and eight `i32`s from a hot loop.
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(HOST), { env: { wide() {}, big() {}, ref() {} } });
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(e.many(3, 2n, 3, 0.25, 5, -6n, 7, 8, 9, -10n), e.many(-2, 2n, 3, 0.25, 5, -6n, 7, 8, 9, -10n));
            out.push(e.many_through(2, 0), e.many_through(-4, 0));
            try { e.many_through(1, 1); } catch (x) { out.push(x.constructor.name); }
        }
        let sum = 0;
        for (let i = 0; i < 3000; i++) sum += e.many32(i, 1, 2, 3, 4, 5, 6, -7);
        out.push(sum, e.many32(-2147483648, 1, 2, 3, 4, 5, 6, 7));
        out.join()";
    let round = "3097,95,25769806185,25769804043,RuntimeError";
    let want = format!("{round},{round},{round},4666500,-2147483480");
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn calls_through_a_table_into_another_instance_run_in_its_context() {
    let mut engine = engine();
    let source = "
        const m = new WebAssembly.Module(CROSS);
        const a = new WebAssembly.Instance(m).exports, b = new WebAssembly.Instance(m).exports;
        a.set(7);
        b.set(1000);
        a.tab.set(0, b.bits);
        a.tab.set(1, b.fail);
        a.tab.set(2, a.bits);
        a.tab.set(3, b.many);
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const out = [];
        for (let round = 0; round < 4; round++) {
            out.push(a.sum(10, 0), a.sum(10, 2), t(() => a.sum(3, 1)), a.sum(1, 0), a.spread(10));
            out.push(a.wide(-1n), a.wide(0xFFFFFFFF00000001n), a.bits(-1), new Int32Array(a.mem.buffer)[0]);
        }
        out.join()";
    let want = ["10100,170,RuntimeError,1007,1257,96,34,103,7"; 4].join(",");
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn calls_through_a_reference_into_another_instance_run_in_its_context() {
    // A new callee each round, the last one's instance garbage, so where collections come a site's
    // cache meets references to functions that died and slots another function took.
    let source = "
        const m = new WebAssembly.Module(CROSS);
        const a = new WebAssembly.Instance(m).exports;
        a.set(7);
        const out = [];
        for (let round = 0; round < 200; round++) {
            const b = new WebAssembly.Instance(m).exports;
            b.set(1000 + round);
            out[round % 4] = [a.refsum(10, b.bits), a.refsum(5, a.bits), a.refsum(3, b.bits)].join(':');
        }
        out.join()";
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(
            run(&mut engine, source),
            "12060:80:3613,12070:80:3616,12080:80:3619,12090:80:3622",
            "collecting every {every}"
        );
    }
}

#[test]
fn shifted_operands_and_shortcuts_answer_as_d8_does() {
    let mut engine = engine();
    let source = "
        const e = new WebAssembly.Instance(new WebAssembly.Module(SHIFTS)).exports;
        const vals = [0, 1, -1, 7, 0x7fffffff, -0x80000000, 123456789, -987654321, 0x55aa55aa];
        const big = [0n, 1n, -1n, 0x7fffffffffffffffn, -0x8000000000000000n, 0x123456789abcdefn, -0xfedcba987654321n];
        let h = 0;
        for (let r = 0; r < 300; r++) {
            for (const a of vals) for (const b of vals) h = (h * 31 + e.h32(a, b) + e.wang(a ^ r)) | 0;
            for (const a of big) for (const b of big) { const v = e.h64(a, b); h = (h * 31 + Number(v & 0xffffn) + Number((v >> 40n) & 0xffffn)) | 0; }
        }
        [h, e.h32(5, 6), e.wang(12345), String(e.h64(3n, -9n))].join()";
    assert_eq!(run(&mut engine, source), "357919365,-61,1951105283,9223372034707300991");
}

#[test]
fn i64_answers_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(I64));
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const big = [0n, 1n, -1n, 5n, -7n, 0x7fffffffffffffffn, -0x8000000000000000n, 0x123456789abcdefn];
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(big.map(a => e.mix(a, 3n)).join(':'), big.map(a => e.cmp(a, 5n) + '/' + e.cmp(a, -1n)).join(':'));
            for (const k of [0, 1, 2, 3]) out.push(t(() => e.div(-7n, 2n, k)), t(() => e.div(7n, 0n, k)), t(() => e.div(-0x8000000000000000n, -1n, k)));
            out.push(big.map(a => e.bits(a)).join(':'), big.map(a => e.ext(a, -3)).join(':'), big.map(a => e.wrap(a)).join(':'));
            out.push(e.memo(64, 0x8182838485868788n), e.memo(128, -2n), big.map(a => e.conv(a)).join(':'), e.bitsof(-0), e.loop(1000n));
        }
        out.push(e.glob(5n), e.glob(9n));
        out.join()";
    let want = "3:-7046029254386353136:-7046029254386353135:1663341875487337540:6018027440424182975:2177342782468422677:-9223372036854775801:399004574246225894,35/38:3/6:9/20:20/6:9/3:12/6:9/3:12/6,-3,RuntimeError,RuntimeError,9223372036854775804,RuntimeError,0,-1,RuntimeError,0,1,RuntimeError,-9223372036854775808,16448:63:14:61:14:15:16128:7,4294967290:4294967293:4294967287:4294967305:4294967269:4294967287:4294967290:2309725127,0:1:-1:5:-7:-1:0:-1985229329,-9114578090459945544,4295033074,0:2:18446744073709552000:10:18446744073709552000:18446744073709552000:0:163971058432973800,-9223372036854775808,333833500,3:-7046029254386353136:-7046029254386353135:1663341875487337540:6018027440424182975:2177342782468422677:-9223372036854775801:399004574246225894,35/38:3/6:9/20:20/6:9/3:12/6:9/3:12/6,-3,RuntimeError,RuntimeError,9223372036854775804,RuntimeError,0,-1,RuntimeError,0,1,RuntimeError,-9223372036854775808,16448:63:14:61:14:15:16128:7,4294967290:4294967293:4294967287:4294967305:4294967269:4294967287:4294967290:2309725127,0:1:-1:5:-7:-1:0:-1985229329,-9114578090459945544,4295033074,0:2:18446744073709552000:10:18446744073709552000:18446744073709552000:0:163971058432973800,-9223372036854775808,333833500,3:-7046029254386353136:-7046029254386353135:1663341875487337540:6018027440424182975:2177342782468422677:-9223372036854775801:399004574246225894,35/38:3/6:9/20:20/6:9/3:12/6:9/3:12/6,-3,RuntimeError,RuntimeError,9223372036854775804,RuntimeError,0,-1,RuntimeError,0,1,RuntimeError,-9223372036854775808,16448:63:14:61:14:15:16128:7,4294967290:4294967293:4294967287:4294967305:4294967269:4294967287:4294967290:2309725127,0:1:-1:5:-7:-1:0:-1985229329,-9114578090459945544,4295033074,0:2:18446744073709552000:10:18446744073709552000:18446744073709552000:0:163971058432973800,-9223372036854775808,333833500,9172280158168547333,6509204461673801356";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn a_loop_that_never_ends_is_stopped_from_another_thread() {
    for (module, call) in [("LOOPS", "spin("), ("LOOPS", "spin2("), ("ROUNDS", "on_null(null, "), ("ROUNDS", "on_non_null({}, "), ("ROUNDS", "on_cast(1, "), ("ROUNDS", "caught(")] {
        for (turns, compiling) in [(2000, true), (0, true), (0, false)] {
            let mut engine = engine();
            engine.set_compiling(compiling);
            let source = format!("var e = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; let s = 0; for (let i = 0; i < {turns}; i++) s += e.{call}1000); s");
            assert_eq!(run(&mut engine, &source), (turns * 1000).to_string(), "{call}");
            let handle = engine.interrupt();
            let stopper = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                handle.terminate();
            });
            let result = engine.eval(&format!("e.{call}5000)"));
            stopper.join().expect("the stopping thread");
            assert!(result.is_err(), "{call} was not stopped");
            assert!(engine.is_terminating());
        }
    }
}

#[test]
fn string_builtins_from_compiled_code_answer_and_trap_as_the_builtins_do() {
    let mut engine = engine();
    let source = r#"
        const e = new WebAssembly.Instance(new WebAssembly.Module(STRINGS, { builtins: ["js-string"] }), {}).exports;
        const hash = (s) => { let a = 0; for (let k = 0; k < s.length; k++) a = (Math.imul(a, 31) + s.charCodeAt(k)) | 0; return a; };
        const trapped = (run) => { try { run(); return "no trap"; } catch (error) { return error instanceof WebAssembly.RuntimeError ? "trap" : String(error); } };
        const wrong = new Set();
        for (let round = 0; round < 400; round++) {
            const joined = "left half " + round + " and " + "right hälfte 中文";
            for (const text of ["", "plain bytes", "größer 中文 😀", joined]) {
                if (e.sum(text) !== hash(text)) wrong.add(`sum(${text}) ${e.sum(text)} not ${hash(text)}`);
                if (text.length && e.at(text, text.length - 1) !== text.charCodeAt(text.length - 1)) wrong.add(`the last unit of ${text}`);
                if (trapped(() => e.at(text, text.length)) !== "trap") wrong.add(`past the end of ${text}: ${trapped(() => e.at(text, text.length))}`);
            }
            for (const other of [5, null, undefined, {}]) {
                if (trapped(() => e.at(other, 0)) !== "trap") wrong.add(`charCodeAt of ${other}: ${trapped(() => e.at(other, 0))}`);
            }
            const kinds = [e.is("text"), e.is(joined), e.is(5), e.is(null), e.is({})].join();
            if (kinds !== "1,1,0,0,0") wrong.add(`test: ${kinds}`);
        }
        [...wrong].join("; ")"#;
    assert_eq!(run(&mut engine, source), "");
}

#[test]
fn floats_against_nought_and_float_constants_answer_as_javascript_does() {
    let mut engine = engine();
    let source = r#"
        const e = new WebAssembly.Instance(new WebAssembly.Module(NOUGHT)).exports;
        const values = [NaN, -0, 0, 1, -1, Infinity, -Infinity, 1.401298464324817e-45, -2.5, 3.4028234663852886e38];
        const consts = [0, -0, 1, 0.5, 2, -2, 0.125, 31, 0.1, -1.5, 3.4028235e38, 1e-45];
        const ops = [(a, b) => a < b, (a, b) => a <= b, (a, b) => a > b, (a, b) => a >= b, (a, b) => a == b, (a, b) => a != b];
        const signs = (x) => {
            let m = 0;
            ops.forEach((op, k) => { if (op(x, 0)) m |= 1 << k; if (op(0, x)) m |= 1 << (6 + k); });
            if (x < -0) m |= 1 << 12;
            if (-0 >= x) m |= 1 << 13;
            return m;
        };
        const truths = (x) => (x < 0) | (x >= 0) << 1 | (0 > x) << 2 | (0 <= x) << 3;
        const wrong = new Set();
        // Often enough that the optimizing tier's code answers, where the bodies tier up.
        for (let round = 0; round < 300; round++) {
            for (const x of values) {
                for (const ty of ["f32", "f64"]) {
                    const y = ty === "f32" ? Math.fround(x) : x;
                    if (e["signs_" + ty](x) !== signs(y)) wrong.add(`signs_${ty}(${x}) ${e["signs_" + ty](x)} not ${signs(y)}`);
                    if (e["truths_" + ty](x) !== truths(y)) wrong.add(`truths_${ty}(${x}) ${e["truths_" + ty](x)} not ${truths(y)}`);
                    consts.forEach((c, k) => {
                        const want = ty === "f32" ? Math.fround(y + Math.fround(c)) : y + c;
                        const got = e[`plus_${ty}_${k}`](x);
                        if (!Object.is(got, want)) wrong.add(`${x} + ${c} as ${ty}: ${got} not ${want}`);
                    });
                }
            }
        }
        [...wrong].join("; ")"#;
    assert_eq!(run(&mut engine, source), "");
}

#[test]
fn a_phi_read_after_its_loop_keeps_its_value() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(LOOPS));
        const m = new Int32Array(e.mem.buffer);
        m[25] = 200; m[50] = 300; m[75] = 0; m[281] = 400; m[102] = 5; m[127] = 9; m[277] = 10; m[154] = 1;
        const out = [];
        for (let round = 0; round < 3; round++) out.push(e.walk(100), e.sel(1001), e.sel(5), e.sel2(500), e.sel2(400), e.brret(0), e.brret(3), e.brret(9));
        out.push(e.rmw(600), e.rmw(600), m[277], m[154]);
        out.join()";
    let want = "300,1132,1136,500,400,3,99,7,300,1132,1136,500,400,3,99,7,300,1132,1136,500,400,3,99,7,14,15,12,3";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn tables_shims_and_invariants_answer_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(TABLES), { env: { host: (x) => x * 100 + 1 } });
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const out = [];
        for (let round = 0; round < 4; round++) {
            out.push([0, 1, 2, 3, 4, 5, 6, -1].map(k => t(() => e.ind(k, 7))).join(':'), t(() => e.indf(3)), t(() => e.indf(0)), e.sum(1000));
            out.push(e.size(), e.fill(100, 0x1ab, 50), t(() => e.fill(65530, 1, 10)), e.copy(200, 100, 8), t(() => e.copy(65535, 0, 4)));
            out.push(e.inv(3, 4, 100), t(() => e.divloop(10, 3, 5)), t(() => e.divloop(10, 0, 5)), t(() => e.divloop(10, 0, 0)), new Int32Array(e.mem.buffer)[0]);
        }
        out.push(e.grow(1), e.size(), e.grow(5), e.size());
        out.join()";
    let want = "14:49:701:RuntimeError:14:RuntimeError:RuntimeError:RuntimeError,3.75,RuntimeError,167165500,1,171,RuntimeError,-1414812757,RuntimeError,6150,15,RuntimeError,0,0,14:49:701:RuntimeError:14:RuntimeError:RuntimeError:RuntimeError,3.75,RuntimeError,167165500,1,171,RuntimeError,-1414812757,RuntimeError,6150,15,RuntimeError,0,0,14:49:701:RuntimeError:14:RuntimeError:RuntimeError:RuntimeError,3.75,RuntimeError,167165500,1,171,RuntimeError,-1414812757,RuntimeError,6150,15,RuntimeError,0,0,14:49:701:RuntimeError:14:RuntimeError:RuntimeError:RuntimeError,3.75,RuntimeError,167165500,1,171,RuntimeError,-1414812757,RuntimeError,6150,15,RuntimeError,0,0,1,2,-1,2";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn f32_and_the_conversions_answer_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(F32));
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        const fs = [0, -0, 1.5, -2.5, 3.5, 0.1, 1e30, -1e-30, NaN, Infinity, -Infinity, 2147483648, -2147483649, 4294967296, 9.3e18, -9.3e18];
        const out = [];
        for (let round = 0; round < 3; round++) {
            out.push(fs.map(a => e.ff(a, 2.5)).join(':'), fs.map(a => e.ops(a, -1)).join(':'), fs.map(a => e.ops(a, 1)).join(':'));
            out.push(fs.map(a => e.cmp(a, 1.5)).join(':'), e.cmp(NaN, NaN), fs.map(a => e.conv(a, -7, -9007199254740993n)).join(':'));
            out.push(fs.map(a => e.bits(a)).join(':'), e.frombits(0x7fc00001), e.frombits(-1082130432), fs.map(a => e.sat(a, a)).join(':'));
            for (const f of ['t32s', 't32u', 't64s', 't64u', 't32sf']) out.push(fs.map(a => t(() => e[f](a))).join(':'));
            out.push(e.memo(16, 2.25), e.memo(32, -1), t(() => e.memo(65534, 1)));
            out.push([[1, -0], [-1, 0], [NaN, -1], [-0, 1]].map(([a, b]) => Object.is(e.dsign(a, b), -0) ? '-0' : e.dsign(a, b)).join(':'));
        }
        out.join()";
    let want = "0:0:4.25:-7.083333492279053:9.916666984558105:0.28333333134651184:2.8333334515256847e+30:-2.833333342318051e-30:NaN:Infinity:-Infinity:6084536832:-6084536832:12169073664:26350000668814606000:-26350000668814606000,-1:-1:1.2752550840377808:-10.081138610839844:6.629171371459961:-0.21622776985168457:3.000000196258126e+30:-2:NaN:NaN:NaN:6442404864:-6442497536:12884836352:27900002001699734000:-27900002001699734000,1:1:5.72474479675293:-4.918861389160156:12.370828628540039:2.4162278175354004:3.000000196258126e+30:0:NaN:NaN:NaN:6442497536:-6442404864:12884967424:27900002001699734000:-27900002001699734000,22:22:49:22:42:22:42:22:2:42:22:42:22:42:42:22,2,18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:1.000000015065895e+30:18428729679495037000:NaN:Infinity:-Infinity:18428729681642520000:18428729677347553000:18428729683790004000:27728729980224406000:9128729378765668000,0:-2147483648:1069547520:-1071644672:1080033280:1036831949:1900671690:-1918746016:2143289344:2139095040:-8388608:1325400064:-822083584:1333788672:1593905213:-553578435,NaN,-1,0:0:6:-6:18:0:-9223372028264841222:0:0:-9223372028264841222:9223372032559808512:12884901886:-6442450945:21474836477:-9070115801245024260:9223372032559808512,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:-2147483649:4294967296:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:RuntimeError:4294967296:-9146743772980183040:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError,9.6875,-1.8333332538604736,RuntimeError,-1:1:NaN:0,0:0:4.25:-7.083333492279053:9.916666984558105:0.28333333134651184:2.8333334515256847e+30:-2.833333342318051e-30:NaN:Infinity:-Infinity:6084536832:-6084536832:12169073664:26350000668814606000:-26350000668814606000,-1:-1:1.2752550840377808:-10.081138610839844:6.629171371459961:-0.21622776985168457:3.000000196258126e+30:-2:NaN:NaN:NaN:6442404864:-6442497536:12884836352:27900002001699734000:-27900002001699734000,1:1:5.72474479675293:-4.918861389160156:12.370828628540039:2.4162278175354004:3.000000196258126e+30:0:NaN:NaN:NaN:6442497536:-6442404864:12884967424:27900002001699734000:-27900002001699734000,22:22:49:22:42:22:42:22:2:42:22:42:22:42:42:22,2,18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:1.000000015065895e+30:18428729679495037000:NaN:Infinity:-Infinity:18428729681642520000:18428729677347553000:18428729683790004000:27728729980224406000:9128729378765668000,0:-2147483648:1069547520:-1071644672:1080033280:1036831949:1900671690:-1918746016:2143289344:2139095040:-8388608:1325400064:-822083584:1333788672:1593905213:-553578435,NaN,-1,0:0:6:-6:18:0:-9223372028264841222:0:0:-9223372028264841222:9223372032559808512:12884901886:-6442450945:21474836477:-9070115801245024260:9223372032559808512,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:-2147483649:4294967296:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:RuntimeError:4294967296:-9146743772980183040:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError,12.916666984558105,-2.6666665077209473,RuntimeError,-1:1:NaN:0,0:0:4.25:-7.083333492279053:9.916666984558105:0.28333333134651184:2.8333334515256847e+30:-2.833333342318051e-30:NaN:Infinity:-Infinity:6084536832:-6084536832:12169073664:26350000668814606000:-26350000668814606000,-1:-1:1.2752550840377808:-10.081138610839844:6.629171371459961:-0.21622776985168457:3.000000196258126e+30:-2:NaN:NaN:NaN:6442404864:-6442497536:12884836352:27900002001699734000:-27900002001699734000,1:1:5.72474479675293:-4.918861389160156:12.370828628540039:2.4162278175354004:3.000000196258126e+30:0:NaN:NaN:NaN:6442497536:-6442404864:12884967424:27900002001699734000:-27900002001699734000,22:22:49:22:42:22:42:22:2:42:22:42:22:42:42:22,2,18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:18428729679495037000:1.000000015065895e+30:18428729679495037000:NaN:Infinity:-Infinity:18428729681642520000:18428729677347553000:18428729683790004000:27728729980224406000:9128729378765668000,0:-2147483648:1069547520:-1071644672:1080033280:1036831949:1900671690:-1918746016:2143289344:2139095040:-8388608:1325400064:-822083584:1333788672:1593905213:-553578435,NaN,-1,0:0:6:-6:18:0:-9223372028264841222:0:0:-9223372028264841222:9223372032559808512:12884901886:-6442450945:21474836477:-9070115801245024260:9223372032559808512,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:-2147483649:4294967296:RuntimeError:RuntimeError,0:0:1:RuntimeError:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:2147483648:RuntimeError:4294967296:-9146743772980183040:RuntimeError,0:0:1:-2:3:0:RuntimeError:0:RuntimeError:RuntimeError:RuntimeError:RuntimeError:-2147483648:RuntimeError:RuntimeError:RuntimeError,16.14583396911621,-3.5,RuntimeError,-1:1:NaN:0";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn vectors_answer_as_the_baseline_does() {
    let mut engine = engine();
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(V128));
        const m = new Uint8Array(e.mem.buffer);
        for (let i = 0; i < 4096; i++) m[i] = (i * 37 + 11) & 255;
        const words = (at, n) => Array.from(new Int32Array(e.mem.buffer, at, n)).join(':');
        const out = [];
        for (let round = 0; round < 4; round++) {
            e.kern(0, 1024, 3000, 50);
            out.push(words(3000, 12), e.lane(100), e.lane(213));
            e.sel(400, 0); e.sel(500, 7);
            out.push(words(464, 4), words(564, 4));
            for (const k of [0, 3, 9, 17, 33]) { e.shifts(1200, k); out.push(words(1280, 12)); }
        }
        out.join()";
    let want = "0:3602712:0:5111022:0:-154030969:2052403211:2057448697:250201247:0:0:0,-437918235,-1869574001,-1703587797:772400319:-1029867437:1446055143,-1097239473:1378683107:-423519113:2052403211,-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689,-44502001:264963713:39713044:-187692154:1445790680:-221667208:-1754381032:873128376:-356147077:2119775247:317573283:-1501471689,-655408:4128794:655332:-2949074:-1958676992:-1301799424:-611236352:45641216:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:1089863680:1746796544:-1857683456:-1200750592:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:-712294154:-55416802:635146566:1292023918:-356147077:2119775247:317573283:-1501471689,0:5459296:0:6417089:0:-154030969:2052403211:2058754764:250201247:0:0:0,-437918235,-1869574001,-1703587797:772400319:-1029867437:1446055143,-1097239473:1378683107:-423519113:2052403211,-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689,-44502001:264963713:39713044:-187692154:1445790680:-221667208:-1754381032:873128376:-356147077:2119775247:317573283:-1501471689,-655408:4128794:655332:-2949074:-1958676992:-1301799424:-611236352:45641216:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:1089863680:1746796544:-1857683456:-1200750592:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:-712294154:-55416802:635146566:1292023918:-356147077:2119775247:317573283:-1501471689,0:5459296:0:6417089:0:-154030969:2052403211:2058754764:250201247:0:0:0,-437918235,-1869574001,-1703587797:772400319:-1029867437:1446055143,-1097239473:1378683107:-423519113:2052403211,-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689,-44502001:264963713:39713044:-187692154:1445790680:-221667208:-1754381032:873128376:-356147077:2119775247:317573283:-1501471689,-655408:4128794:655332:-2949074:-1958676992:-1301799424:-611236352:45641216:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:1089863680:1746796544:-1857683456:-1200750592:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:-712294154:-55416802:635146566:1292023918:-356147077:2119775247:317573283:-1501471689,0:5459296:0:6417089:0:-154030969:2052403211:2058754764:250201247:0:0:0,-437918235,-1869574001,-1703587797:772400319:-1029867437:1446055143,-1097239473:1378683107:-423519113:2052403211,-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689:-356147077:2119775247:317573283:-1501471689,-44502001:264963713:39713044:-187692154:1445790680:-221667208:-1754381032:873128376:-356147077:2119775247:317573283:-1501471689,-655408:4128794:655332:-2949074:-1958676992:-1301799424:-611236352:45641216:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:1089863680:1746796544:-1857683456:-1200750592:-356147077:2119775247:317573283:-1501471689,-178073539:1059854855:158786641:-750768613:-712294154:-55416802:635146566:1292023918:-356147077:2119775247:317573283:-1501471689";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn rotations_and_shuffles_answer_as_d8_does() {
    let mut engine = engine();
    let source = r"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(V128));
        const m = new Uint8Array(e.mem.buffer);
        const words = (at, n) => Array.from(new Int32Array(e.mem.buffer, at, n)).join(':');
        const out = [];
        for (let round = 0; round < 4; round++) {
            for (let i = 0; i < 32; i++) m[2048 + i] = (i * 73 + 29 + round * 101) & 255;
            for (let k = 0; k < 50; k++) e.rot(2048);
            out.push(words(2048 + 128, 64));
        }
        out.join()";
    let want = "-1330605936:1888522416:-1867468656:-1871671152:-1332703120:-1869565776:-1330605936:1888522384:-245445574:967251075:-2115019574:-935877358:-1975387985:1713183955:-762756873:-1369086949:1641862026:-1541436682:-428598318:680791930:-122722787:1089973861:-122722787:1089973861:1089973861:1679544969:-796442891:-190094823:1888522416:-1330605936:1888522416:-1330605936:483625537:1089973861:1679544969:-2009074003:-1975444269:1713240239:-762747877:-1369095945:1065922038:1672270106:-2016348866:-1410066078:-1376370808:-786799700:-180451376:425896948:-130062675:476285649:1082633973:1688982041:-2009074003:-1402791215:1089973861:1679544969:-796442891:-190094823:-2009074003:-1402791215:-1035844928:-1027456447:-796442891:-190094823,-1863282544:-1330605936:-1869549424:-1867468656:-258961232:-1332703088:-1863282544:-1330605936:-1171679483:41017164:1253582741:-1828687907:-274309868:-880639688:938386780:332056960:-1197393681:-93990580:1021935671:2129286593:1561643906:-1520692278:1561643906:-1520692278:-1520692278:-914343954:904700762:1494271870:-1330605936:-1863282544:-1330605936:-1863282544:-2126975066:-1520692278:-914343954:-307995886:-274300616:-880648940:938396032:332047708:-1527967141:-938396033:-332047709:274300615:307995885:914343953:1520692277:2126975065:1571080978:-2117537994:-1511255206:-921684098:-307995886:298352438:-1520692278:-914343954:904700762:1494271870:-307995886:298352438:-1027456448:1136804418:904700762:1494271870,-1867468656:-1871646576:-1869565776:-1869582192:-1330605936:1894813840:-1867468656:-1871671152:-2064490033:-851793897:360902750:1573599398:1410056825:820504221:-1672279359:2016358117:251043156:1086072723:-2097224292:-986665961:-1032245017:180451375:-1032245017:180451375:180451375:786799699:-1705965377:-1099617053:-1871646576:-1867468656:-1871646576:-1867468656:-425896949:180451375:786799699:1376370807:1410066077:820494969:-1672270107:2016348865:156399552:762747876:1369095944:1975444268:2009074002:-1679544970:-1089973862:-483625538:-1039585161:-433236837:173111487:779459811:1376370807:1982719131:180451375:786799699:-1705965377:-1099617053:1376370807:1982719131:1103348288:1120059970:-1705965377:-1099617053,-1869549456:-1867468656:-1332702992:-1869565776:-1863290736:-1330605936:-1869549424:-1867468624:1337797272:-1778027808:-565331159:647234416:-1183832098:-1790162174:28864294:-577465526:1422590649:-1761444375:-640464383:461828717:668898636:1864818068:668898636:1864818068:1864818068:-1823866440:-4821724:601526600:-1867468656:-1869549456:-1867468656:-1869549456:1258469744:1864818068:-1823866440:-1217518116:-1183823102:-1790171170:28873546:-577474778:1857543205:-1831141303:-1224792979:-635221871:-601526601:4821723:611170047:1217518115:661558748:1267906816:1874255140:-1814429368:-1217518116:-611170048:1864818068:-1823866440:-4821724:601526600:-1217518116:-611170048:1120059968:1111736770:-4821724:601526600";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn references_structs_and_arrays_answer_as_d8_does() {
    let source = r#"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(GC));
        const out = [];
        for (let round = 0; round < 6; round++) {
            let head = null;
            for (let i = 1; i <= 300; i++) head = i % 7 ? e.new_node(i, head) : e.new_sub(i, head, i / 4);
            out.push(e.sum_list(head));
            e.bump_list(head, round + 1);
            out.push(e.sum_list(head), e.count_subs(head), e.extra_or(head, -1), e.extra_or(e.new_node(5, null), -1));
            out.push(e.relink(head, e.new_node(4242 + round, null), 2000), e.sum_list(head) % 100000);
            out.push(String(e.tag_of(head)), e.val_of(head), e.same(head, head), e.same(head, null), e.same(null, null));
            out.push(e.val_of(e.nn(head)), e.val_of(e.pick(head, e.new_node(9, null), round & 1)));
            e.set_g(head); out.push(e.same(e.get_g(), head)); e.set_g(null); out.push(e.get_g() === null);
            out.push(e.mix(round, head, 0.5, e.new_node(3, null)), e.mix(1, null, 1.5, head));
            out.push(e.norm(e.new_vec(1.5, 2)), e.any_is_struct(head), e.any_is_struct(e.new_vec(0, 0)));
            const a = e.new_ints(100 + round);
            e.fill_ints(a, round + 3);
            out.push(e.sum_ints(a), e.int_at(a, 7));
            const b = e.new_bytes(16);
            out.push(e.bytes(b, 3, 200), e.bytes(b, 4, 77), e.bytes(b, 5, -1));
            const r = e.new_refs(8);
            e.put(r, 2, head); e.put(r, 3, e.new_node(77, null));
            out.push(e.val_of(e.get(r, 2)), e.val_of(e.get(r, 3)), e.get(r, 4) === null);
            out.push(String(e.long_sum(e.new_longs(10 + round))));
            out.push(e.i31(-5), e.i31(0x7fffffff), e.i31(0x40000000));
            for (const [what, f] of [["null", () => e.val_of(null)], ["oob", () => e.int_at(a, 1000)], ["nullarr", () => e.int_at(null, 0)],
                                     ["cast", () => e.cast_sub(head)], ["nn", () => e.nn(null)], ["i31", () => e.i31_null()]]) {
                try { f(); out.push(what + ":no"); } catch (x) { out.push(what + ":" + (x instanceof WebAssembly.RuntimeError)); }
            }
            out.push(e.cast_sub(e.new_sub(1, null, 2.25)));
            let applied = 0;
            for (let i = 0; i < 50; i++) applied += e.apply(1, i, round) * 3 + e.apply(i & 1, i, 7);
            out.push(applied);
            try { e.apply_null(); out.push("call_ref:no"); } catch (x) { out.push("call_ref:" + (x instanceof WebAssembly.RuntimeError)); }
        }
        out.join()"#;
    let want = "45150,45450,42300,-1,-1,4242,4543,900,301,1,0,1,301,9,1,true,304.5,303.5,3.605551242828369,1,1,14850,21,-55800,77077,-745,301,77,true,48867183450,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,4900,call_ref:true,45150,45750,42300,-1,-1,4243,4545,900,302,1,0,1,302,302,1,true,306.5,304.5,3.605551242828369,1,1,20200,28,-55800,77077,-745,302,77,true,53753901795,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,5050,call_ref:true,45150,46050,42300,-1,-1,4244,4547,900,303,1,0,1,303,9,1,true,308.5,305.5,3.605551242828369,1,1,25755,35,-55800,77077,-745,303,77,true,58640620140,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,5200,call_ref:true,45150,46350,42300,-1,-1,4245,4549,900,304,1,0,1,304,304,1,true,310.5,306.5,3.605551242828369,1,1,31518,42,-55800,77077,-745,304,77,true,63527338485,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,5350,call_ref:true,45150,46650,42300,-1,-1,4246,4551,900,305,1,0,1,305,9,1,true,312.5,307.5,3.605551242828369,1,1,37492,49,-55800,77077,-745,305,77,true,68414056830,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,5500,call_ref:true,45150,46950,42300,-1,-1,4247,4553,900,306,1,0,1,306,306,1,true,314.5,308.5,3.605551242828369,1,1,43680,56,-55800,77077,-745,306,77,true,73300775175,2147483638,2147483646,0,null:true,oob:true,nullarr:true,cast:true,nn:true,i31:true,2.25,5650,call_ref:true";
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(run(&mut engine, source), want, "collecting every {every}");
    }
}

#[test]
fn a_cells_handle_read_for_its_address_answers_as_d8_does() {
    let source = r#"
        const e = new WebAssembly.Instance(new WebAssembly.Module(HANDLES)).exports;
        const out = [];
        for (let round = 0; round < 3; round++) {
            const c = e.mk(3, null), b = e.mkm(2, c, 7), a = e.mk(1, b);
            let long = null; for (let i = 1; i <= 100; i++) long = (i % 3) ? e.mk(i, long) : e.mkm(i, long, -i);
            out.push(e.third(a), e.next_null(a), e.next_null(c), e.next_extra(a), e.next_is_m(a), e.next_is_m(b), e.next_is_m(c), e.next(a) === b, e.next(c) === null, e.sum(a), e.sum(long));
            for (const [what, f] of [["third", () => e.third(b)], ["castnull", () => e.next_extra(c)], ["castm", () => e.next_null(b)]]) {
                try { f(); out.push(what + ":no"); } catch (x) { out.push(what + ":" + (x instanceof WebAssembly.RuntimeError)); }
            }
            out.push(e.low_halves(0x100000007n), e.low_halves(5n), e.low_halves(-1n));
            out.push(e.same_next(a, a), e.same_next(a, c), e.same_next(c, c), e.same_next(c, a));
            out.push(e.guarded(null, 50), e.guarded(e.pair(5, c), 50), e.sum_after(a), e.sum_after(long), e.sum_after(c));
        }
        out.join()"#;
    let want = ["3,0,1,7,1,0,0,true,true,6,5050,third:true,castnull:true,castm:true,709,509,-91,1,0,3,2,0,150,5,4950,0"; 3].join(",");
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(run(&mut engine, source), want, "collecting every {every}");
    }
}

#[test]
fn lifted_null_checks_and_reads_trap_where_the_loop_would() {
    let source = r#"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(GC));
        const out = [];
        const a = e.new_ints(50);
        e.fill_ints(a, 3);
        const box = e.new_box(a, 5);
        const empty = e.new_box(null, 0);
        const trap = f => { try { f(); return "no"; } catch (x) { return String(x instanceof WebAssembly.RuntimeError); } };
        for (let round = 0; round < 6; round++) {
            let s = 0;
            for (let i = 0; i < 200; i++) s += e.find(box, (i % 60) * 3) + e.below(null, 0) + e.below(box, i & 7);
            out.push(s, trap(() => e.find(null, 3)), trap(() => e.find(empty, 3)), trap(() => e.below(null, 1)));
            const fresh = e.new_box(a, round);
            out.push(e.reread(fresh, 7 + round), e.count_up(fresh, 40 + round));
            let x = 0;
            const sub = e.new_sub(1, null, 0.25 + round);
            for (let i = 0; i < 200; i++) x += e.extras(sub, i & 3) + e.extras(null, 0) + e.extras(e.new_node(1, null), 0);
            out.push(x, trap(() => e.extras(e.new_node(1, null), 2)), trap(() => e.extras(null, 1)));
        }
        out.join()"#;
    let want = "8865,true,true,true,7,40,75,true,true,8865,true,true,true,1008,41,375,true,true,8865,true,true,true,2009,42,675,true,true,8865,true,true,true,3010,43,975,true,true,8865,true,true,true,4011,44,1275,true,true,8865,true,true,true,5012,45,1575,true,true";
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(run(&mut engine, source), want, "collecting every {every}");
    }
}

#[test]
fn casts_to_every_depth_of_a_deep_chain() {
    let mut engine = engine();
    let source = r#"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(GC));
        const out = [];
        for (let round = 0; round < 40; round++) {
            const masks = [];
            for (let n = 0; n <= 10; n++) masks.push(e.depths(e.new_deep(n)));
            masks.push(e.depths(null), e.depths(5));
            out.push(masks.join(":"));
        }
        new Set(out).size + " " + out[0]"#;
    assert_eq!(run(&mut engine, source), "1 1:3:7:15:31:63:127:255:511:1023:7:0:0");
}

#[test]
fn float_lanes_and_replaced_lanes_answer_as_d8_does() {
    let mut engine = engine();
    let source = "
        const e = new WebAssembly.Instance(new WebAssembly.Module(LANES)).exports;
        const out = [];
        for (let round = 0; round < 3; round++) {
            e.fsplat(1.5 + round, 0); e.dsplat(-2.25 * round, 16);
            out.push(Array.from(new Float32Array(e.mem.buffer, 0, 4)).join(':'), Array.from(new Float64Array(e.mem.buffer, 16, 2)).join(':'));
            const f = new Float32Array(e.mem.buffer, 64, 4); f.set([1.5, -2, 3.25, 4 + round]);
            out.push(e.fext(64));
            const d = new Float64Array(e.mem.buffer, 96, 2); d.set([10.5, 0.25 * round]);
            out.push(e.dext(96));
            const b = new Uint8Array(e.mem.buffer, 256, 16); for (let i = 0; i < 16; i++) b[i] = i * 13 + round;
            e.repl(256, 0x12345678 + round, 0x123456789abcdefn, 7.75, -0.5 - round);
            out.push(Array.from(new Uint8Array(e.mem.buffer, 256 + 16, 96)).join('.'));
        }
        out.join()";
    assert_eq!(run(&mut engine, source), "1.5:1.5:1.5:1.5,0:0,12.5,10.5,0.13.26.39.52.120.78.91.104.117.130.143.156.169.182.195.0.13.26.39.52.65.120.86.104.117.130.143.156.169.182.195.0.13.26.39.52.65.78.91.120.86.52.18.156.169.182.195.0.13.26.39.52.65.78.91.239.205.171.137.103.69.35.1.0.13.26.39.0.0.248.64.104.117.130.143.156.169.182.195.0.0.0.0.0.0.224.191.104.117.130.143.156.169.182.195,2.5:2.5:2.5:2.5,-2.25:-2.25,15.75,10.25,1.14.27.40.53.121.79.92.105.118.131.144.157.170.183.196.1.14.27.40.53.66.121.86.105.118.131.144.157.170.183.196.1.14.27.40.53.66.79.92.121.86.52.18.157.170.183.196.1.14.27.40.53.66.79.92.239.205.171.137.103.69.35.1.1.14.27.40.0.0.248.64.105.118.131.144.157.170.183.196.0.0.0.0.0.0.248.191.105.118.131.144.157.170.183.196,3.5:3.5:3.5:3.5,-4.5:-4.5,19,10,2.15.28.41.54.122.80.93.106.119.132.145.158.171.184.197.2.15.28.41.54.67.122.86.106.119.132.145.158.171.184.197.2.15.28.41.54.67.80.93.122.86.52.18.158.171.184.197.2.15.28.41.54.67.80.93.239.205.171.137.103.69.35.1.2.15.28.41.0.0.248.64.106.119.132.145.158.171.184.197.0.0.0.0.0.0.4.192.106.119.132.145.158.171.184.197");
}

#[test]
fn whole_vector_integers_and_bit_select_answer_as_d8_does() {
    let mut engine = engine();
    let source = "
        const m = new WebAssembly.Instance(new WebAssembly.Module(REDUCE)).exports;
        const out = [];
        for (const [a, b] of [[0, 0], [0, 1], [1, 0], [-1, -1], [0x80, 0x7f], [0x8000, -1], [0x80000000, 1], [0x12345678, 0]])
            out.push([m.any(a, b), m.all8(a, b), m.all16(a, b), m.all32(a, b), m.mask8(a, b), m.mask16(a, b), m.mask32(a, b), m.sel(a, b, 0x0f0f00ff)].join(':'));
        for (const [a, b] of [[0n, 0n], [1n, 0n], [-1n, 5n], [0x8000000000000000n, -1n]]) out.push(m.all64(a, b) + ':' + m.mask64(a, b));
        out.join()";
    assert_eq!(run(&mut engine, source), "0:0:0:0:0:0:0:0,1:0:0:0:0:0:0:0,1:0:0:0:0:0:0:1,1:1:1:1:65535:255:15:-1,1:1:1:1:57343:0:0:128,1:0:1:1:8192:255:4:-252641536,1:0:0:1:0:0:11:0,1:0:0:0:0:0:0:33816696,0:0,0:0,1:1,1:3");
}

#[test]
fn exceptions_are_caught_as_d8_catches_them() {
    let mut engine = engine();
    let source = r#"
        const imports = { js: { boom: (k) => { if (k > 0) throw new Error("js " + k); return k * 3; } } };
        const e = new WebAssembly.Instance(new WebAssembly.Module(EXCEPTIONS), imports).exports;
        const l = new WebAssembly.Instance(new WebAssembly.Module(LEGACY_EXCEPTIONS), imports).exports;
        const out = [];
        for (let round = 0; round < 3; round++) {
            for (let k = 0; k < 5; k++) { try { out.push(e.catch(k)); } catch (x) { out.push(x.constructor.name); } }
            for (let k = 0; k < 4; k++) { try { out.push(e.rethrow(k)); } catch (x) { out.push(x instanceof WebAssembly.Exception); } }
            for (let k = -1; k < 2; k++) { try { out.push(e.fromjs(k)); } catch (x) { out.push(x.message); } }
            for (let k = 3; k < 6; k++) { try { out.push(e.trap(k)); } catch (x) { out.push(x.constructor.name); } }
            out.push(e.loop(10 + round));
            for (let k = 0; k < 4; k++) for (const f of ["catch", "rethrow", "delegate", "js"]) { try { out.push(l[f](k)); } catch (x) { out.push(x.constructor.name); } }
        }
        out.join()"#;
    let once = "115,24.5,-1,-1,RuntimeError,-5,true,4886718346,true,-3,0,-42,-7,RuntimeError,105,";
    let legacy = ",0,0,0,0,2011,11,1,-100,-2,-9,2,-100,6,6,6,-100";
    assert_eq!(run(&mut engine, source), format!("{once}45{legacy},{once}55{legacy},{once}66{legacy}"));
}

#[test]
fn callees_written_out_in_place_answer_and_trap_as_d8_does() {
    let mut engine = engine();
    let source = r#"
        const e = new WebAssembly.Instance(new WebAssembly.Module(INLINE)).exports;
        const out = [];
        for (let k = 0; k < 30; k++) out.push(e.sum(200 + k));
        for (let k = 0; k < 2000; k++) e.trap(k & 7);
        let alive = 0; for (let k = 0; k < 2000; k++) alive += e.maybe_die(k & 63);
        out.push(alive);
        const frames = (x) => x.stack.split("\n").filter(line => line.includes("wasm-function")).map(line => line.trim().replace(/wasm:\/\/wasm\/[0-9a-f]+:/, "")).join(" | ");
        for (const f of [() => e.trap(13), () => e.null(), () => e.oob(70000), () => e.maybe_die(99)]) {
            try { f(); out.push("no"); } catch (x) { out.push(x.constructor.name + ": " + frames(x)); }
        }
        out.join("\n")"#;
    assert_eq!(run(&mut engine, source), "59716\n60309\n60907\n61510\n62118\n62731\n63349\n63972\n64600\n65217\n65839\n66466\n67098\n67735\n68377\n69024\n69676\n70317\n70963\n71614\n72270\n72931\n73597\n74268\n74944\n75609\n76279\n76954\n77634\n78319\n125232\nRuntimeError: at boom (wasm-function[3]:0x94) | at wasm-function[9]:0x110\nRuntimeError: at get (wasm-function[0]:0x6e) | at wasm-function[10]:0x11a\nRuntimeError: at load (wasm-function[4]:0x9f) | at wasm-function[11]:0x121\nRuntimeError: at die (wasm-function[7]:0xf5) | at wasm-function[8]:0x103");
}

#[test]
fn array_loops_trap_exactly_where_they_step_outside() {
    let mut engine = engine();
    let source = r#"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(BOUNDS));
        const out = [];
        const a = e.make(50), b = e.make(10);
        for (let round = 0; round < 30; round++) {
            out.push(e.below(a), e.from(a, round % 5));
            for (const [what, f] of [["upto", () => e.upto(a)], ["neg", () => e.from(a, -1 - round)], ["other", () => e.other(a, b)], ["upton", () => e.upton(a, 51)], ["null", () => e.below(null)]]) {
                try { out.push(what + ":" + f()); } catch (x) { out.push(what + ":" + (x instanceof WebAssembly.RuntimeError)); }
            }
        }
        out.slice(-14).join()"#;
    let want = "3725,3713,upto:true,neg:true,other:true,upton:true,null:true,3725,3703,upto:true,neg:true,other:true,upton:true,null:true";
    assert_eq!(run(&mut engine, source), want);
}

#[test]
fn arrays_made_in_line_hold_what_the_engine_would_put_there() {
    let source = r"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(ARRAYS));
        const out = [];
        for (let round = 0; round < 40; round++) {
            const n = [0, 1, 7, 8, 9, 63, 64, 65, 999, 1000, 1001, 2500][round % 12];
            out.push(e.made(n, round * 37 - 300), e.known(round - 20), e.fixed(round * 1001 - 7));
        }
        out.slice(-36).join()";
    let want = "28449863412291,1011028,173804.75,209160612667581.75,1012031,179764.75,222651104964192,1013034,185724.75,236459424841168.75,1014037,191684.75,3792954344336568,1015040,197644.75,3955664885359250,1016043,203604.75,4118693254218042.5,1017046,209564.75,10683731164314376,1018049,215524.75,0,1019052,221484.75,4591320046092.25,1020055,227444.75,33251636853928.5,1021058,233404.75,39273181011670,1022061,239876.75";
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(run(&mut engine, source), want, "collecting every {every}");
    }
}

#[test]
fn a_copy_of_nothing_checks_both_arrays_in_the_order_d8_does() {
    // The destination's null, then its range, then the source's null and range, each index at most
    // the length, read as unsigned.
    let source = r"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(ARRAYS));
        const t = (f) => { try { return String(f()); } catch (x) { return x.message; } };
        let out = [];
        for (let round = 0; round < 300; round++) {
            out = [[0, 10, 10], [0, 11, 0], [0, 0, 11], [1, 11, 0], [2, 11, 0], [2, 0, 11], [3, 0, 0], [0, -1, 0], [0, 0, -1], [2, 0, 0]]
                .map(([nulls, to, from]) => t(() => e.nothing(nulls, to, from)));
        }
        out.join('|')";
    let (range, null) = ("array element access out of bounds", "dereferencing a null pointer");
    let want = ["1", range, range, null, range, null, null, range, range, null].join("|");
    assert_eq!(run(&mut engine(), source), want);
}

#[test]
fn array_copies_answer_as_d8_does() {
    let source = r"
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(ARRAYS));
        let out = [];
        for (let round = 0; round < 40; round++) {
            out = [[10, 2, 0, 5, 0], [10, 0, 3, 6, 0], [10, 4, 11, 5, 1], [10, 5, 5, 0, 0], [300, 1, 0, 299, 0], [300, 0, 1, 299, 0], [300, 7, 280, 293, 1]]
                .map(([n, to, from, count, other]) => e.copied(n, to, from, count, other));
            try { e.copied(10, 6, 0, 5, 0); } catch (x) { out.push(x.constructor.name); }
        }
        out.join()";
    for every in [0, 97] {
        let mut engine = engine();
        engine.stress_gc(every);
        assert_eq!(run(&mut engine, source), "335,448,630,385,8999901,9089900,21363356,RuntimeError", "collecting every {every}");
    }
}
