// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where compiled bodies live, and what they call back into.
//!
//! A body is compiled at its first call, since a wasm body gathers no feedback. Generated code
//! calls back through `#[rockjumper_jit::jit_abi]` shims taking the context, from which they reach
//! the engine, sound because `run` touches nothing until the body returns.

use std::rc::Rc;

use smallvec::SmallVec;

use crate::engine::Engine;

use super::compile::{self, Compiled, VmCtx, trap};
use super::runtime::Trap;
use super::types::ValType;

/// How many calls before a body is worth compiling, one.
///
/// A wasm body is typed before it runs, so there is nothing to learn by watching it, and a `main`
/// with a loop would never grow hot by calls.
const HOT: u32 = 1;

/// How many words a shim call passes without the frame reaching for the heap.
const SCRATCH: usize = 32;

/// A short row of words that is on the stack until it is not.
///
/// Zeroing a full array on every wasm call would be most of the call's cost.
type Words<const N: usize> = SmallVec<[u64; N]>;

/// How wide a signature can be before its slots go on the heap instead.
///
/// Only parameters and results cross there, compiled code keeping locals in registers.
const INLINE_SLOTS: usize = 16;

/// Where compiled wasm must stop going down the machine stack.
///
/// JavaScript's limit while it runs, one stack, one limit, else the engine's budget below this
/// entry. A budget rather than a depth, since frames differ in size.
fn stack_floor(engine: &Engine, here: usize) -> usize {
    if engine.native_depth > 0 && engine.stack_floor != 0 {
        return engine.stack_floor;
    }
    crate::os::stack_floor(here, engine.stack_budget)
}

/// What the tier holds for one function in the store.
///
/// All a crossing from outside needs, so starting a compiled body is a lookup and a call.
#[derive(Debug, Default)]
pub(crate) struct Entry {
    /// How often it has been called.
    pub calls: u32,
    /// Its machine code, `None` when this tier refuses it, held to keep `way_in`'s memory mapped.
    pub code: Option<Rc<Compiled>>,
    /// Where to start it, with the parameters in an array. Null until there is machine code.
    pub(crate) way_in: *const u8,
    /// How many words it answers with, and the context of the instance it runs in.
    pub results: u32,
    pub context: *mut VmCtx,
    /// Whether compiling it has already been tried and refused.
    pub refused: bool,
    /// Whether a table slot or `call_ref` cache was told where its code is.
    pub pointed: bool,
}

/// Whether a direct call is repointed when its callee gets new code (`compile::repoint`).
///
/// On x86-64 under Rosetta 2 repointing retranslates every touched page, so there a call is direct
/// only to code that stays ([`SETTLED`]).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(super) const DIRECT_FOLLOWS: bool = cfg!(target_arch = "aarch64");

/// The `Compiled::placed` bit marking the optimizing tier's code, above any address.
pub(super) const SETTLED: u64 = 1 << 63;

/// `ROCKJUMPER_WASM_TRACE_TIER`, read once rather than at every body placed.
pub(crate) fn tracing_tier() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switches::env("ROCKJUMPER_WASM_TRACE_TIER").is_some())
}

/// Whether to count what the interpreter runs, see `note_interpreted`.
pub(crate) fn counting() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switches::env("ROCKJUMPER_WASM_COUNT_INTERPRETED").is_some())
}

thread_local! {
    static INTERPRETED: std::cell::RefCell<std::collections::HashMap<u32, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// One more frame of this body run by the interpreter.
pub(crate) fn note_interpreted(body: u32) {
    if !counting() {
        return;
    }
    INTERPRETED.with(|held| *held.borrow_mut().entry(body).or_insert(0) += 1);
}

/// The bodies the interpreter ran most, for `--dump-counters`.
#[must_use]
pub(crate) fn interpreted() -> Vec<(u32, u64)> {
    let mut found: Vec<(u32, u64)> =
        INTERPRETED.with(|held| held.borrow().iter().map(|(&a, &b)| (a, b)).collect());
    found.sort_unstable_by_key(|&(_, times)| std::cmp::Reverse(times));
    found.truncate(12);
    found
}

/// `ROCKJUMPER_WASM_COUNT_CALLS`, counting what compiled code asks the engine for.
///
/// Each out-of-line GC instruction ([`wasm_gc`]) by name and each handed-over call ([`hand_over`])
/// by callee, for `--dump-counters`.
pub(crate) fn counting_calls() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switches::env("ROCKJUMPER_WASM_COUNT_CALLS").is_some())
}

thread_local! {
    static CALLS: std::cell::RefCell<std::collections::HashMap<String, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn note_call(what: String) {
    CALLS.with(|held| *held.borrow_mut().entry(what).or_insert(0) += 1);
}

/// What [`counting_calls`] counted, the most first.
#[must_use]
pub(crate) fn calls_counted() -> Vec<(String, u64)> {
    let mut found: Vec<(String, u64)> = CALLS.with(|held| {
        held.borrow()
            .iter()
            .map(|(what, &times)| (what.clone(), times))
            .collect()
    });
    found.sort_unstable_by_key(|(_, times)| std::cmp::Reverse(*times));
    found.truncate(24);
    found
}

/// Turns a status from compiled code back into the trap it stands for.
fn trap_of(status: u32) -> Trap {
    match status {
        trap::STACK_OVERFLOW => Trap::StackOverflow,
        trap::OUT_OF_BOUNDS => Trap::OutOfBounds,
        trap::DIVIDE_BY_ZERO => Trap::DivideByZero,
        trap::REMAINDER_BY_ZERO => Trap::RemainderByZero,
        trap::OVERFLOW => Trap::IntegerOverflow,
        trap::INVALID_CONVERSION => Trap::InvalidConversion,
        trap::UNALIGNED => Trap::Unaligned,
        trap::NULL_REFERENCE => Trap::NullReference,
        trap::CAST_FAILURE => Trap::CastFailure,
        trap::ARRAY_OUT_OF_BOUNDS => Trap::ArrayOutOfBounds,
        _ => Trap::Unreachable,
    }
}

/// Runs a function's machine code, if it has any and the tier is willing.
///
/// The parameters are the caller's interpreter words and the results go where it says. `None` means
/// the interpreter runs. The frame's slots stay on this stack where they fit.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn run_into(
    engine: &mut Engine,
    func: u32,
    args: &[u64],
    out: &mut [u64],
) -> Option<Result<usize, Trap>> {
    // Everything this needs out of the store, in one borrow rather than five, and a crossing into
    // wasm is a thing an emscripten program does on every allocation it makes.
    let marker = 0u8;
    // Where this frame is. The machine's stack grows downwards on every target this runs on, so a
    // frame further in has a smaller address than the one that started the run.
    let here = std::ptr::from_ref(&marker) as usize;
    let (way_in, result_count, context, floor) = {
        let runtime = engine.wasm_mut();
        let (way_in, results, context) = match runtime.tier.get(func as usize) {
            Some(entry) if !entry.way_in.is_null() => {
                (entry.way_in, entry.results as usize, entry.context)
            }
            // A body already refused is not asked about again, since the interpreter asks at every
            // call.
            Some(entry) if entry.refused => return None,
            _ => (std::ptr::null(), 0, std::ptr::null_mut()),
        };
        let floor = runtime.tier_floor;
        (way_in, results, context, floor)
    };
    if !way_in.is_null() && floor == 0 {
        let settled = stack_floor(engine, here);
        engine.wasm_mut().tier_floor = settled;
    }
    let (way_in, result_count, context) = if way_in.is_null() {
        prepare(engine, func)?;
        let runtime = engine.wasm_mut();
        let entry = runtime.tier.get(func as usize)?;
        if entry.way_in.is_null() {
            return None;
        }
        let held = (entry.way_in, entry.results as usize, entry.context);
        if runtime.tier_floor == 0 {
            let settled = stack_floor(engine, here);
            engine.wasm_mut().tier_floor = settled;
        }
        held
    } else {
        (way_in, result_count, context)
    };
    if floor != 0 && here < floor {
        return Some(Err(overflowed(engine, func)));
    }

    // What crosses the boundary, which is all the slots are for. The words a call inside the body
    // hands over are on the body's own frame, so there is nothing to reserve for them here.
    let needed = args.len().max(result_count);
    let mut slots: Words<INLINE_SLOTS> = SmallVec::from_slice(args);
    slots.resize(needed, 0);

    let settled = if floor == 0 {
        stack_floor(engine, here)
    } else {
        floor
    };
    // The collector reads compiled frames from the outermost entry down (`heap::stack`), the caller
    // holding the arguments.
    let outermost = engine.compiled_stack_top == 0;
    if outermost {
        engine.compiled_stack_top = here;
    }
    let status = {
        // SAFETY: the context is in a box the instance owns, and nothing moves it.
        unsafe {
            (*context).engine = std::ptr::from_mut(engine).cast();
            (*context).floor = settled;
        }
        // SAFETY: the pointer is a function this process generated, with this signature. The slots
        // hold the body's parameters and have room for its results. And `engine` is not touched
        // again until the body has returned.
        let entry: rockjumper_jit::jit_fn!(fn(*mut VmCtx, *mut u64) -> u32) =
            unsafe { std::mem::transmute(way_in) };
        entry(context, slots.as_mut_ptr())
    };

    if floor == 0 {
        engine.wasm_mut().tier_floor = 0;
    }
    if outermost {
        engine.compiled_stack_top = 0;
    }
    Some(if status == compile::OK {
        let count = result_count.min(out.len());
        out[..count].copy_from_slice(&slots[..count]);
        Ok(count)
    } else {
        Err(failure(engine, status))
    })
}

/// What compiled JavaScript enters an exported function's body by (`Op::CallWasm`).
///
/// The instance's context, the function's entry table cell, which the optimizing tier rewrites, the
/// store's running count, and the signature, `i32`s and `f64`s only.
#[derive(Clone, Debug)]
pub(crate) struct Direct {
    pub context: u64,
    pub entry: u64,
    pub running: u64,
    pub params: Vec<ValType>,
    pub result: Option<ValType>,
}

/// [`Direct`] for `function`, an exported store function whose body has machine code.
pub(crate) fn direct_of(
    engine: &Engine,
    function: crate::heap::object::ObjectId,
) -> Option<Direct> {
    let func =
        crate::builtins::wasm::exported_index(engine, crate::value::Value::object(function.raw()))?;
    let store = engine.wasm.as_deref()?;
    let held = store.funcs.get(func as usize)?;
    let super::runtime::FuncKind::Wasm { instance, .. } = held.kind else {
        return None;
    };
    let shape = held.crossing;
    let plain = |kind: ValType| matches!(kind, ValType::I32 | ValType::F64);
    let params = &shape.params[..shape.count as usize];
    if !shape.usable || !params.iter().all(|&kind| plain(kind)) || !shape.result.is_none_or(plain) {
        return None;
    }
    let instance = store.instances.get(instance as usize)?;
    let cell = instance.entries.get(held.index as usize)?;
    if cell.is_null() {
        return None;
    }
    Some(Direct {
        context: std::ptr::from_ref(&*instance.context) as u64,
        entry: std::ptr::from_ref(cell) as u64,
        running: std::ptr::from_ref(&store.running) as u64,
        params: params.to_vec(),
        result: shape.result,
    })
}

/// The trap for no stack left to start `func` on, it the innermost frame.
#[cold]
#[inline(never)]
fn overflowed(engine: &mut Engine, func: u32) -> Trap {
    if let Some(place) = super::runtime::WasmPlace::entry(engine, func) {
        place.trapped_here(engine);
    }
    Trap::StackOverflow
}

/// What a compiled body that stopped early stopped for, kept out of line and cold.
#[cold]
#[inline(never)]
pub(crate) fn failure(engine: &mut Engine, status: u32) -> Trap {
    match status {
        // A loop's head saw the host's request to stop, the program ends here, wasm and all, as a
        // termination and not as anything a handler could catch.
        trap::TERMINATED => Trap::Host(engine.begin_termination()),
        trap::IN_SHIM => engine
            .wasm_mut()
            .tier_trap
            .take()
            .unwrap_or(Trap::Unreachable),
        _ => trap_of(status),
    }
}

/// The deepest a trap's frames are written down, `Error.stackTraceLimit` at its largest.
const DEEPEST: usize = 1000;

/// The compiled frames one run is in, innermost first.
///
/// Each frame starts with the convention's record, caller's frame then return address, walked until
/// an address the backend's sites table does not name.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn walk(
    backend: Option<&compile::Backend>,
    exit: compile::Exit,
) -> Vec<super::runtime::WasmPlace> {
    let mut places = Vec::new();
    let Some(backend) = backend else {
        return places;
    };
    let (mut pc, mut fp) = (exit.pc, exit.fp);
    while places.len() < DEEPEST && fp != 0 && fp.is_multiple_of(8) {
        let found = backend.places_of(pc);
        if found.is_empty() {
            break;
        }
        places.extend(found);
        // SAFETY: `fp` is the frame of the body `pc` is in, which is running, it is out calling the
        // engine, or its trap's way out is, so its frame record is there to read.
        unsafe {
            let record = fp as *const usize;
            pc = *record.add(1);
            fp = *record;
        }
    }
    places
}

/// Writes down the compiled frames of `exit`'s run for the error a trap becomes.
fn record(engine: &mut Engine, exit: compile::Exit, fresh: bool) {
    let below = engine.frames.len();
    let runtime = engine.wasm_mut();
    let places = walk(runtime.backend.as_deref(), exit);
    match &mut runtime.trapped {
        Some(trapped) if !fresh && trapped.below == below => trapped.frames.extend(places),
        _ => {
            runtime.trapped = Some(super::runtime::Trapped {
                below,
                frames: places,
            });
        }
    }
}

/// What a body of `length` instructions may spend in baseline code.
///
/// [`BUDGET`] for a small body, for a large one what [`BUDGET_CALLS`] calls of it spend, at most
/// [`SPENT_MOST`] per step. `ROCKJUMPER_WASM_TIERING_BUDGET=n` (`--wasm-tiering-budget`) sets one
/// budget for every body.
pub(crate) fn budget_of(length: usize) -> i32 {
    static FLAT: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    FLAT.get_or_init(|| {
        crate::switches::env_text("ROCKJUMPER_WASM_TIERING_BUDGET")
            .ok()
            .and_then(|held| held.parse().ok())
    })
    .unwrap_or_else(|| BUDGET.max(BUDGET_CALLS * length.min(SPENT_MOST as usize) as i32))
}

/// The budget of a small body.
const BUDGET: i32 = 100_000;
/// How many calls of itself a large body's budget lasts for.
const BUDGET_CALLS: i32 = 73;
/// The most one call or loop round takes off a budget, as an immediate.
pub(crate) const SPENT_MOST: u32 = 4095;

/// Hands a body that spent its budget to the optimizing tier, for every instance.
///
/// The call under way finishes in the kept old code. A refused body keeps its code.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_tier_up(context: *mut VmCtx, body: u32) {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    tier_up(engine, instance, body);
}

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn tier_up(engine: &mut Engine, instance: u32, body: u32) {
    // What the pool finished meanwhile goes in first, this body's code among it, perhaps.
    engine.jit_take_answers();
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let at = body as usize;
    module.budgets[at].set(i32::MAX);
    if module
        .tiered
        .borrow()
        .get(at)
        .and_then(Option::as_ref)
        .is_some_and(|held| held.optimized)
    {
        return;
    }
    // Still compiling, asked again after a fraction of the budget.
    let again = budget_of(module.codes[at].ops.len()) / 8;
    if module.tiering[at].get() {
        module.budgets[at].set(again);
        return;
    }
    // Asked again later, with more counted by then, where the pool has enough waiting.
    if engine.jit_wasm_busy() {
        module.budgets[at].set(again);
        return;
    }
    // The graph is built where it is compiled, from the module's lowered form and the plan the
    // body's counts make here, on the engine's thread.
    let code = &module.codes[at];
    let plan = super::build::planned(code, &module, body);
    let lowered = std::sync::Arc::clone(&module.lowered);
    let build = move || super::build::graph(&lowered.codes[at], &lowered, &shims(), body, plan);
    match engine.jit_submit_wasm(instance, body, Box::new(build)) {
        Ok(()) => {
            module.tiering[at].set(true);
            module.hot[at].store(true, std::sync::atomic::Ordering::Relaxed);
            module.budgets[at].set(again);
        }
        Err(build) => {
            let made = build().and_then(|mut graph| {
                Ok(rockjumper_jit::backend::compile(
                    &mut graph,
                    &rockjumper_jit::backend::Runtime::default(),
                )?)
            });
            finish(
                engine,
                &module,
                body,
                made.map(|made| super::build::made_of(code, &module, made)),
            );
        }
    }
}

/// No code generator, nothing tiers up (`wasm32`).
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn tier_up(_: &mut Engine, _: u32, _: u32) {}

/// No code generator, no answer to install.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn install(
    _: &mut Engine,
    _: u32,
    _: u32,
    _: Result<rockjumper_jit::backend::Compiled, String>,
) {
}

/// Installs the pool's answer for a body if its module still waits.
///
/// See [`Engine::jit_take_answers`].
///
/// [`Engine::jit_take_answers`]: crate::Engine::jit_take_answers
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) fn install(
    engine: &mut Engine,
    instance: u32,
    body: u32,
    compiled: Result<rockjumper_jit::backend::Compiled, String>,
) {
    let Some(module) = engine
        .wasm()
        .instances
        .get(instance as usize)
        .map(|held| Rc::clone(&held.module))
    else {
        return;
    };
    if !module
        .tiering
        .get(body as usize)
        .is_some_and(|held| held.replace(false))
    {
        return;
    }
    let made =
        compiled.map(|made| super::build::made_of(&module.codes[body as usize], &module, made));
    finish(engine, &module, body, made);
}

/// Places a body's optimized code and makes every instance, entry and table slot run it.
///
/// The baseline code is kept, since a frame of it may be running.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn finish(
    engine: &mut Engine,
    module: &Rc<super::runtime::Compiled>,
    body: u32,
    made: Result<super::emit::Made, String>,
) {
    let runtime = engine.wasm_mut();
    let placed = made.and_then(|made| match runtime.backend.as_mut() {
        Some(backend) => compile::place_optimized(backend, module, body, made),
        None => Err("no code generator".into()),
    });
    if tracing_tier() {
        match &placed {
            Ok(_) => eprintln!(
                "wasm tier: body {body} optimized ({} instructions)",
                module.codes[body as usize].ops.len()
            ),
            Err(why) => eprintln!("wasm tier: body {body} not optimized: {why}"),
        }
    }
    // A body the tier could not take is asked nothing more, the compile it was given an eighth of
    // the budget for came back refused, and it asked again every eighth after.
    module.hot[body as usize].store(placed.is_ok(), std::sync::atomic::Ordering::Relaxed);
    let Ok(code) = placed else {
        module.budgets[body as usize].set(i32::MAX);
        return;
    };
    let code = Rc::new(code);
    if let Some(old) = module
        .tiered
        .borrow_mut()
        .get_mut(body as usize)
        .and_then(|held| held.replace(Rc::clone(&code)))
    {
        runtime.retired.push(old);
    }
    module.placed[body as usize].store(
        code.native() as u64 | SETTLED,
        std::sync::atomic::Ordering::Relaxed,
    );
    let at = (module.imported_funcs() + body) as usize;
    let funcs: Vec<u32> = runtime
        .instances
        .iter()
        .filter(|held| Rc::ptr_eq(&held.module, module))
        .map(|held| held.funcs[at])
        .collect();
    let mut replaced: Vec<*const u8> = Vec::new();
    let mut pointed = false;
    for &func in &funcs {
        if let Some(entry) = runtime.tier.get_mut(func as usize)
            && let Some(old) = entry.code.as_ref()
        {
            // Every instance ran the module's one code before, each old address once, or the scan
            // of the caches below compared each entry to it once for every instance.
            if !replaced.contains(&old.native()) {
                replaced.push(old.native());
            }
            pointed |= entry.pointed;
            entry.code = Some(Rc::clone(&code));
            entry.way_in = code.way_in();
        }
        publish(runtime, func, code.native());
    }
    compile::repoint(module, at as u32, code.native());
    if !pointed {
        return;
    }
    // A `call_ref` site that calls the old code by its cache calls the new, it never misses again
    // to learn it.
    for instance in runtime
        .instances
        .iter_mut()
        .filter(|held| Rc::ptr_eq(&held.module, module))
    {
        for cached in instance
            .call_cache
            .iter_mut()
            .filter(|cached| replaced.contains(&cached.code))
        {
            cached.code = code.native();
        }
    }
    // The slots that name it, from the index of where each function sits, made the first time it is
    // asked after a table changed.
    let mut index = runtime
        .table_slots
        .take()
        .unwrap_or_else(|| slots_by_function(&runtime.tables));
    for func in &funcs {
        for &(table, at) in index.get(func).map_or(&[][..], |held| held.as_slice()) {
            if let Some(slot) = runtime.tables[table as usize].entries.get_mut(at as usize)
                && slot.func == *func
                && !slot.code.is_null()
            {
                slot.code = code.native();
            }
        }
    }
    runtime.table_slots = Some(std::mem::take(&mut index));
}

/// Where each function sits in the tables, every slot naming one, filled or not.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn slots_by_function(tables: &[super::runtime::Table]) -> super::runtime::TableSlots {
    let named = || {
        tables.iter().enumerate().flat_map(|(table, held)| {
            held.entries
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.func != u32::MAX)
                .map(move |(at, slot)| (slot.func, (table as u32, at as u32)))
        })
    };
    // Room for every slot before the first goes in, or the map would move again and again as it
    // fills.
    let mut slots = super::runtime::TableSlots::with_capacity_and_hasher(
        named().count(),
        rustc_hash::FxBuildHasher,
    );
    for (func, place) in named() {
        slots.entry(func).or_default().push(place);
    }
    slots
}

/// A trap's way out, the frames it is in, written down while they are.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_trapped(context: *mut VmCtx) {
    // SAFETY: as `engine_of`. The way out wrote the exit just before.
    let (engine, exit) = unsafe { (engine_of(context), (*context).exit) };
    record(engine, exit, true);
}

/// Tells the instance that owns a function where its machine code is.
///
/// Only the owner, since a direct call carries the caller's context. Importers call through the
/// shim, which changes instance.
fn publish(runtime: &mut super::runtime::Runtime, func: u32, entry: *const u8) {
    let super::runtime::FuncKind::Wasm {
        ref module,
        body,
        instance,
    } = runtime.funcs[func as usize].kind
    else {
        return;
    };
    let at = (module.imported_funcs() + body) as usize;
    let Some(held) = runtime.instances.get_mut(instance as usize) else {
        return;
    };
    debug_assert_eq!(
        held.funcs.get(at),
        Some(&func),
        "a body's own index names it"
    );
    if let Some(slot) = held.entries.get_mut(at) {
        *slot = entry;
    }
    cross(runtime, func);
}

/// Makes other instances' calls of `func` direct, where `func` has code.
///
/// Each importer's entry becomes a crossing (`compile::crossing`) with the callee's context. An
/// importer whose slot no longer names `func` is left alone.
pub(super) fn cross(runtime: &mut super::runtime::Runtime, func: u32) {
    let Some(importers) = runtime.importers.get(&func).cloned() else {
        return;
    };
    let Some(stub) = crossing_into(runtime, func) else {
        return;
    };
    for (importer, slot) in importers {
        if let Some(held) = runtime.instances.get_mut(importer as usize)
            && held.funcs.get(slot as usize) == Some(&func)
            && let Some(entry) = held.entries.get_mut(slot as usize)
        {
            *entry = stub;
        }
    }
}

/// The crossing into `func` from any other instance, made the first time, where `func` has code.
///
/// It reads the callee's entry at each call, so it follows the callee's later code, and it goes
/// with the function ([`super::collect`]).
fn crossing_into(runtime: &mut super::runtime::Runtime, func: u32) -> Option<*const u8> {
    let super::runtime::FuncKind::Wasm {
        ref module,
        body,
        instance,
    } = runtime.funcs[func as usize].kind
    else {
        return None;
    };
    let at = module.imported_funcs() + body;
    let params = module.codes[body as usize].signature.params.clone();
    let callee = runtime.instances.get_mut(instance as usize)?;
    if callee
        .entries
        .get(at as usize)
        .is_none_or(|entry| entry.is_null())
    {
        return None;
    }
    let context = std::ptr::from_mut(&mut *callee.context) as usize;
    match runtime.crossings.get(&func) {
        Some(&(stub, made_for, entry, _)) if made_for == context && entry == at => Some(stub),
        _ => {
            let backend = runtime.backend.as_mut()?;
            let (stub, len) = compile::crossing(backend, context, at, &params)?;
            runtime.crossings.insert(func, (stub, context, at, len));
            Some(stub)
        }
    }
}

/// The body behind a store function, when it is one this engine compiled.
fn body_of(engine: &Engine, func: u32) -> Option<&super::instr::Code> {
    match &engine.wasm().funcs[func as usize].kind {
        super::runtime::FuncKind::Wasm { module, body, .. } => Some(&module.codes[*body as usize]),
        super::runtime::FuncKind::Host { .. } => None,
    }
}

/// Counts a call, and compiles the body when it has been called enough.
///
/// Never inlined, it runs once per body and `run_into` runs once per call, and folding a compiler
/// invocation into the path a crossing takes cost that path a fifth of its time.
#[cold]
#[inline(never)]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
fn prepare(engine: &mut Engine, func: u32) -> Option<Rc<Compiled>> {
    {
        let runtime = engine.wasm_mut();
        if runtime.tier.len() <= func as usize {
            runtime.tier.resize_with(func as usize + 1, Entry::default);
        }
        let entry = &mut runtime.tier[func as usize];
        if let Some(code) = &entry.code {
            return Some(Rc::clone(code));
        }
        // A refused body, or a machine with no code generator, is asked nothing more.
        if entry.refused || runtime.no_tier {
            return None;
        }
        entry.calls += 1;
        if entry.calls < HOT {
            return None;
        }
        // `ROCKJUMPER_WASM_CODES=lo-hi[,lo-hi]` (`--wasm-codes`) compiles only those bodies, for
        // bisecting.
        if !allowed(func) {
            entry.refused = true;
            return None;
        }
    }
    let (module, body) = match &engine.wasm().funcs[func as usize].kind {
        super::runtime::FuncKind::Wasm { module, body, .. } => (Rc::clone(module), *body),
        // A host function, an import, JavaScript the module calls, has no body to compile, and is
        // asked once, every call of one crosses here.
        super::runtime::FuncKind::Host { .. } => {
            engine.wasm_mut().tier[func as usize].refused = true;
            return None;
        }
    };
    // Another instance of the module made it already.
    let cached = module.tiered.borrow().get(body as usize).cloned().flatten();
    let shims = shims();
    let made = if let Some(code) = cached {
        Some(code)
    } else {
        let runtime = engine.wasm_mut();
        if runtime.backend.is_none() {
            // A machine with no code generator carries on interpreting, and is asked once.
            runtime.backend = compile::Backend::new(runtime.tier_up).map(Box::new);
            if runtime.backend.is_none() {
                runtime.no_tier = true;
                return None;
            }
        }
        let backend = runtime.backend.as_mut().expect("just made");
        let made = compile::compile(backend, &module, &module.codes[body as usize], body, &shims)
            .map(Rc::new);
        if let Some(code) = &made {
            let mut tiered = module.tiered.borrow_mut();
            if tiered.len() <= body as usize {
                tiered.resize(module.codes.len(), None);
            }
            tiered[body as usize] = Some(Rc::clone(code));
            let settled = if code.optimized { SETTLED } else { 0 };
            module.placed[body as usize].store(
                code.native() as u64 | settled,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        made
    };
    // `ROCKJUMPER_WASM_TRACE_TIER=1` says what was compiled and what was refused, which is the only way
    // to see that a body the program spends its time in is being interpreted.
    if tracing_tier() {
        match compile::refusal(&module.codes[body as usize]) {
            Some(why) if made.is_none() => eprintln!("wasm tier: body {body} refused: {why}"),
            _ if made.is_none() => eprintln!("wasm tier: body {body} refused: the translation"),
            _ => eprintln!("wasm tier: body {body} compiled"),
        }
    }
    let runtime = engine.wasm_mut();
    if let Some(held) = made {
        let (way_in, native) = (held.way_in(), held.native());
        // The words its results come back in, a reference one.
        let results =
            module.codes[body as usize].num_results + module.codes[body as usize].ref_results;
        let super::runtime::FuncKind::Wasm { instance, .. } = runtime.funcs[func as usize].kind
        else {
            return None;
        };
        let context = std::ptr::from_mut(&mut *runtime.instances[instance as usize].context);
        let entry = &mut runtime.tier[func as usize];
        entry.code = Some(Rc::clone(&held));
        entry.way_in = way_in;
        entry.results = results;
        entry.context = context;
        runtime.compiled_bodies += 1;
        publish(runtime, func, native);
        Some(held)
    } else {
        runtime.tier[func as usize].refused = true;
        None
    }
}

/// `lo-hi[,lo-hi]`, a single body standing for its own range, the bodies a diagnostic switch names.
pub(super) fn ranges(text: &str) -> Vec<(u32, u32)> {
    text.split(',')
        .filter_map(|range| {
            let (lo, hi) = range
                .trim()
                .split_once('-')
                .unwrap_or_else(|| (range.trim(), range.trim()));
            Some((lo.parse().ok()?, hi.parse().ok()?))
        })
        .collect()
}

/// Whether `ROCKJUMPER_WASM_CODES` lets this function take machine code, unset, every one may.
fn allowed(func: u32) -> bool {
    static RANGES: std::sync::OnceLock<Option<Vec<(u32, u32)>>> = std::sync::OnceLock::new();
    let ranges = RANGES.get_or_init(|| {
        let text = crate::switches::env_text("ROCKJUMPER_WASM_CODES").ok()?;
        Some(ranges(&text))
    });
    match ranges {
        None => true,
        Some(ranges) => ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&func)),
    }
}

/// Where each shim is, for the module that calls them.
pub(super) fn shims() -> compile::Shims {
    compile::Shims {
        call: wasm_call as *const u8,
        call_indirect: wasm_call_indirect as *const u8,
        call_ref: wasm_call_ref as *const u8,
        resolve: wasm_resolve as *const u8,
        catch: wasm_catch as *const u8,
        gc: wasm_gc as *const u8,
        array_copy: wasm_array_copy as *const u8,
        refill: wasm_refill as *const u8,
        cast_test: wasm_cast_test as *const u8,
        cast_value: wasm_cast_value as *const u8,
        ref_func: wasm_ref_func as *const u8,
        throw: wasm_throw as *const u8,
        throw_ref: wasm_throw_ref as *const u8,
        rethrow: wasm_rethrow as *const u8,
        throw_at: wasm_throw_at as *const u8,
        catch_values: wasm_catch_values as *const u8,
        memory_grow: wasm_memory_grow as *const u8,
        memory_size: wasm_memory_size as *const u8,
        memory_fill: wasm_memory_fill as *const u8,
        memory_copy: wasm_memory_copy as *const u8,
        memory_wait: wasm_memory_wait as *const u8,
        memory_notify: wasm_memory_notify as *const u8,
        trapped: wasm_trapped as *const u8,
        tier_up: wasm_tier_up as *const u8,
    }
}

/// The engine a context points at.
///
/// # Safety
/// The context is one this module built, and the engine it names is not otherwise borrowed for as
/// long as the compiled body that was given it is running.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn engine_of<'a>(context: *mut VmCtx) -> &'a mut Engine {
    // SAFETY: the caller's contract.
    unsafe { &mut *(*context).engine.cast::<Engine>() }
}

/// Records why a shim could not finish, with a trap's frames.
fn note(engine: &mut Engine, context: *mut VmCtx, trouble: Trap) -> u32 {
    if !matches!(trouble, Trap::Host(_)) {
        // SAFETY: as `engine_of`. The call to the shim wrote the exit just before.
        record(engine, unsafe { (*context).exit }, true);
    }
    engine.wasm_mut().tier_trap = Some(trouble);
    trap::IN_SHIM
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_call(context: *mut VmCtx, func: u32, argc: u32, words: *mut u64) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let target = engine.wasm().instances[instance as usize].funcs[func as usize];
    hand_over(engine, context, target, argc, words)
}

/// Where a `call_indirect` is about to go, when compiled code can jump there itself.
///
/// Null sends the caller to the shim below, which raises whatever trap is owed, so only one path
/// decides.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_resolve(context: *mut VmCtx, kind: u32, table: u32, element: u32) -> *const u8 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let Ok(target) =
        super::runtime::resolve_indirect(engine, instance, table, u64::from(element), kind)
    else {
        return std::ptr::null();
    };
    let super::runtime::FuncKind::Wasm {
        instance: owner, ..
    } = engine.wasm().funcs[target as usize].kind
    else {
        return std::ptr::null();
    };
    if owner != instance {
        // Another instance's function runs with another instance's memory and globals, and the
        // context this body would hand it is its own.
        return std::ptr::null();
    }
    let runtime = engine.wasm();
    let code = match runtime
        .tier
        .get(target as usize)
        .and_then(|entry| entry.code.as_ref())
    {
        Some(code) => code.native(),
        None => match prepare(engine, target) {
            Some(code) => code.native(),
            None => return std::ptr::null(),
        },
    };
    super::runtime::note_dispatch(engine, instance, table, element, target, code);
    code
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_call_indirect(
    context: *mut VmCtx,
    kind: u32,
    table: u32,
    element: u32,
    argc: u32,
    words: *mut u64,
) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let target =
        match super::runtime::resolve_indirect(engine, instance, table, u64::from(element), kind) {
            Ok(target) => target,
            Err(trouble) => return note(engine, context, trouble),
        };
    if counting_calls() {
        note_call("by call_indirect".to_string());
    }
    // Another instance's body goes into the slot with its context, so the next call switches
    // straight.
    if let super::runtime::FuncKind::Wasm {
        instance: owner, ..
    } = engine.wasm().funcs[target as usize].kind
        && owner != instance
    {
        let code = match engine
            .wasm()
            .tier
            .get(target as usize)
            .and_then(|entry| entry.code.as_ref())
        {
            Some(code) => Some(code.native()),
            None => prepare(engine, target).map(|code| code.native()),
        };
        if let Some(code) = code {
            super::runtime::note_dispatch(engine, instance, table, element, target, code);
        }
    }
    hand_over(engine, context, target, argc, words)
}

/// `call_ref`, calling the function a reference names, null trapping.
///
/// A compiled body is told to the site's cache (`site`, `u32::MAX` for none), another instance's
/// as the crossing into it, so the next call switches instance without the engine.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_call_ref(context: *mut VmCtx, callee: u64, argc: u32, words: *mut u64, site: u32) -> u32 {
    // SAFETY: as `engine_of`.
    let engine = unsafe { engine_of(context) };
    let Some(target) = super::runtime::func_of(engine, crate::value::Value::from_bits(callee))
    else {
        return note(engine, context, Trap::NullReference);
    };
    if counting_calls() {
        note_call("by call_ref".to_string());
    }
    let status = hand_over(engine, context, target, argc, words);
    let code = engine
        .wasm()
        .tier
        .get(target as usize)
        .and_then(|entry| Some((entry.code.as_ref()?.native(), entry.context == context)));
    let code = match code {
        Some((code, true)) => Some((code, true)),
        Some((_, false)) => crossing_into(engine.wasm_mut(), target).map(|stub| (stub, false)),
        None => None,
    };
    if site != u32::MAX
        && let Some((code, own)) = code
    {
        let cached = compile::CallCache { callee, code };
        // SAFETY: the instance's caches, one per site of its module, of which this is one, and
        // then the ones by the reference.
        unsafe {
            *(*context).call_cache.add(site as usize) = cached;
            let sites = engine.wasm().instances[(*context).instance as usize]
                .call_cache
                .len()
                - compile::cache::HASHED;
            *(*context)
                .call_cache
                .add(sites + compile::cache::hashed(callee)) = cached;
        }
        // A crossing reads the callee's entry at each call, a new code needs no repointing.
        if own {
            engine.wasm_mut().tier[target as usize].pointed = true;
        }
    }
    status
}

/// Calls one function on behalf of a compiled body, through the scratch words.
///
/// Arguments are copied out first, so results can land in the same words. While the callee runs the
/// calling body's frames are an activation a stack trace sees.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn hand_over(
    engine: &mut Engine,
    context: *mut VmCtx,
    target: u32,
    argc: u32,
    words: *mut u64,
) -> u32 {
    // SAFETY: as `engine_of`. The call to the shim wrote the exit just before.
    let exit = unsafe { (*context).exit };
    if counting_calls() {
        // SAFETY: as above.
        let caller = unsafe { (*context).instance };
        let builtin = engine.wasm().funcs[target as usize].builtin;
        let (host, own, named) = match &engine.wasm().funcs[target as usize].kind {
            super::runtime::FuncKind::Host { callable } => (Some(*callable), false, String::new()),
            // The callee by the module's name for it, and whether this tier has code for it, a call
            // of a body of its own instance that comes here had no entry to jump to.
            super::runtime::FuncKind::Wasm {
                instance,
                module,
                body,
            } => {
                let index = module.imported_funcs() + body;
                let compiled = engine
                    .wasm()
                    .tier
                    .get(target as usize)
                    .is_some_and(|entry| entry.code.is_some());
                let name = module.module.names.funcs.get(&index).map_or_else(
                    || format!("wasm-function[{index}]"),
                    |name| format!("{name} [{index}]"),
                );
                (
                    None,
                    *instance == caller,
                    format!(
                        " `{}`{}",
                        name,
                        if compiled { "" } else { ", not compiled" }
                    ),
                )
            }
        };
        let what = match host {
            Some(_) if builtin >= super::known::FIRST => {
                format!("call known `{}`", super::known::name(builtin))
            }
            Some(_) if builtin != 0 => {
                format!("call builtin `{}`", super::strings::name(builtin - 1))
            }
            Some(callable) if callable.is_object() => {
                let name = engine.name_of_function(crate::heap::object::ObjectId::from_raw(
                    callable.as_handle(),
                ));
                format!("call host `{name}`")
            }
            Some(_) => "call host, no function".to_string(),
            None if own => format!("call wasm, own instance{named}"),
            None => format!("call wasm, another instance{named}"),
        };
        note_call(what);
    }
    let builtin = engine.wasm().funcs[target as usize].builtin;
    if builtin >= super::known::FIRST {
        let mut args = [0; 2];
        for (at, arg) in args.iter_mut().enumerate().take(argc as usize) {
            // SAFETY: the caller's frame holds the call's arguments in its words, `argc` of them.
            *arg = unsafe { *words.add(at) };
        }
        return match super::known::answer(engine, target, builtin, args) {
            Ok(word) => {
                // SAFETY: the first of the caller's words, where it reads the result.
                unsafe { *words = word };
                compile::OK
            }
            Err(trouble) => passed_on(engine, exit, trouble),
        };
    }
    if builtin != 0 {
        return string_words(engine, exit, builtin - 1, words)
            .unwrap_or_else(|| builtin_words(engine, exit, builtin - 1, words));
    }
    if let Some(answered) = host_words(engine, exit, target, words) {
        return answered;
    }
    let below = engine.frames.len();
    let argc = argc as usize;
    // SAFETY: the caller's frame owns these words and said how many there are.
    let given = unsafe { std::slice::from_raw_parts(words, argc) };
    let args: Words<SCRATCH> = SmallVec::from_slice(given);
    let wanted = results_of(engine, target);
    // SAFETY: the same words, which the arguments have been copied out of. The caller reserved as
    // many as the widest call it makes, and a callee's results are never more than that.
    let room = unsafe { std::slice::from_raw_parts_mut(words, wanted) };
    engine
        .wasm_mut()
        .activations
        .push(super::runtime::Activation {
            below,
            sp: crate::trace::stack_position(),
            frames: std::ptr::null(),
            len: 0,
            exit,
            suspendable: false,
        });
    let outcome = super::runtime::call_into(engine, target, &args, room);
    engine.wasm_mut().activations.pop();
    match outcome {
        Ok(_) => compile::OK,
        Err(trouble) => passed_on(engine, exit, trouble),
    }
}

/// The js-string builtins called most, on the words straight, `None` for the rest.
///
/// None of them runs a collection. [`builtin_words`] takes the rest.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn string_words(
    engine: &mut Engine,
    exit: compile::Exit,
    which: u8,
    words: *mut u64,
) -> Option<u32> {
    use super::strings::{CHAR_CODE_AT, CONCAT, EQUALS, LENGTH, TEST};
    use crate::value::Value;
    // SAFETY: the caller's frame holds the call's arguments in its words, as many as the builtin
    // takes.
    let raw = |at: usize| unsafe { *words.add(at) };
    let word = |at: usize| Value::from_bits(raw(at));
    let answered = match which {
        CONCAT => super::strings::concat(engine, word(0), word(1)).map(Value::bits),
        EQUALS => super::strings::equals(engine, word(0), word(1)).map(u64::from),
        LENGTH => super::strings::length(engine, word(0)).map(u64::from),
        CHAR_CODE_AT => super::strings::char_code_at(engine, word(0), raw(1) as u32).map(u64::from),
        TEST => Ok(u64::from(word(0).is_string())),
        _ => return None,
    };
    Some(match answered {
        Ok(answer) => {
            // SAFETY: the first of the caller's words, where it reads the result.
            unsafe { *words = answer };
            compile::OK
        }
        Err(trouble) => passed_on(engine, exit, trouble),
    })
}

/// A js-string builtin called from compiled code on the words straight.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn builtin_words(engine: &mut Engine, exit: compile::Exit, which: u8, words: *mut u64) -> u32 {
    let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
    nums.clear();
    let base = engine.wasm().refs.len();
    for (at, &is_ref) in super::strings::params(which).iter().enumerate() {
        // SAFETY: the caller's frame holds the call's arguments in its words, one each.
        let word = unsafe { *words.add(at) };
        if is_ref {
            engine
                .wasm_mut()
                .refs
                .push(crate::value::Value::from_bits(word));
        } else {
            nums.push(word);
        }
    }
    let answered = match super::strings::call(engine, which, &mut nums) {
        Ok(()) => {
            let word = if super::strings::answers_ref(which) {
                engine
                    .wasm_mut()
                    .refs
                    .pop()
                    .map_or(crate::value::Value::NULL.bits(), crate::value::Value::bits)
            } else {
                nums.pop().unwrap_or(0)
            };
            // SAFETY: the first of the caller's words, where it reads the result.
            unsafe { *words = word };
            compile::OK
        }
        Err(trouble) => passed_on(engine, exit, trouble),
    };
    engine.wasm_mut().refs.truncate(base);
    nums.clear();
    engine.wasm_mut().pool.push(nums);
    answered
}

/// A host import called on the words straight.
///
/// `None` for a suspending import, a signature JavaScript cannot take, or several answers.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn host_words(engine: &mut Engine, exit: compile::Exit, func: u32, words: *mut u64) -> Option<u32> {
    use super::runtime::{FuncKind, HostCall, Init};
    use crate::value::Value;
    let entry = &engine.wasm().funcs[func as usize];
    let FuncKind::Host { callable } = entry.kind else {
        return None;
    };
    let host = entry.host;
    if entry.suspending || !host.usable {
        return None;
    }
    let count = usize::from(host.count);
    let result = entry.signature.results.first().copied();
    // Numbers are values with no engine and nothing to root. A bigint or a reference is made after,
    // each rooted as it is made, since a later one's conversion may collect.
    let mut args = [Value::UNDEFINED; HostCall::MOST];
    let mut later = false;
    for (at, (arg, &kind)) in args
        .iter_mut()
        .zip(host.kinds.iter())
        .enumerate()
        .take(count)
    {
        // SAFETY: the caller's frame holds the call's arguments in its words, one each, in order.
        let word = unsafe { *words.add(at) };
        match kind {
            HostCall::I32 => *arg = Value::int(word as u32 as i32),
            HostCall::F32 => *arg = Value::number(f64::from(f32::from_bits(word as u32))),
            HostCall::F64 => *arg = Value::number(f64::from_bits(word)),
            _ => later = true,
        }
    }
    let guard = later.then(|| engine.root(Value::UNDEFINED));
    if later {
        for (at, arg) in args.iter_mut().enumerate().take(count) {
            if host.kinds[at] != 0 {
                continue;
            }
            let kind = engine.wasm().funcs[func as usize].signature.params[at];
            // SAFETY: as above.
            let word = unsafe { *words.add(at) };
            let value = if kind.is_ref() {
                super::runtime::to_js(engine, kind, 0, Value::from_bits(word))
            } else {
                super::runtime::to_js(engine, kind, word, Value::NULL)
            };
            engine.root(value);
            *arg = value;
        }
    }
    let below = engine.frames.len();
    engine
        .wasm_mut()
        .activations
        .push(super::runtime::Activation {
            below,
            sp: crate::trace::stack_position(),
            frames: std::ptr::null(),
            len: 0,
            exit,
            suspendable: false,
        });
    let outcome = engine.call(callable, Value::UNDEFINED, &args[..count]);
    super::runtime::host_answered(engine, &outcome);
    engine.wasm_mut().activations.pop();
    if let Some(guard) = guard {
        engine.unroot(guard);
    }
    let answered = match (outcome, result) {
        (Ok(_), None) => Ok(()),
        (Ok(value), Some(kind)) => match super::runtime::to_wasm(engine, value, kind) {
            Ok(Init::Num(bits)) => Ok(bits as u64),
            Ok(Init::Ref(value)) => Ok(value.bits()),
            Err(refused) => Err(Trap::Host(refused.into_error(engine))),
        }
        .map(|word| {
            // SAFETY: the first of the caller's words, where it reads the result.
            unsafe { *words = word };
        }),
        (Err(error), _) => Err(Trap::Host(error)),
    };
    Some(match answered {
        Ok(()) => compile::OK,
        Err(trouble) => passed_on(engine, exit, trouble),
    })
}

/// A callee's trap leaving through its calling body, whose frames go under the callee's.
#[cold]
#[inline(never)]
fn passed_on(engine: &mut Engine, exit: compile::Exit, trouble: Trap) -> u32 {
    if !matches!(trouble, Trap::Host(_)) {
        record(engine, exit, false);
    }
    engine.wasm_mut().tier_trap = Some(trouble);
    trap::IN_SHIM
}

/// How many words a function answers with, a reference one.
fn results_of(engine: &Engine, func: u32) -> usize {
    super::runtime::words_of(&engine.wasm().funcs[func as usize].signature.results)
}

// References live on a reference stack in the frame, which the collector scans with the machine
// stack (`heap::stack`).

/// A struct, array, cast or `i31` instruction out of line ([`exec::gc_step`]).
///
/// On the operands the body hands over, references below `refs` and numbers in `words`, counted in
/// `taken` ([`gc::effect`]), answers written back over the first operand.
///
/// [`exec::gc_step`]: super::exec::gc_step
/// [`gc::effect`]: super::gc::effect
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_gc(
    context: *mut VmCtx,
    body: u32,
    pc: u32,
    refs: *mut u64,
    words: *mut u64,
    taken: u32,
) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let code = &module.codes[body as usize];
    let op = code.ops[pc as usize];
    if counting_calls() {
        let name = format!("{op:?}");
        note_call(format!(
            "gc {}",
            name.split(['(', ' ', '{']).next().unwrap_or_default()
        ));
    }
    let (refs_in, words_in) = ((taken & 0xffff) as usize, (taken >> 16) as usize);
    let base = engine.wasm().refs.len();
    // SAFETY: the body's reference stack holds at least the operands the instruction takes, below
    // `refs`, and `words` the numbers, validation counted both.
    unsafe {
        let stack = &mut engine.wasm_mut().refs;
        for k in 0..refs_in {
            stack.push(crate::value::Value::from_bits(*refs.sub(refs_in - k)));
        }
    }
    let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
    nums.clear();
    // SAFETY: as above.
    nums.extend_from_slice(unsafe { std::slice::from_raw_parts(words, words_in) });
    let answer = match super::exec::gc_step(engine, &module, instance, code, op, &mut nums) {
        Ok(()) => {
            let made = &engine.wasm().refs[base..];
            // SAFETY: the instruction leaves no more references than it took, or one where it took
            // none, room the validator counted, and no more numbers than the words hold.
            unsafe {
                let at = refs.sub(refs_in);
                for (k, value) in made.iter().enumerate() {
                    *at.add(k) = value.bits();
                }
                for (k, &word) in nums.iter().enumerate() {
                    *words.add(k) = word;
                }
            }
            compile::OK
        }
        Err(trouble) => note(engine, context, trouble),
    };
    engine.wasm_mut().refs.truncate(base);
    nums.clear();
    engine.wasm_mut().pool.push(nums);
    answer
}

/// `array.copy` straight, [`wasm_gc`]'s convention without the interpreter's step around it.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_array_copy(
    context: *mut VmCtx,
    _body: u32,
    _pc: u32,
    refs: *mut u64,
    words: *mut u64,
    _taken: u32,
) -> u32 {
    // SAFETY: as `engine_of`.
    let engine = unsafe { engine_of(context) };
    if counting_calls() {
        note_call("gc ArrayCopy".into());
    }
    // SAFETY: the destination and the source below `refs`, the destination's index, the source's
    // and the count in `words`, the instruction's operands in order, as for `wasm_gc`.
    let (destination, source, to, from, count) = unsafe {
        (
            crate::value::Value::from_bits(*refs.sub(2)),
            crate::value::Value::from_bits(*refs.sub(1)),
            *words as u32,
            *words.add(1) as u32,
            *words.add(2) as u32,
        )
    };
    match super::gc::copy(engine, destination, to, source, from, count) {
        Ok(()) => compile::OK,
        Err(trouble) => note(engine, context, trouble),
    }
}

/// Room for a struct or array compiled code makes itself, collecting first where due.
///
/// A hole of `object` granules in the objects' cage and one of `run` in the runs' cage, as the
/// JavaScript tier's `refill_array`.
#[rockjumper_jit::jit_abi]
fn wasm_refill(context: *mut VmCtx, object: u32, run: u32) -> u32 {
    // SAFETY: as `engine_of`.
    let engine = unsafe { engine_of(context) };
    if engine.gc_pending {
        engine.collect();
    }
    let full = engine.heap_full && engine.heap_still_full();
    // A compact cell's room, in the cells' own cage.
    if object & compile::CELLS_ROOM != 0 {
        let granules = object & !compile::CELLS_ROOM;
        let cells = engine.aggregates_mut();
        if full || (!cells.has_room_for(granules) && !cells.refill_for(granules)) {
            let error = engine.heap_limit_error();
            return note(engine, context, Trap::Host(error));
        }
        engine.charge_objects();
        return compile::OK;
    }
    if full
        || (!engine.objects.has_room_for(object) && !engine.objects.refill_for(object))
        || (run > 0 && !engine.runs.with(|runs| runs.refill(run)))
    {
        let error = engine.heap_limit_error();
        return note(engine, context, Trap::Host(error));
    }
    engine.charge_objects();
    compile::OK
}

/// Whether the top reference passes the cast at `pc`, one or zero.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_cast_test(context: *mut VmCtx, body: u32, pc: u32, refs: *const u64) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let code = &module.codes[body as usize];
    let target = match code.ops[pc as usize] {
        super::instr::Op::BrOnCast(index) | super::instr::Op::BrOnCastFail(index) => {
            code.cast_branches[index as usize].to
        }
        super::instr::Op::RefTest(index) | super::instr::Op::RefCast(index) => {
            code.casts[index as usize]
        }
        _ => return 0,
    };
    // SAFETY: the operand is the top of the body's reference stack.
    let value = crate::value::Value::from_bits(unsafe { *refs.sub(1) });
    u32::from(super::gc::type_test(engine, value, target))
}

/// [`wasm_cast_test`] of a handed reference, for the optimizing tier.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_cast_value(context: *mut VmCtx, body: u32, pc: u32, value: u64) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let code = &module.codes[body as usize];
    let target = match code.ops[pc as usize] {
        super::instr::Op::BrOnCast(index) | super::instr::Op::BrOnCastFail(index) => {
            code.cast_branches[index as usize].to
        }
        super::instr::Op::RefTest(index) | super::instr::Op::RefCast(index) => {
            code.casts[index as usize]
        }
        _ => return 0,
    };
    u32::from(super::gc::type_test(
        engine,
        crate::value::Value::from_bits(value),
        target,
    ))
}

/// `ref.func`, the function object for one of the instance's functions, made the first time.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_ref_func(context: *mut VmCtx, index: u32) -> u64 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let func = engine.wasm().instances[instance as usize].funcs[index as usize];
    super::runtime::func_value(engine, func).bits()
}

/// `throw`, making the exception from the two stacks and putting it in flight.
///
/// Answers as a failed call does, so the body's own `try` sees both alike.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_throw(
    context: *mut VmCtx,
    tag: u32,
    argc: u32,
    words: *const u64,
    refc: u32,
    references: *const u64,
) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    // SAFETY: the words are the body's own, and it said how many it wrote. The references are the
    // top `refc` of its reference stack, from `references` up.
    let nums = unsafe { std::slice::from_raw_parts(words, argc as usize) }.to_vec();
    let refs = if refc == 0 {
        Vec::new()
    } else {
        // SAFETY: as above, a payload of references was handed where it is.
        unsafe { std::slice::from_raw_parts(references, refc as usize) }
            .iter()
            .map(|&bits| crate::value::Value::from_bits(bits))
            .collect()
    };
    let thrown = super::runtime::throw_exception(engine, instance, tag, nums, refs);
    note(engine, context, Trap::Host(thrown))
}

/// A throw in optimized code, as [`wasm_gc`] hands an instruction over.
///
/// `throw`, `throw_ref` and the legacy `rethrow`, null trapping. Answers as a failed call does.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_throw_at(
    context: *mut VmCtx,
    body: u32,
    pc: u32,
    refs: *mut u64,
    words: *mut u64,
    taken: u32,
) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let (refs_in, words_in) = ((taken & 0xffff) as usize, (taken >> 16) as usize);
    // SAFETY: the optimizing tier wrote the instruction's references below `refs` and its numbers
    // at `words`, as many as `taken` says.
    let (references, nums) = unsafe {
        let references: Vec<crate::value::Value> = (0..refs_in)
            .map(|k| crate::value::Value::from_bits(*refs.sub(refs_in - k)))
            .collect();
        (
            references,
            std::slice::from_raw_parts(words, words_in).to_vec(),
        )
    };
    match module.codes[body as usize].ops[pc as usize] {
        super::instr::Op::Throw(tag) => {
            let thrown = super::runtime::throw_exception(engine, instance, tag, nums, references);
            note(engine, context, Trap::Host(thrown))
        }
        super::instr::Op::ThrowRef if references.first() == Some(&crate::value::Value::NULL) => {
            note(engine, context, Trap::RethrowNull)
        }
        _ => {
            let thrown = references
                .first()
                .copied()
                .unwrap_or(crate::value::Value::NULL);
            note(engine, context, Trap::Host(thrown))
        }
    }
}

/// `throw_ref`, the reference in `slot`, the top of the body's reference stack, thrown again.
#[rockjumper_jit::jit_abi]
fn wasm_throw_ref(context: *mut VmCtx, slot: *const u64) -> u32 {
    // SAFETY: as `engine_of`.
    let engine = unsafe { engine_of(context) };
    // SAFETY: the slot holds the operand.
    let thrown = crate::value::Value::from_bits(unsafe { *slot });
    if thrown == crate::value::Value::NULL {
        return note(engine, context, Trap::RethrowNull);
    }
    note(engine, context, Trap::Host(thrown))
}

/// The legacy `rethrow` of the exception a `catch` left in `slot`, null staying null.
#[rockjumper_jit::jit_abi]
fn wasm_rethrow(context: *mut VmCtx, slot: *const u64) -> u32 {
    // SAFETY: as `engine_of`.
    let engine = unsafe { engine_of(context) };
    // SAFETY: the slot is where the clause left the exception, below its other references.
    let thrown = crate::value::Value::from_bits(unsafe { *slot });
    note(engine, context, Trap::Host(thrown))
}

/// Which `catch` clause of a compiled body wants the exception in flight.
///
/// The interpreter's `unwind` for one frame, the clause's place low and the reference stack's top
/// high, all ones for none. The payload goes where the clause reads it.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_catch(
    context: *mut VmCtx,
    body: u32,
    pc: u32,
    words: *mut u64,
    references: *mut u64,
) -> u64 {
    const NONE: u64 = u32::MAX as u64;
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let Some((ordinal, catch, thrown)) = caught_by(engine, instance, body, pc) else {
        return NONE;
    };
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let code = &module.codes[body as usize];

    // The reference stack goes back to the clause's start and takes the payload, as `unwind` leaves
    // it.
    let mut top = code.ref_locals as usize + catch.ref_height as usize;
    let mut push = |value: crate::value::Value| {
        // SAFETY: the clause's height and what the tag carries are within the reference stack the
        // validator counted for the body, which is in its frame.
        unsafe { *references.add(top) = value.bits() };
        top += 1;
    };
    // A legacy `catch` keeps the exception underneath what it carries, where validation counted it
    // and a `rethrow` looks for it. A `try_table` clause that asked for it gets it on top.
    if catch.with_ref && catch.beneath {
        push(thrown);
    }
    let (nums, refs) = carried(engine, instance, catch, thrown);
    // SAFETY: the words are the body's own, and a tag carries no more than the widest call the body
    // makes, which is what they were sized for.
    unsafe {
        for (at, &value) in nums.iter().enumerate() {
            *words.add(at) = value;
        }
    }
    for value in refs {
        push(value);
    }
    if catch.with_ref && !catch.beneath {
        push(thrown);
    }
    u64::from(ordinal) | ((top as u64) << 32)
}

/// [`wasm_catch`] for the optimizing tier, payload and exception in `words`, `u32::MAX` for none.
#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_catch_values(context: *mut VmCtx, body: u32, pc: u32, words: *mut u64) -> u32 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let Some((ordinal, catch, thrown)) = caught_by(engine, instance, body, pc) else {
        return u32::MAX;
    };
    let (nums, refs) = carried(engine, instance, catch, thrown);
    let values = nums
        .into_iter()
        .chain(refs.into_iter().map(crate::value::Value::bits))
        .chain([thrown.bits()]);
    for (at, value) in values.enumerate() {
        // SAFETY: the optimizing tier sized the words for the widest exception a clause of the
        // body takes, and one more.
        unsafe { *words.add(at) = value };
    }
    ordinal
}

/// What an exception a clause takes carries, a `catch_all` nothing.
fn carried(
    engine: &Engine,
    instance: u32,
    catch: super::instr::Catch,
    thrown: crate::value::Value,
) -> (Vec<u64>, Vec<crate::value::Value>) {
    if catch.tag == u32::MAX {
        return (Vec::new(), Vec::new());
    }
    if let Some(index) = super::runtime::exception_of(engine, thrown) {
        let held = &engine.wasm().exceptions[index as usize];
        return (held.nums.clone(), held.refs.clone());
    }
    if super::runtime::is_js_tag(engine, instance, catch.tag) {
        return (Vec::new(), vec![thrown]);
    }
    (Vec::new(), Vec::new())
}

/// The clause of `body` taking what is in flight after `pc`, else `None`.
fn caught_by(
    engine: &mut Engine,
    instance: u32,
    body: u32,
    pc: u32,
) -> Option<(u32, super::instr::Catch, crate::value::Value)> {
    let Some(Trap::Host(thrown)) = engine.wasm().tier_trap else {
        return None;
    };
    // A trap thrown back in through an import passes every handler, as the interpreter's `unwind`
    // lets it.
    if crate::builtins::wasm::uncatchable(engine, thrown) {
        return None;
    }
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let code = &module.codes[body as usize];

    // The regions covering this instruction, innermost first. A `delegate` says where to look
    // instead of here.
    let mut found = None;
    let mut limit = u32::MAX;
    let mut ordinal = 0i32;
    'search: for index in (0..code.handlers.len()).rev() {
        if index as u32 > limit {
            continue;
        }
        let handler = &code.handlers[index];
        if pc <= handler.start || pc > handler.end {
            continue;
        }
        if let Some(target) = handler.delegate {
            if target == u32::MAX {
                break;
            }
            limit = target;
            continue;
        }
        for (slot, catch) in handler.catches.iter().enumerate() {
            if super::exec::matches(engine, instance, catch.tag, thrown) {
                let before: usize = code.handlers[..index]
                    .iter()
                    .map(|held| held.catches.len())
                    .sum();
                ordinal = (before + slot) as i32;
                found = Some(*catch);
                break 'search;
            }
        }
    }
    let catch = found?;
    // It is this body's now, so nothing is in flight any more.
    engine.wasm_mut().tier_trap = None;
    Some((ordinal as u32, catch, thrown))
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_grow(context: *mut VmCtx, pages: u64) -> u64 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    super::runtime::memory_grow(engine, instance, 0, pages)
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_size(context: *mut VmCtx) -> u64 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    super::runtime::memory_pages(engine, instance, 0)
}

/// The first unshared memory's base and length from the context, for `memory.fill` and `copy`.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn context_span(context: *mut VmCtx) -> Option<(*mut u8, u64)> {
    // SAFETY: as `engine_of`. The span is its instance's, written down whenever the memory can have
    // moved (`runtime::refresh_spans`).
    let span = unsafe { (*context).span.as_ref()? };
    (span.live.is_null() && !span.base.is_null()).then_some((span.base, span.len))
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_fill(context: *mut VmCtx, at: u64, byte: u32, length: u64) -> u32 {
    if let Some((base, len)) = context_span(context)
        && at.saturating_add(length) <= len
    {
        // SAFETY: the range is inside the memory, as just checked.
        unsafe { std::ptr::write_bytes(base.add(at as usize), byte as u8, length as usize) };
        return compile::OK;
    }
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    match super::runtime::memory_fill(engine, instance, 0, at, byte as u8, length) {
        Ok(()) => compile::OK,
        Err(trouble) => note(engine, context, trouble),
    }
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_copy(context: *mut VmCtx, to: u64, from: u64, length: u64) -> u32 {
    if let Some((base, len)) = context_span(context)
        && to.saturating_add(length) <= len
        && from.saturating_add(length) <= len
    {
        // SAFETY: both ranges are inside the memory, as just checked. `copy` is the overlapping
        // form.
        unsafe {
            std::ptr::copy(
                base.add(from as usize),
                base.add(to as usize),
                length as usize,
            );
        };
        return compile::OK;
    }
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    match super::runtime::memory_copy(engine, instance, 0, 0, to, from, length) {
        Ok(()) => compile::OK,
        Err(trouble) => note(engine, context, trouble),
    }
}

/// What a wait or notify answers, a status high and the answer low.
fn answered(engine: &mut Engine, context: *mut VmCtx, answer: Result<u32, Trap>) -> u64 {
    match answer {
        Ok(value) => u64::from(value),
        Err(trouble) => u64::from(note(engine, context, trouble)) << 32,
    }
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_wait(
    context: *mut VmCtx,
    address: u64,
    offset: u64,
    expected: u64,
    timeout: u64,
    width: u32,
) -> u64 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let window = super::runtime::memory_window(engine, instance, 0);
    let answer = super::runtime::atomic_wait(
        engine,
        window,
        address,
        offset,
        expected,
        timeout as i64,
        u64::from(width),
    );
    answered(engine, context, answer)
}

#[rockjumper_jit::jit_abi]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn wasm_memory_notify(context: *mut VmCtx, address: u64, offset: u64, count: u32) -> u64 {
    // SAFETY: as `engine_of`.
    let (engine, instance) = unsafe { (engine_of(context), (*context).instance) };
    let window = super::runtime::memory_window(engine, instance, 0);
    let answer = super::runtime::atomic_notify(window, address, offset, count);
    answered(engine, context, answer)
}

/// [`run_on_stack`] for an interpreter call, not from a suspendable run (`super::jspi`).
///
/// `--jitless` stops at the first test.
pub(crate) fn run_on_stack_in_run(
    engine: &mut Engine,
    func: u32,
    nums: &mut Vec<u64>,
) -> Option<Result<(), Trap>> {
    if engine.wasm().no_tier
        || engine
            .wasm()
            .activations
            .last()
            .is_some_and(|activation| activation.suspendable)
    {
        return None;
    }
    run_on_stack(engine, func, nums)
}

/// Runs a function's machine code with the arguments where the interpreter keeps them.
///
/// The arguments come off the numeric stack, the results go back on it, and no frame is made.
pub(crate) fn run_on_stack(
    engine: &mut Engine,
    func: u32,
    nums: &mut Vec<u64>,
) -> Option<Result<(), Trap>> {
    if engine.wasm().no_tier {
        return None;
    }
    let (params, references, signature) = {
        let body = body_of(engine, func)?;
        (
            body.num_params as usize,
            body.ref_params as usize,
            body.signature.clone(),
        )
    };
    // Asked before anything is taken off the stack, so that a body this tier will not have leaves
    // the stack as the interpreter expects it.
    let ready = {
        let runtime = engine.wasm();
        runtime
            .tier
            .get(func as usize)
            .is_some_and(|entry| entry.code.is_some())
    };
    if !ready {
        prepare(engine, func)?;
    }
    let at = nums.len() - params;
    if references == 0 && signature.results.iter().all(|kind| !kind.is_ref()) {
        let args: Words<SCRATCH> = SmallVec::from_slice(&nums[at..]);
        let wanted = body_of(engine, func)?.num_results as usize;
        let mut out: Words<SCRATCH> = SmallVec::new();
        out.resize(wanted, 0);
        return match run_into(engine, func, &args, &mut out) {
            Some(Ok(count)) => {
                nums.truncate(at);
                nums.extend_from_slice(&out[..count]);
                Some(Ok(()))
            }
            Some(Err(trouble)) => {
                nums.truncate(at);
                Some(Err(trouble))
            }
            None => None,
        };
    }
    // References cross as words too, left on the reference stack for the collector until the call
    // returns.
    let ref_at = engine.wasm().refs.len() - references;
    let mut args: Words<SCRATCH> = SmallVec::new();
    let (mut number, mut reference) = (at, ref_at);
    for kind in &signature.params {
        if kind.is_ref() {
            args.push(engine.wasm().refs[reference].bits());
            reference += 1;
        } else {
            for _ in 0..kind.slots() {
                args.push(nums[number]);
                number += 1;
            }
        }
    }
    let mut out: Words<SCRATCH> = SmallVec::new();
    out.resize(super::runtime::words_of(&signature.results), 0);
    let answer = run_into(engine, func, &args, &mut out)?;
    nums.truncate(at);
    engine.wasm_mut().refs.truncate(ref_at);
    Some(answer.map(|count| {
        let mut held = 0;
        for kind in &signature.results {
            if held >= count {
                break;
            }
            if kind.is_ref() {
                engine
                    .wasm_mut()
                    .refs
                    .push(crate::value::Value::from_bits(out[held]));
                held += 1;
            } else {
                for _ in 0..kind.slots() {
                    nums.push(out[held]);
                    held += 1;
                }
            }
        }
    }))
}
