// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The optimizing WebAssembly tier weighing callees by the baseline's counts.
//!
//! Under `ROCKJUMPER_WASM_OPT=tier` with a small budget, every body runs its baseline code first,
//! counting calls, before the tier inlines what the counts say. A binary of its own, since the
//! switches are read once per process.
#![expect(
    unsafe_code,
    reason = "the switches are set before any engine of this binary reads the environment"
)]

/// Every test of this binary sets the same switches before it makes an engine.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn configure() {
    // SAFETY: the same values from every test, before any engine reads them.
    unsafe {
        std::env::set_var("ROCKJUMPER_WASM_OPT", "tier");
        std::env::set_var("ROCKJUMPER_WASM_TIERING_BUDGET", "200");
        std::env::set_var("ROCKJUMPER_WASM_INLINE", "1");
        std::env::set_var("ROCKJUMPER_JIT_SYNC", "1");
    }
}

include!("wasm_opt/cases.rs");

/// Targets of a call through a table, `data/wasm-opt-speculate.wat`.
const SPECULATE: &[u8] = include_bytes!("data/wasm-opt-speculate.wasm");

#[test]
fn a_call_through_a_table_written_out_for_its_targets_answers_as_the_call() {
    let mut engine = engine();
    let buffer = engine.new_array_buffer(SPECULATE.to_vec());
    let global = engine.global_object();
    let key = engine.key("SPECULATE");
    engine
        .define_own_property(global, key, Property::data(buffer, Attributes::DEFAULT))
        .expect("the bytes");
    let source = "
        const { exports: e } = new WebAssembly.Instance(new WebAssembly.Module(SPECULATE));
        const fs = [x => 2 * x, x => x * x, x => -x];
        const want = (slot, x) => (fs[slot](x) + x + 1) | 0;
        const t = (f) => { try { return String(f()); } catch (x) { return x.constructor.name; } };
        let wrong = 0;
        for (let i = 0; i < 2000; i++) {
            if (e.one(0, i) !== want(0, i)) wrong++;
            if (e.two(i & 1, i) !== want(i & 1, i)) wrong++;
        }
        const out = [wrong, e.one(0, 7), e.two(1, 7), e.two(2, 5), t(() => e.two(3, 1)), t(() => e.two(9, 1))];
        e.set(0, 1);
        out.push(e.one(0, 3), e.one(0, 4), e.two(0, 4));
        e.set(0, 2);
        out.push(e.one(0, 5), t(() => e.one(3, 1)), t(() => e.one(-1, 1)));
        e.set(0, 3);
        out.push(t(() => e.one(0, 1)));
        out.join()";
    let want =
        "0,22,57,1,RuntimeError,RuntimeError,13,21,21,1,RuntimeError,RuntimeError,RuntimeError";
    assert_eq!(run(&mut engine, source), want);
}
