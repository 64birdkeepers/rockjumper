// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The backend's entry points, a graph compiled and the thunks made.

use super::lower::{Compiled, Runtime};
use super::thunks::AsyncBody;
use super::{convention, lower, thunks};

use crate::Refusal;
use crate::opt::graph::Graph;

/// The machine this process runs on.
///
/// arm64 on targets without a backend, such as `wasm32`, which compile nothing.
#[cfg(not(target_arch = "x86_64"))]
pub(super) type Host = crate::native::machine_arm64::Arm64;
#[cfg(target_arch = "x86_64")]
pub(super) type Host = crate::native::machine_x64::X64;

/// How many arguments a runtime call passes, the engine included, eight on both machines.
///
/// Those without a register go on the stack.
pub(crate) const RUNTIME_REGISTERS: usize = 8;

/// How many integer and float parameters an optimized WebAssembly body takes, all in registers.
pub const WASM_PARAMS: (usize, usize) = (
    <Host as convention::Convention>::WASM_INT_ARGS.len(),
    <Host as convention::Convention>::WASM_FLOAT_ARGS.len(),
);

/// The [`Enter`](thunks::Enter) thunk for this machine.
///
/// It throws through `stack_overflow` where its arguments would pass the stack limit.
#[must_use]
pub fn enter_thunk(stack_overflow: usize) -> Option<Vec<u8>> {
    thunks::enter::<Host>(stack_overflow)
}

/// The loop running reactions without leaving compiled code ([`Jobs`](thunks::Jobs)).
///
/// It asks `next` for each handler, tells `done` its answer, and prefetches `ahead` jobs ahead.
#[must_use]
pub fn jobs_thunk(
    next: usize,
    done: usize,
    resumed: usize,
    functions: usize,
    ahead: u32,
) -> Option<Vec<u8>> {
    thunks::jobs::<Host>(next, done, resumed, functions, ahead)
}

/// How many jobs ahead the jobs thunk prefetches, zero for none.
pub const JOBS_AHEAD: u32 = 16;

/// The way into calling anything that is no compiled function.
///
/// Bound functions and `Function.prototype.call` (at `function_call`) are taken apart, bytecode is
/// entered, and the rest tail-calls `fallback`.
#[must_use]
pub fn bound_call_thunk(
    functions: usize,
    function_call: usize,
    fallback: usize,
) -> Option<Vec<u8>> {
    thunks::bound_call::<Host>(functions, function_call, fallback)
}

/// An adapter from the convention into a [`Called`](thunks::Called) function at `target`.
#[must_use]
pub fn adapter_thunk(target: usize) -> Option<Vec<u8>> {
    thunks::adapter::<Host>(target)
}

/// The way into an async function that never awaits, its body at `body`.
///
/// [`AsyncBegin`](thunks::AsyncBegin) at `begin` makes the promise and
/// [`AsyncEnd`](thunks::AsyncEnd) at `end` settles it.
#[must_use]
pub fn async_plain_thunk(
    body: usize,
    begin: usize,
    end: usize,
    stack_overflow: usize,
) -> Option<Vec<u8>> {
    thunks::async_plain::<Host>(body, begin, end, stack_overflow)
}

/// The way into an async function that awaits, resuming through `dispatcher`.
///
/// [`AsyncCallBegin`](thunks::AsyncCallBegin) at `begin` makes the generator and
/// [`AsyncCallEnd`](thunks::AsyncCallEnd) at `end` finishes it.
#[must_use]
pub fn async_call_thunk(
    dispatcher: usize,
    begin: usize,
    end: usize,
    stack_overflow: usize,
    functions: usize,
    interpreter: usize,
    body: Option<AsyncBody>,
) -> Option<Vec<u8>> {
    thunks::async_call::<Host>(
        dispatcher,
        begin,
        end,
        stack_overflow,
        functions,
        interpreter,
        body,
    )
}

/// The deopt thunk, calling a [`Deoptimize`](thunks::Deoptimize) function at `target`.
#[must_use]
pub fn deopt_thunk(target: usize) -> Option<Vec<u8>> {
    thunks::deopt(target)
}

/// Optimizes a graph the engine built and compiles it for this machine.
///
/// # Errors
/// A verifier fault, or an op the lowering does not support.
pub fn compile(graph: &mut Graph, runtime: &Runtime) -> Result<Compiled, Refusal> {
    Ok(compile_graph(graph, runtime)?)
}

fn compile_graph(graph: &mut Graph, runtime: &Runtime) -> Result<Compiled, String> {
    graph.tier.check_graph(graph.nodes.len(), graph.locals)?;
    crate::opt::optimize(graph)?;
    let before = graph.nodes.len();
    let mut clock = std::time::Instant::now();
    let owned: Result<_, String> = (|| {
        let owners = crate::opt::ownership::complete(graph)?;
        if graph.nodes.len() != before {
            graph.verify(true)?;
        }
        graph.tier.check_graph(graph.nodes.len(), graph.locals)?;
        Ok(owners)
    })();
    crate::opt::lap(&mut clock, "new: ownership");
    let owners = owned?;
    if graph.printed {
        graph.print("optimized and owned, where it was compiled");
    }
    lower::lower_with_owners::<Host>(graph, runtime, owners)
}

#[cfg(test)]
const _: () = {
    const fn sendable<T: Send + 'static>() {}
    sendable::<Graph>();
    sendable::<Compiled>();
    sendable::<Runtime>();
};
