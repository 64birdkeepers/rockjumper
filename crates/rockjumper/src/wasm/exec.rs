// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The WebAssembly interpreter, a loop over a validated body's resolved instructions.
//!
//! A wasm call pushes a frame and stays in the loop, so deep recursion ends in a clean trap.
//! Numbers live in a local `Vec<u64>` and references on a stack the collector walks. Memory is a
//! span taken once per frame and refreshed after anything that can move it.

use std::rc::Rc;

use crate::engine::Engine;
use crate::value::Value;

use super::instr::{Code, Jump, LoadKind, Op, StoreKind};
use super::runtime::{Compiled, FuncKind, Trap, Window};

/// How deep wasm frames may go before the interpreter says no.
///
/// Frames are small here, so the limit bounds a runaway program's memory, not the machine stack.
const MAX_DEPTH: usize = 20_000;

/// How many words every frame's locals and operands may hold on each stack.
///
/// The depth alone does not bound them, since one frame may hold thousands of locals.
const MAX_WORDS: usize = 1 << 20;

/// One activation.
pub(crate) struct Frame {
    /// The running body's module, shared so the loop reads it without borrowing the engine.
    pub(crate) module: Rc<Compiled>,
    pub(crate) body: u32,
    /// Which instance it is running in.
    pub(super) instance: u32,
    /// Where it is, the op after the one it is on.
    pub(crate) pc: u32,
    /// Where its locals start on each of the two stacks.
    pub(super) num_base: u32,
    pub(super) ref_base: u32,
}

/// Runs a wasm function to completion.
///
/// `func` indexes the store's functions, the arguments already in wasm form on the two stacks.
///
/// # Errors
/// Whatever the program trapped with, or a JavaScript exception a host import threw.
pub(crate) fn run(
    engine: &mut Engine,
    func: u32,
    nums: &mut Vec<u64>,
    ref_base: u32,
) -> Result<(), Trap> {
    let (module, body, instance) = {
        let runtime = engine.wasm();
        let entry = &runtime.funcs[func as usize];
        match &entry.kind {
            FuncKind::Wasm {
                module,
                body,
                instance,
            } => (Rc::clone(module), *body, *instance),
            FuncKind::Host { .. } => {
                // A host function called directly, there is no body to run, so the caller's
                // arguments are handed straight over.
                return super::runtime::call_host(engine, func, nums, ref_base);
            }
        }
    };

    if let Some(outcome) = super::tier::run_on_stack(engine, func, nums) {
        return outcome;
    }
    let mut frames = start(engine, module, body, instance, nums, ref_base);
    drive(engine, &mut frames, nums, ref_base, false)
}

/// Makes a run's first frame, its other locals and operand room beyond the stacked parameters.
#[inline(always)]
pub(super) fn start(
    engine: &mut Engine,
    module: Rc<Compiled>,
    body: u32,
    instance: u32,
    nums: &mut Vec<u64>,
    ref_base: u32,
) -> Vec<Frame> {
    let code = &module.codes[body as usize];
    let num_base = nums.len() as u32 - code.num_params;
    // Non-parameter locals start at zero, references at null, branch heights counting from the
    // locals' top.
    nums.resize(num_base as usize + code.num_locals as usize, 0);
    nums.reserve(code.max_num as usize);
    {
        let runtime = engine.wasm_mut();
        runtime
            .refs
            .resize(ref_base as usize + code.ref_locals as usize, Value::NULL);
        runtime.refs.reserve(code.max_ref as usize);
    }
    vec![Frame {
        module,
        body,
        instance,
        pc: 0,
        num_base,
        ref_base,
    }]
}

/// Runs frames already made, as an activation a stack trace sees.
///
/// For a call from JavaScript or a suspendable `WebAssembly.promising` run ([`jspi`]), which
/// ends in [`Trap::Suspend`] with nothing undone.
///
/// # Errors
/// Whatever the program trapped with, a JavaScript exception a host import threw, or the
/// suspension.
///
/// [`jspi`]: super::jspi
#[inline(always)]
pub(super) fn drive(
    engine: &mut Engine,
    frames: &mut Vec<Frame>,
    nums: &mut Vec<u64>,
    ref_base: u32,
    suspendable: bool,
) -> Result<(), Trap> {
    // The run, as a stack trace sees it, below it, the JavaScript frames there are now.
    let below = engine.frames.len();
    {
        let runtime = engine.wasm_mut();
        runtime.trapped = None;
        runtime.activations.push(super::runtime::Activation {
            below,
            sp: crate::trace::stack_position(),
            frames: std::ptr::null(),
            len: 0,
            exit: super::compile::Exit::default(),
            suspendable,
        });
    }
    let outcome = machine(engine, frames, nums);
    engine.wasm_mut().activations.pop();
    if let Err(trap) = &outcome {
        if matches!(trap, Trap::Suspend) {
            return outcome;
        }
        // A trap leaves the stacks as they were, the caller decides what to do with them, and the
        // reference stack must not be left holding what the frames were using.
        engine.wasm_mut().refs.truncate(ref_base as usize);
        // The error the trap becomes is made once this run is over, what its frames were, the
        // instruction that failed among them, is written down for it now.
        if !matches!(trap, Trap::Host(_)) {
            let places: Vec<_> = frames
                .iter()
                .rev()
                .map(super::runtime::WasmPlace::of)
                .collect();
            let runtime = engine.wasm_mut();
            match &mut runtime.trapped {
                // A compiled callee trapped and wrote down its own frame, this run's go below it.
                Some(trapped) if trapped.below == below => trapped.frames.extend(places),
                _ => {
                    runtime.trapped = Some(super::runtime::Trapped {
                        below,
                        frames: places,
                    });
                }
            }
        }
    }
    outcome
}

/// Lets a stack trace see this run's frames while the engine is handed over.
///
/// Withdrawn ([`withdraw`]) when it is back, since a push may move the vector.
fn publish(engine: &mut Engine, frames: &[Frame]) {
    if let Some(activation) = engine.wasm_mut().activations.last_mut() {
        activation.frames = frames.as_ptr();
        activation.len = frames.len();
    }
}

/// Hides the [`publish`]ed frames again once the run has the engine back.
fn withdraw(engine: &mut Engine) {
    if let Some(activation) = engine.wasm_mut().activations.last_mut() {
        activation.frames = std::ptr::null();
        activation.len = 0;
    }
}

/// A loop turn where the doorbell rang, with this run's frames visible (`Engine::wasm_loop_poll`).
///
/// The innermost stands at the branch that turned, `pc` the next instruction.
#[cold]
#[inline(never)]
fn poll(engine: &mut Engine, frames: &mut [Frame], pc: u32) -> crate::JsResult<()> {
    if let Some(frame) = frames.last_mut() {
        frame.pc = pc;
    }
    publish(engine, frames);
    let polled = engine.wasm_loop_poll();
    withdraw(engine);
    polled
}

/// The loop.
pub(super) fn machine(
    engine: &mut Engine,
    frames: &mut Vec<Frame>,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    'frame: loop {
        // Everything the inner loop reads from the frame, taken once, a reference count and a few
        // loads here, rather than three indirections on every instruction.
        let (module, body, instance, mut pc, num_base, ref_base) = {
            let frame = frames
                .last()
                .expect("the loop ends when the last frame returns");
            (
                Rc::clone(&frame.module),
                frame.body,
                frame.instance,
                frame.pc,
                frame.num_base,
                frame.ref_base,
            )
        };
        let code: &Code = &module.codes[body as usize];
        let ops: &[Op] = &code.ops;
        // `ROCKJUMPER_WASM_COUNT_INTERPRETED=1` counts how often each body is *run* by the interpreter,
        // which is what says whether the handful this tier refuses are the handful that matter.
        if cfg!(debug_assertions) || crate::wasm::tier::counting() {
            crate::wasm::tier::note_interpreted(body);
        }
        // The first memory of this instance, which is the one nearly every access names.
        let mut memory = span(engine, instance, 0);
        // Where the doorbell is, read at every branch backwards, the engine's own, and the engine
        // lives longer than any run of its interpreter.
        let doorbell = engine.jit.doorbell_word();

        // Where a caught value lands, the doorbell is heard, a clause may catch to the label of a
        // loop its `try_table` stands in, which is that loop going round as a branch backwards is.
        macro_rules! landed {
            () => {{
                // SAFETY: the doorbell is the engine's, which outlives this run, see `doorbell`.
                if unsafe { (*doorbell).load(std::sync::atomic::Ordering::Relaxed) } != 0 {
                    let at = frames.last().expect("a clause's frame").pc;
                    if let Err(thrown) = poll(engine, frames, at) {
                        return Err(Trap::Host(thrown));
                    }
                }
                continue 'frame;
            }};
        }
        // A trap is not an exception, only a value in flight, something `throw` made, or what a
        // host import threw, can be caught, and only by a `try_table` that says it wants it.
        macro_rules! caught {
            ($trap:expr) => {{
                let trap = $trap;
                let Trap::Host(thrown) = trap else {
                    return Err(trap);
                };
                match unwind(engine, frames, nums, thrown) {
                    Some(()) => landed!(),
                    None => return Err(Trap::Host(thrown)),
                }
            }};
        }
        macro_rules! push {
            ($value:expr) => {
                nums.push($value)
            };
        }
        macro_rules! pop {
            () => {
                nums.pop().expect("validation counted the stack")
            };
        }
        macro_rules! pop32 {
            () => {
                nums.pop().expect("validation counted the stack") as u32
            };
        }
        macro_rules! binop32 {
            ($f:expr) => {{
                let b = pop32!();
                let a = pop32!();
                let f: fn(u32, u32) -> u32 = $f;
                push!(u64::from(f(a, b)));
            }};
        }
        macro_rules! binop64 {
            ($f:expr) => {{
                let b = pop!();
                let a = pop!();
                let f: fn(u64, u64) -> u64 = $f;
                push!(f(a, b));
            }};
        }
        macro_rules! cmp32 {
            ($f:expr) => {{
                let b = pop32!();
                let a = pop32!();
                let f: fn(u32, u32) -> bool = $f;
                push!(u64::from(f(a, b)));
            }};
        }
        macro_rules! cmp64 {
            ($f:expr) => {{
                let b = pop!();
                let a = pop!();
                let f: fn(u64, u64) -> bool = $f;
                push!(u64::from(f(a, b)));
            }};
        }
        macro_rules! binf32 {
            ($f:expr) => {{
                let b = f32::from_bits(pop32!());
                let a = f32::from_bits(pop32!());
                let f: fn(f32, f32) -> f32 = $f;
                push!(u64::from(f(a, b).to_bits()));
            }};
        }
        macro_rules! binf64 {
            ($f:expr) => {{
                let b = f64::from_bits(pop!());
                let a = f64::from_bits(pop!());
                let f: fn(f64, f64) -> f64 = $f;
                push!(f(a, b).to_bits());
            }};
        }
        macro_rules! cmpf32 {
            ($f:expr) => {{
                let b = f32::from_bits(pop32!());
                let a = f32::from_bits(pop32!());
                let f: fn(f32, f32) -> bool = $f;
                push!(u64::from(f(a, b)));
            }};
        }
        macro_rules! cmpf64 {
            ($f:expr) => {{
                let b = f64::from_bits(pop!());
                let a = f64::from_bits(pop!());
                let f: fn(f64, f64) -> bool = $f;
                push!(u64::from(f(a, b)));
            }};
        }
        macro_rules! unf32 {
            ($f:expr) => {{
                let a = f32::from_bits(pop32!());
                let f: fn(f32) -> f32 = $f;
                push!(u64::from(f(a).to_bits()));
            }};
        }
        macro_rules! unf64 {
            ($f:expr) => {{
                let a = f64::from_bits(pop!());
                let f: fn(f64) -> f64 = $f;
                push!(f(a).to_bits());
            }};
        }

        // A tail call goes round without a branch backwards, a function calling itself in its tail
        // as a loop does, and hears the doorbell as a backward branch does.
        macro_rules! tail_turn {
            () => {{
                // SAFETY: the doorbell is the engine's, which outlives this run, see `doorbell`.
                if unsafe { (*doorbell).load(std::sync::atomic::Ordering::Relaxed) } != 0 {
                    if let Err(thrown) = poll(engine, frames, pc) {
                        return Err(Trap::Host(thrown));
                    }
                    memory = span(engine, instance, 0);
                }
            }};
        }

        // A backward branch hears the doorbell with one load, a termination ending the program
        // uncaught.
        macro_rules! back_edge {
            ($target:expr) => {{
                let target = $target;
                if target < pc
                    // SAFETY: the doorbell is the engine's, which outlives this run, see
                    // `doorbell`.
                    && unsafe { (*doorbell).load(std::sync::atomic::Ordering::Relaxed) } != 0
                {
                    if let Err(thrown) = poll(engine, frames, pc) {
                        return Err(Trap::Host(thrown));
                    }
                    // The host's callback may have grown the memory, which moves its bytes.
                    memory = span(engine, instance, 0);
                }
                pc = target;
            }};
        }

        loop {
            let op = ops[pc as usize];
            pc += 1;
            // A failure lands here, the one place that records where the frame stopped, free for
            // successes.
            let stepped: Result<(), Trap> = try {
                match op {
                    Op::Unreachable => do yeet Trap::Unreachable,
                    Op::OutOfBounds => do yeet Trap::OutOfBounds,
                    Op::Br(target) => back_edge!(target),
                    Op::BrCopy(index) => {
                        back_edge!(jump(code, index, nums, engine, num_base, ref_base));
                    }
                    Op::BrIf(target) => {
                        if pop32!() != 0 {
                            back_edge!(target);
                        }
                    }
                    Op::BrIfCopy(index) => {
                        if pop32!() != 0 {
                            back_edge!(jump(code, index, nums, engine, num_base, ref_base));
                        }
                    }
                    Op::BrIfNot(target) => {
                        if pop32!() == 0 {
                            back_edge!(target);
                        }
                    }
                    Op::BrTable { base, count } => {
                        let chosen = pop32!().min(count);
                        let index = code.targets[(base + chosen) as usize];
                        back_edge!(jump(code, index, nums, engine, num_base, ref_base));
                    }
                    Op::Return => {
                        // The results are on top. They go where the frame's locals began.
                        let results = code.num_results as usize;
                        let from = nums.len() - results;
                        nums.copy_within(from.., num_base as usize);
                        nums.truncate(num_base as usize + results);
                        let refs = code.ref_results as usize;
                        if refs > 0 || code.ref_frame() > 0 {
                            let stack = &mut engine.wasm_mut().refs;
                            let from = stack.len() - refs;
                            stack.copy_within(from.., ref_base as usize);
                            stack.truncate(ref_base as usize + refs);
                        }
                        frames.pop();
                        if frames.is_empty() {
                            return Ok(());
                        }
                        continue 'frame;
                    }
                    Op::Call(index) => {
                        let target =
                            engine.wasm().instances[instance as usize].funcs[index as usize];
                        frames.last_mut().expect("running").pc = pc;
                        // A host import runs and returns without a frame of its own, and may have
                        // grown the memory while it was there.
                        match enter(engine, frames, nums, target) {
                            Ok(true) => continue 'frame,
                            Ok(false) => memory = span(engine, instance, 0),
                            Err(trap) => caught!(trap),
                        }
                    }
                    Op::CallIndirect(pair) => {
                        let Some(&super::instr::Pair {
                            first: type_index,
                            second: table_index,
                        }) = code.pairs.get(pair as usize)
                        else {
                            do yeet Trap::Unreachable;
                        };
                        let element = nums.pop().expect("validation counted the stack");
                        let target =
                            indirect(engine, instance, table_index, element, &module, type_index)?;
                        frames.last_mut().expect("running").pc = pc;
                        match enter(engine, frames, nums, target) {
                            Ok(true) => continue 'frame,
                            Ok(false) => memory = span(engine, instance, 0),
                            Err(trap) => caught!(trap),
                        }
                    }
                    Op::CallRef(_) => {
                        let reference = {
                            let stack = &mut engine.wasm_mut().refs;
                            stack.pop().expect("validation counted the stack")
                        };
                        let Some(target) = super::runtime::func_of(engine, reference) else {
                            do yeet Trap::NullReference;
                        };
                        frames.last_mut().expect("running").pc = pc;
                        match enter(engine, frames, nums, target) {
                            Ok(true) => continue 'frame,
                            Ok(false) => memory = span(engine, instance, 0),
                            Err(trap) => caught!(trap),
                        }
                    }
                    Op::ReturnCall(index) => {
                        tail_turn!();
                        let target =
                            engine.wasm().instances[instance as usize].funcs[index as usize];
                        if let Err(trap) =
                            tail(engine, frames, nums, target, code, num_base, ref_base)
                        {
                            caught!(trap);
                        }
                        if frames.is_empty() {
                            return Ok(());
                        }
                        continue 'frame;
                    }
                    Op::ReturnCallIndirect(pair) => {
                        tail_turn!();
                        let Some(&super::instr::Pair {
                            first: type_index,
                            second: table_index,
                        }) = code.pairs.get(pair as usize)
                        else {
                            do yeet Trap::Unreachable;
                        };
                        let element = nums.pop().expect("validation counted the stack");
                        let target =
                            indirect(engine, instance, table_index, element, &module, type_index)?;
                        if let Err(trap) =
                            tail(engine, frames, nums, target, code, num_base, ref_base)
                        {
                            caught!(trap);
                        }
                        if frames.is_empty() {
                            return Ok(());
                        }
                        continue 'frame;
                    }
                    Op::ReturnCallRef => {
                        tail_turn!();
                        let reference = {
                            let stack = &mut engine.wasm_mut().refs;
                            stack.pop().expect("validation counted the stack")
                        };
                        let Some(target) = super::runtime::func_of(engine, reference) else {
                            do yeet Trap::NullReference;
                        };
                        if let Err(trap) =
                            tail(engine, frames, nums, target, code, num_base, ref_base)
                        {
                            caught!(trap);
                        }
                        if frames.is_empty() {
                            return Ok(());
                        }
                        continue 'frame;
                    }

                    Op::Throw(tag) => {
                        let signature = {
                            let store_tag =
                                engine.wasm().instances[instance as usize].tags[tag as usize];
                            engine.wasm().tags[store_tag as usize].signature.clone()
                        };
                        // The values are on the two stacks, in signature order within each.
                        let (wanted_nums, wanted_refs) = super::instr::split(&signature.params);
                        let taken = nums.split_off(nums.len() - wanted_nums as usize);
                        let refs = {
                            let stack = &mut engine.wasm_mut().refs;
                            stack.split_off(stack.len() - wanted_refs as usize)
                        };
                        let thrown =
                            super::runtime::throw_exception(engine, instance, tag, taken, refs);
                        frames.last_mut().expect("running").pc = pc;
                        match unwind(engine, frames, nums, thrown) {
                            Some(()) => landed!(),
                            None => do yeet Trap::Host(thrown),
                        }
                    }
                    Op::Rethrow(where_it_is) => {
                        // Where the catching clause left it, below its later work, refusing
                        // nothing.
                        let at = ref_base + code.ref_locals + where_it_is;
                        let thrown = engine
                            .wasm()
                            .refs
                            .get(at as usize)
                            .copied()
                            .unwrap_or(Value::NULL);
                        frames.last_mut().expect("running").pc = pc;
                        match unwind(engine, frames, nums, thrown) {
                            Some(()) => landed!(),
                            None => do yeet Trap::Host(thrown),
                        }
                    }
                    Op::ThrowRef => {
                        let thrown = engine.wasm_mut().refs.pop().expect("validated");
                        if thrown == Value::NULL {
                            do yeet Trap::RethrowNull;
                        }
                        frames.last_mut().expect("running").pc = pc;
                        match unwind(engine, frames, nums, thrown) {
                            Some(()) => landed!(),
                            None => do yeet Trap::Host(thrown),
                        }
                    }

                    Op::Fence => {}
                    Op::Atomic(kind, arg) => {
                        let memarg = code.memargs[arg as usize];
                        let span = if memarg.memory == 0 {
                            memory
                        } else {
                            span(engine, instance, memarg.memory)
                        };
                        atomic(engine, kind, span, memarg.offset, nums)?;
                    }

                    Op::StructNew(_)
                    | Op::StructNewDefault(_)
                    | Op::StructGet(_)
                    | Op::StructGetS(_)
                    | Op::StructGetU(_)
                    | Op::StructSet(_)
                    | Op::ArrayNew(_)
                    | Op::ArrayNewDefault(_)
                    | Op::ArrayNewFixed(_)
                    | Op::ArrayNewData(_)
                    | Op::ArrayNewElem(_)
                    | Op::ArrayGet(_)
                    | Op::ArrayGetS(_)
                    | Op::ArrayGetU(_)
                    | Op::ArraySet(_)
                    | Op::ArrayLen
                    | Op::ArrayFill(_)
                    | Op::ArrayCopy
                    | Op::ArrayInitData(_)
                    | Op::ArrayInitElem(_)
                    | Op::RefTest(_)
                    | Op::RefCast(_)
                    | Op::AnyConvertExtern
                    | Op::ExternConvertAny
                    | Op::RefI31
                    | Op::I31GetS
                    | Op::I31GetU => {
                        gc_step(engine, &module, instance, code, op, nums)?;
                    }
                    Op::BrOnCast(index) | Op::BrOnCastFail(index) => {
                        let record = code.cast_branches[index as usize];
                        let reference = *engine.wasm().refs.last().expect("validated");
                        let held = super::gc::type_test(engine, reference, record.to);
                        let take = held == matches!(op, Op::BrOnCast(_));
                        if take {
                            back_edge!(adjust(record.jump, code, nums, engine, num_base, ref_base));
                        }
                    }

                    Op::Simd(kind) => super::simd::run(kind, nums)?,
                    Op::SimdLane(kind, lane) => super::simd::lane_op(kind, lane, nums),
                    Op::SimdShuffle(index) => {
                        super::simd::shuffle(code.shuffles[index as usize], nums);
                    }
                    Op::ConstV128(index) => super::simd::push(nums, code.vectors[index as usize]),
                    Op::SimdMem(kind, arg) => {
                        let memarg = code.memargs[arg as usize];
                        let span = if memarg.memory == 0 {
                            memory
                        } else {
                            span(engine, instance, memarg.memory)
                        };
                        vector_memory(kind, span, memarg.offset, 0, nums)?;
                    }
                    Op::SimdMemLane(kind, index) => {
                        let (arg, lane) = code.lanes[index as usize];
                        let memarg = code.memargs[arg as usize];
                        let span = if memarg.memory == 0 {
                            memory
                        } else {
                            span(engine, instance, memarg.memory)
                        };
                        vector_memory(kind, span, memarg.offset, lane, nums)?;
                    }
                    Op::LocalGetV128(slot) => {
                        let at = (num_base + slot) as usize;
                        nums.push(nums[at]);
                        nums.push(nums[at + 1]);
                    }
                    Op::LocalSetV128(slot) => {
                        let high = pop!();
                        let low = pop!();
                        let at = (num_base + slot) as usize;
                        nums[at] = low;
                        nums[at + 1] = high;
                    }
                    Op::LocalTeeV128(slot) => {
                        let length = nums.len();
                        let (low, high) = (nums[length - 2], nums[length - 1]);
                        let at = (num_base + slot) as usize;
                        nums[at] = low;
                        nums[at + 1] = high;
                    }
                    Op::GlobalGetV128(index) => {
                        let global =
                            engine.wasm().instances[instance as usize].globals[index as usize];
                        let value = engine.wasm().globals[global as usize].value;
                        super::simd::push(nums, value);
                    }
                    Op::GlobalSetV128(index) => {
                        let value = super::simd::pop(nums);
                        let global =
                            engine.wasm().instances[instance as usize].globals[index as usize];
                        engine.wasm_mut().globals[global as usize].value = value;
                    }
                    Op::DropV128 => {
                        nums.pop();
                        nums.pop();
                    }
                    Op::SelectV128 => {
                        let condition = pop32!();
                        let second = super::simd::pop(nums);
                        let first = super::simd::pop(nums);
                        super::simd::push(nums, if condition != 0 { first } else { second });
                    }

                    Op::Drop => {
                        nums.pop();
                    }
                    Op::DropRef => {
                        engine.wasm_mut().refs.pop();
                    }
                    Op::Select => {
                        let condition = pop32!();
                        let second = pop!();
                        let first = pop!();
                        push!(if condition != 0 { first } else { second });
                    }
                    Op::SelectRef => {
                        let condition = pop32!();
                        let stack = &mut engine.wasm_mut().refs;
                        let second = stack.pop().expect("validated");
                        let first = stack.pop().expect("validated");
                        stack.push(if condition != 0 { first } else { second });
                    }

                    Op::LocalGet(slot) => push!(nums[(num_base + slot) as usize]),
                    Op::LocalSet(slot) => {
                        let value = pop!();
                        nums[(num_base + slot) as usize] = value;
                    }
                    Op::LocalTee(slot) => {
                        let value = *nums.last().expect("validated");
                        nums[(num_base + slot) as usize] = value;
                    }
                    Op::LocalGetRef(slot) => {
                        let stack = &mut engine.wasm_mut().refs;
                        let value = stack[(ref_base + slot) as usize];
                        stack.push(value);
                    }
                    Op::LocalSetRef(slot) => {
                        let stack = &mut engine.wasm_mut().refs;
                        let value = stack.pop().expect("validated");
                        stack[(ref_base + slot) as usize] = value;
                    }
                    Op::LocalTeeRef(slot) => {
                        let stack = &mut engine.wasm_mut().refs;
                        let value = *stack.last().expect("validated");
                        stack[(ref_base + slot) as usize] = value;
                    }
                    Op::GlobalGet(index) => {
                        let global =
                            engine.wasm().instances[instance as usize].globals[index as usize];
                        push!(engine.wasm().globals[global as usize].value as u64);
                    }
                    Op::GlobalSet(index) => {
                        let value = pop!();
                        let global =
                            engine.wasm().instances[instance as usize].globals[index as usize];
                        engine.wasm_mut().globals[global as usize].value = u128::from(value);
                    }
                    Op::GlobalGetRef(index) => {
                        let global =
                            engine.wasm().instances[instance as usize].globals[index as usize];
                        let value = engine.wasm().globals[global as usize].reference;
                        engine.wasm_mut().refs.push(value);
                    }
                    Op::GlobalSetRef(index) => {
                        let runtime = engine.wasm_mut();
                        let value = runtime.refs.pop().expect("validated");
                        let global = runtime.instances[instance as usize].globals[index as usize];
                        runtime.globals[global as usize].set_reference(value);
                    }

                    Op::Const32(value) | Op::ConstF32(value) => push!(u64::from(value)),
                    Op::Const64(index) | Op::ConstF64(index) => push!(code.consts[index as usize]),
                    Op::RefNull => engine.wasm_mut().refs.push(Value::NULL),
                    Op::RefIsNull => {
                        let value = engine.wasm_mut().refs.pop().expect("validated");
                        push!(u64::from(value == Value::NULL));
                    }
                    Op::RefFunc(index) => {
                        let target =
                            engine.wasm().instances[instance as usize].funcs[index as usize];
                        let value = super::runtime::func_value(engine, target);
                        engine.wasm_mut().refs.push(value);
                    }
                    Op::RefAsNonNull => {
                        let value = *engine.wasm().refs.last().expect("validated");
                        if value == Value::NULL {
                            do yeet Trap::NullReference;
                        }
                    }
                    Op::RefEq => {
                        let stack = &mut engine.wasm_mut().refs;
                        let b = stack.pop().expect("validated");
                        let a = stack.pop().expect("validated");
                        push!(u64::from(a == b));
                    }
                    Op::BrOnNull(target) => {
                        let stack = &mut engine.wasm_mut().refs;
                        if *stack.last().expect("validated") == Value::NULL {
                            stack.pop();
                            back_edge!(target);
                        }
                    }
                    Op::BrOnNullCopy(index) => {
                        let is_null = {
                            let stack = &mut engine.wasm_mut().refs;
                            let null = *stack.last().expect("validated") == Value::NULL;
                            if null {
                                stack.pop();
                            }
                            null
                        };
                        if is_null {
                            back_edge!(jump(code, index, nums, engine, num_base, ref_base));
                        }
                    }
                    Op::BrOnNonNull(target) => {
                        let stack = &mut engine.wasm_mut().refs;
                        if *stack.last().expect("validated") == Value::NULL {
                            stack.pop();
                        } else {
                            back_edge!(target);
                        }
                    }
                    Op::BrOnNonNullCopy(index) => {
                        let keep = {
                            let stack = &mut engine.wasm_mut().refs;
                            let keep = *stack.last().expect("validated") != Value::NULL;
                            if !keep {
                                stack.pop();
                            }
                            keep
                        };
                        if keep {
                            back_edge!(jump(code, index, nums, engine, num_base, ref_base));
                        }
                    }

                    Op::Load(kind, arg) => {
                        let memarg = code.memargs[arg as usize];
                        let address = pop!();
                        let span = if memarg.memory == 0 {
                            memory
                        } else {
                            span(engine, instance, memarg.memory)
                        };
                        let value = load(span, address, memarg.offset, kind)?;
                        push!(value);
                    }
                    Op::Store(kind, arg) => {
                        let memarg = code.memargs[arg as usize];
                        let value = pop!();
                        let address = pop!();
                        let span = if memarg.memory == 0 {
                            memory
                        } else {
                            span(engine, instance, memarg.memory)
                        };
                        store(span, address, memarg.offset, kind, value)?;
                    }
                    Op::MemorySize(index) => {
                        let pages = super::runtime::memory_pages(engine, instance, index);
                        push!(pages);
                    }
                    Op::MemoryGrow(index) => {
                        let by = pop!();
                        let before = super::runtime::memory_grow(engine, instance, index, by);
                        push!(before);
                        memory = span(engine, instance, 0);
                    }
                    Op::MemoryFill(index) => {
                        let length = pop!();
                        let byte = pop32!();
                        let address = pop!();
                        super::runtime::memory_fill(
                            engine, instance, index, address, byte as u8, length,
                        )?;
                        memory = span(engine, instance, 0);
                    }
                    Op::MemoryCopy(pair) => {
                        let both = code.pairs[pair as usize];
                        let length = pop!();
                        let source = pop!();
                        let destination = pop!();
                        super::runtime::memory_copy(
                            engine,
                            instance,
                            both.first,
                            both.second,
                            destination,
                            source,
                            length,
                        )?;
                        memory = span(engine, instance, 0);
                    }
                    Op::MemoryInit(pair) => {
                        let both = code.pairs[pair as usize];
                        let length = pop32!();
                        let source = pop32!();
                        let destination = pop!();
                        super::runtime::memory_init(
                            engine,
                            instance,
                            both.second,
                            both.first,
                            destination,
                            source,
                            length,
                        )?;
                        memory = span(engine, instance, 0);
                    }
                    Op::DataDrop(index) => super::runtime::data_drop(engine, instance, index),

                    Op::TableGet(index) => {
                        let at = pop!();
                        let value = super::runtime::table_get(engine, instance, index, at)?;
                        engine.wasm_mut().refs.push(value);
                    }
                    Op::TableSet(index) => {
                        let value = engine.wasm_mut().refs.pop().expect("validated");
                        let at = pop!();
                        super::runtime::table_set(engine, instance, index, at, value)?;
                    }
                    Op::TableSize(index) => {
                        let size = super::runtime::table_size(engine, instance, index);
                        push!(size);
                    }
                    Op::TableGrow(index) => {
                        let by = pop!();
                        let value = engine.wasm_mut().refs.pop().expect("validated");
                        let before = super::runtime::table_grow(engine, instance, index, value, by);
                        push!(before);
                    }
                    Op::TableFill(index) => {
                        let length = pop!();
                        let value = engine.wasm_mut().refs.pop().expect("validated");
                        let at = pop!();
                        super::runtime::table_fill(engine, instance, index, at, value, length)?;
                    }
                    Op::TableCopy(pair) => {
                        let both = code.pairs[pair as usize];
                        let length = pop!();
                        let source = pop!();
                        let destination = pop!();
                        super::runtime::table_copy(
                            engine,
                            instance,
                            both.first,
                            both.second,
                            destination,
                            source,
                            length,
                        )?;
                    }
                    Op::TableInit(pair) => {
                        let both = code.pairs[pair as usize];
                        let length = pop32!();
                        let source = pop32!();
                        let destination = pop!();
                        super::runtime::table_init(
                            engine,
                            instance,
                            both.second,
                            both.first,
                            destination,
                            source,
                            length,
                        )?;
                    }
                    Op::ElemDrop(index) => super::runtime::elem_drop(engine, instance, index),

                    Op::I32Eqz => {
                        let a = pop32!();
                        push!(u64::from(a == 0));
                    }
                    Op::I32Eq => cmp32!(|a, b| a == b),
                    Op::I32Ne => cmp32!(|a, b| a != b),
                    Op::I32LtS => cmp32!(|a, b| (a as i32) < (b as i32)),
                    Op::I32LtU => cmp32!(|a, b| a < b),
                    Op::I32GtS => cmp32!(|a, b| (a as i32) > (b as i32)),
                    Op::I32GtU => cmp32!(|a, b| a > b),
                    Op::I32LeS => cmp32!(|a, b| (a as i32) <= (b as i32)),
                    Op::I32LeU => cmp32!(|a, b| a <= b),
                    Op::I32GeS => cmp32!(|a, b| (a as i32) >= (b as i32)),
                    Op::I32GeU => cmp32!(|a, b| a >= b),
                    Op::I32Clz => {
                        let a = pop32!();
                        push!(u64::from(a.leading_zeros()));
                    }
                    Op::I32Ctz => {
                        let a = pop32!();
                        push!(u64::from(a.trailing_zeros()));
                    }
                    Op::I32Popcnt => {
                        let a = pop32!();
                        push!(u64::from(a.count_ones()));
                    }
                    Op::I32Add => binop32!(u32::wrapping_add),
                    Op::I32Sub => binop32!(u32::wrapping_sub),
                    Op::I32Mul => binop32!(u32::wrapping_mul),
                    Op::I32DivS => {
                        let b = pop32!() as i32;
                        let a = pop32!() as i32;
                        if b == 0 {
                            do yeet Trap::DivideByZero;
                        }
                        if a == i32::MIN && b == -1 {
                            do yeet Trap::IntegerOverflow;
                        }
                        push!(u64::from((a / b) as u32));
                    }
                    Op::I32DivU => {
                        let b = pop32!();
                        let a = pop32!();
                        if b == 0 {
                            do yeet Trap::DivideByZero;
                        }
                        push!(u64::from(a / b));
                    }
                    Op::I32RemS => {
                        let b = pop32!() as i32;
                        let a = pop32!() as i32;
                        if b == 0 {
                            do yeet Trap::RemainderByZero;
                        }
                        push!(u64::from(a.wrapping_rem(b) as u32));
                    }
                    Op::I32RemU => {
                        let b = pop32!();
                        let a = pop32!();
                        if b == 0 {
                            do yeet Trap::RemainderByZero;
                        }
                        push!(u64::from(a % b));
                    }
                    Op::I32And => binop32!(|a, b| a & b),
                    Op::I32Or => binop32!(|a, b| a | b),
                    Op::I32Xor => binop32!(|a, b| a ^ b),
                    Op::I32Shl => binop32!(|a, b| a << (b % 32)),
                    Op::I32ShrS => binop32!(|a, b| ((a as i32) >> (b % 32)) as u32),
                    Op::I32ShrU => binop32!(|a, b| a >> (b % 32)),
                    Op::I32Rotl => binop32!(|a, b| a.rotate_left(b % 32)),
                    Op::I32Rotr => binop32!(|a, b| a.rotate_right(b % 32)),
                    Op::I32Extend8S => {
                        let a = pop32!();
                        push!(u64::from(i32::from(a as u8 as i8) as u32));
                    }
                    Op::I32Extend16S => {
                        let a = pop32!();
                        push!(u64::from(i32::from(a as u16 as i16) as u32));
                    }

                    Op::I64Eqz => {
                        let a = pop!();
                        push!(u64::from(a == 0));
                    }
                    Op::I64Eq => cmp64!(|a, b| a == b),
                    Op::I64Ne => cmp64!(|a, b| a != b),
                    Op::I64LtS => cmp64!(|a, b| (a as i64) < (b as i64)),
                    Op::I64LtU => cmp64!(|a, b| a < b),
                    Op::I64GtS => cmp64!(|a, b| (a as i64) > (b as i64)),
                    Op::I64GtU => cmp64!(|a, b| a > b),
                    Op::I64LeS => cmp64!(|a, b| (a as i64) <= (b as i64)),
                    Op::I64LeU => cmp64!(|a, b| a <= b),
                    Op::I64GeS => cmp64!(|a, b| (a as i64) >= (b as i64)),
                    Op::I64GeU => cmp64!(|a, b| a >= b),
                    Op::I64Clz => {
                        let a = pop!();
                        push!(u64::from(a.leading_zeros()));
                    }
                    Op::I64Ctz => {
                        let a = pop!();
                        push!(u64::from(a.trailing_zeros()));
                    }
                    Op::I64Popcnt => {
                        let a = pop!();
                        push!(u64::from(a.count_ones()));
                    }
                    Op::I64Add => binop64!(u64::wrapping_add),
                    Op::I64Sub => binop64!(u64::wrapping_sub),
                    Op::I64Mul => binop64!(u64::wrapping_mul),
                    Op::I64Add128 | Op::I64Sub128 => {
                        let (b_high, b_low, a_high, a_low) = (pop!(), pop!(), pop!(), pop!());
                        let a = u128::from(a_high) << 64 | u128::from(a_low);
                        let b = u128::from(b_high) << 64 | u128::from(b_low);
                        let sum = if matches!(op, Op::I64Add128) {
                            a.wrapping_add(b)
                        } else {
                            a.wrapping_sub(b)
                        };
                        push!(sum as u64);
                        push!((sum >> 64) as u64);
                    }
                    Op::I64MulWideS => {
                        let (b, a) = (pop!() as i64, pop!() as i64);
                        let product = i128::from(a) * i128::from(b);
                        push!(product as u64);
                        push!((product >> 64) as u64);
                    }
                    Op::I64MulWideU => {
                        let (b, a) = (pop!(), pop!());
                        let product = u128::from(a) * u128::from(b);
                        push!(product as u64);
                        push!((product >> 64) as u64);
                    }
                    Op::I64DivS => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        if b == 0 {
                            do yeet Trap::DivideByZero;
                        }
                        if a == i64::MIN && b == -1 {
                            do yeet Trap::IntegerOverflow;
                        }
                        push!((a / b) as u64);
                    }
                    Op::I64DivU => {
                        let b = pop!();
                        let a = pop!();
                        if b == 0 {
                            do yeet Trap::DivideByZero;
                        }
                        push!(a / b);
                    }
                    Op::I64RemS => {
                        let b = pop!() as i64;
                        let a = pop!() as i64;
                        if b == 0 {
                            do yeet Trap::RemainderByZero;
                        }
                        push!(a.wrapping_rem(b) as u64);
                    }
                    Op::I64RemU => {
                        let b = pop!();
                        let a = pop!();
                        if b == 0 {
                            do yeet Trap::RemainderByZero;
                        }
                        push!(a % b);
                    }
                    Op::I64And => binop64!(|a, b| a & b),
                    Op::I64Or => binop64!(|a, b| a | b),
                    Op::I64Xor => binop64!(|a, b| a ^ b),
                    Op::I64Shl => binop64!(|a, b| a << (b % 64)),
                    Op::I64ShrS => binop64!(|a, b| ((a as i64) >> (b % 64)) as u64),
                    Op::I64ShrU => binop64!(|a, b| a >> (b % 64)),
                    Op::I64Rotl => binop64!(|a, b| a.rotate_left((b % 64) as u32)),
                    Op::I64Rotr => binop64!(|a, b| a.rotate_right((b % 64) as u32)),
                    Op::I64Extend8S => {
                        let a = pop!();
                        push!(i64::from(a as u8 as i8) as u64);
                    }
                    Op::I64Extend16S => {
                        let a = pop!();
                        push!(i64::from(a as u16 as i16) as u64);
                    }
                    Op::I64Extend32S => {
                        let a = pop!();
                        push!(i64::from(a as u32 as i32) as u64);
                    }

                    Op::F32Eq => cmpf32!(|a, b| a == b),
                    Op::F32Ne => cmpf32!(|a, b| a != b),
                    Op::F32Lt => cmpf32!(|a, b| a < b),
                    Op::F32Gt => cmpf32!(|a, b| a > b),
                    Op::F32Le => cmpf32!(|a, b| a <= b),
                    Op::F32Ge => cmpf32!(|a, b| a >= b),
                    Op::F32Abs => unf32!(f32::abs),
                    Op::F32Neg => unf32!(|a| -a),
                    Op::F32Ceil => unf32!(f32::ceil),
                    Op::F32Floor => unf32!(f32::floor),
                    Op::F32Trunc => unf32!(f32::trunc),
                    Op::F32Nearest => unf32!(f32::round_ties_even),
                    Op::F32Sqrt => unf32!(f32::sqrt),
                    Op::F32Add => binf32!(|a, b| a + b),
                    Op::F32Sub => binf32!(|a, b| a - b),
                    Op::F32Mul => binf32!(|a, b| a * b),
                    Op::F32Div => binf32!(|a, b| a / b),
                    Op::F32Min => binf32!(min32),
                    Op::F32Max => binf32!(max32),
                    Op::F32Copysign => binf32!(f32::copysign),

                    Op::F64Eq => cmpf64!(|a, b| a == b),
                    Op::F64Ne => cmpf64!(|a, b| a != b),
                    Op::F64Lt => cmpf64!(|a, b| a < b),
                    Op::F64Gt => cmpf64!(|a, b| a > b),
                    Op::F64Le => cmpf64!(|a, b| a <= b),
                    Op::F64Ge => cmpf64!(|a, b| a >= b),
                    Op::F64Abs => unf64!(f64::abs),
                    Op::F64Neg => unf64!(|a| -a),
                    Op::F64Ceil => unf64!(f64::ceil),
                    Op::F64Floor => unf64!(f64::floor),
                    Op::F64Trunc => unf64!(f64::trunc),
                    Op::F64Nearest => unf64!(f64::round_ties_even),
                    Op::F64Sqrt => unf64!(f64::sqrt),
                    Op::F64Add => binf64!(|a, b| a + b),
                    Op::F64Sub => binf64!(|a, b| a - b),
                    Op::F64Mul => binf64!(|a, b| a * b),
                    Op::F64Div => binf64!(|a, b| a / b),
                    Op::F64Min => binf64!(min64),
                    Op::F64Max => binf64!(max64),
                    Op::F64Copysign => binf64!(f64::copysign),

                    Op::I32WrapI64 => {
                        let a = pop!();
                        push!(u64::from(a as u32));
                    }
                    Op::I32TruncF32S => {
                        let a = f32::from_bits(pop32!());
                        push!(u64::from(trunc_i32_s(f64::from(a))? as u32));
                    }
                    Op::I32TruncF32U => {
                        let a = f32::from_bits(pop32!());
                        push!(u64::from(trunc_i32_u(f64::from(a))?));
                    }
                    Op::I32TruncF64S => {
                        let a = f64::from_bits(pop!());
                        push!(u64::from(trunc_i32_s(a)? as u32));
                    }
                    Op::I32TruncF64U => {
                        let a = f64::from_bits(pop!());
                        push!(u64::from(trunc_i32_u(a)?));
                    }
                    Op::I64ExtendI32S => {
                        let a = pop32!();
                        push!(i64::from(a as i32) as u64);
                    }
                    Op::I64ExtendI32U => {
                        let a = pop32!();
                        push!(u64::from(a));
                    }
                    Op::I64TruncF32S => {
                        let a = f32::from_bits(pop32!());
                        push!(trunc_i64_s(f64::from(a))? as u64);
                    }
                    Op::I64TruncF32U => {
                        let a = f32::from_bits(pop32!());
                        push!(trunc_i64_u(f64::from(a))?);
                    }
                    Op::I64TruncF64S => {
                        let a = f64::from_bits(pop!());
                        push!(trunc_i64_s(a)? as u64);
                    }
                    Op::I64TruncF64U => {
                        let a = f64::from_bits(pop!());
                        push!(trunc_i64_u(a)?);
                    }
                    Op::F32ConvertI32S => {
                        let a = pop32!() as i32;
                        push!(u64::from((a as f32).to_bits()));
                    }
                    Op::F32ConvertI32U => {
                        let a = pop32!();
                        push!(u64::from((a as f32).to_bits()));
                    }
                    Op::F32ConvertI64S => {
                        let a = pop!() as i64;
                        push!(u64::from((a as f32).to_bits()));
                    }
                    Op::F32ConvertI64U => {
                        let a = pop!();
                        push!(u64::from((a as f32).to_bits()));
                    }
                    Op::F32DemoteF64 => {
                        let a = f64::from_bits(pop!());
                        push!(u64::from((a as f32).to_bits()));
                    }
                    Op::F64ConvertI32S => {
                        let a = pop32!() as i32;
                        push!(f64::from(a).to_bits());
                    }
                    Op::F64ConvertI32U => {
                        let a = pop32!();
                        push!(f64::from(a).to_bits());
                    }
                    Op::F64ConvertI64S => {
                        let a = pop!() as i64;
                        push!((a as f64).to_bits());
                    }
                    Op::F64ConvertI64U => {
                        let a = pop!();
                        push!((a as f64).to_bits());
                    }
                    Op::F64PromoteF32 => {
                        let a = f32::from_bits(pop32!());
                        push!(f64::from(a).to_bits());
                    }
                    Op::I32ReinterpretF32 | Op::F32ReinterpretI32 => {
                        let a = pop32!();
                        push!(u64::from(a));
                    }
                    Op::I64ReinterpretF64 | Op::F64ReinterpretI64 => {}
                    Op::I32TruncSatF32S => {
                        let a = f32::from_bits(pop32!());
                        push!(u64::from(sat_i32_s(f64::from(a)) as u32));
                    }
                    Op::I32TruncSatF32U => {
                        let a = f32::from_bits(pop32!());
                        push!(u64::from(sat_i32_u(f64::from(a))));
                    }
                    Op::I32TruncSatF64S => {
                        let a = f64::from_bits(pop!());
                        push!(u64::from(sat_i32_s(a) as u32));
                    }
                    Op::I32TruncSatF64U => {
                        let a = f64::from_bits(pop!());
                        push!(u64::from(sat_i32_u(a)));
                    }
                    Op::I64TruncSatF32S => {
                        let a = f32::from_bits(pop32!());
                        push!(sat_i64_s(f64::from(a)) as u64);
                    }
                    Op::I64TruncSatF32U => {
                        let a = f32::from_bits(pop32!());
                        push!(sat_i64_u(f64::from(a)));
                    }
                    Op::I64TruncSatF64S => {
                        let a = f64::from_bits(pop!());
                        push!(sat_i64_s(a) as u64);
                    }
                    Op::I64TruncSatF64U => {
                        let a = f64::from_bits(pop!());
                        push!(sat_i64_u(a));
                    }
                }
            };
            if let Err(trap) = stepped {
                if let Some(frame) = frames.last_mut() {
                    frame.pc = pc;
                }
                return Err(trap);
            }
        }
    }
}

// What the loop leans on

/// A branch moving the label's results down to where the target expects them.
///
/// Both heights count from the body's operand base, its frame base plus its locals.
fn jump(
    code: &Code,
    index: u32,
    nums: &mut Vec<u64>,
    engine: &mut Engine,
    num_base: u32,
    ref_base: u32,
) -> u32 {
    adjust(
        code.jumps[index as usize],
        code,
        nums,
        engine,
        num_base,
        ref_base,
    )
}

/// The move itself, which a `br_on_cast` needs too, its record carries its own [`Jump`].
fn adjust(
    record: Jump,
    code: &Code,
    nums: &mut Vec<u64>,
    engine: &mut Engine,
    num_base: u32,
    ref_base: u32,
) -> u32 {
    let Jump {
        pc,
        num_height,
        ref_height,
        num_arity,
        ref_arity,
        ..
    } = record;
    let arity = num_arity as usize;
    let want = (num_base + code.num_locals + num_height) as usize;
    let from = nums.len() - arity;
    if want != from {
        nums.copy_within(from.., want);
    }
    nums.truncate(want + arity);
    if ref_arity > 0 || code.ref_frame() > 0 {
        let stack = &mut engine.wasm_mut().refs;
        let arity = ref_arity as usize;
        let want = (ref_base + code.ref_locals + ref_height) as usize;
        let from = stack.len() - arity;
        if want != from {
            stack.copy_within(from.., want);
        }
        stack.truncate(want + arity);
    }
    pc
}

/// Looks for something that will catch a value in flight, and unwinds to it.
///
/// Frame by frame, the innermost covering `try_table` whose clause wants it, frames without one
/// dropped. A region is `start < pc <= end`, since `pc` is past the throw.
pub(super) fn unwind(
    engine: &mut Engine,
    frames: &mut Vec<Frame>,
    nums: &mut Vec<u64>,
    thrown: Value,
) -> Option<()> {
    // A terminated program is not caught by anything, wasm's handlers included, and neither is a
    // trap thrown back in through an import.
    if engine.is_terminating() || crate::builtins::wasm::uncatchable(engine, thrown) {
        return None;
    }
    while let Some(frame) = frames.last() {
        let (module, body, instance) = (Rc::clone(&frame.module), frame.body, frame.instance);
        let (pc, num_base, ref_base) = (frame.pc, frame.num_base, frame.ref_base);
        let code = &module.codes[body as usize];
        // The covering regions, innermost first, a `delegate` skipping to where it says.
        let mut found = None;
        let mut limit = u32::MAX;
        for index in (0..code.handlers.len()).rev() {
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
            if let Some(catch) = handler
                .catches
                .iter()
                .find(|catch| matches(engine, instance, catch.tag, thrown))
            {
                found = Some(*catch);
                break;
            }
        }
        if let Some(catch) = found {
            // The handler's stack is what the block it belongs to had, plus what the exception
            // carries, the values first, and the exception itself when the clause asked for it.
            let payload = (catch.tag != u32::MAX)
                .then(|| super::runtime::exception_of(engine, thrown))
                .flatten();
            nums.truncate((num_base + code.num_locals + catch.num_height) as usize);
            {
                let stack = &mut engine.wasm_mut().refs;
                stack.truncate((ref_base + code.ref_locals + catch.ref_height) as usize);
            }
            // The legacy `catch` keeps the exception underneath what it carries, where a `rethrow`
            // knows to look. A `try_table` clause that asked for it gets it on top.
            if catch.with_ref && catch.beneath {
                engine.wasm_mut().refs.push(thrown);
            }
            if let Some(index) = payload {
                let (values, references) = {
                    let held = &engine.wasm().exceptions[index as usize];
                    (held.nums.clone(), held.refs.clone())
                };
                nums.extend_from_slice(&values);
                engine.wasm_mut().refs.extend_from_slice(&references);
            } else if catch.tag != u32::MAX
                && super::runtime::is_js_tag(engine, instance, catch.tag)
            {
                // What JavaScript threw is the JS tag's one value.
                engine.wasm_mut().refs.push(thrown);
            }
            if catch.with_ref && !catch.beneath {
                engine.wasm_mut().refs.push(thrown);
            }
            frames.last_mut().expect("checked above").pc = catch.pc;
            return Some(());
        }
        nums.truncate(num_base as usize);
        engine.wasm_mut().refs.truncate(ref_base as usize);
        frames.pop();
    }
    None
}

/// Whether a clause wants this exception, `catch_all` everything, a tag only its own.
pub(crate) fn matches(engine: &Engine, instance: u32, tag: u32, thrown: Value) -> bool {
    if tag == u32::MAX {
        return true;
    }
    let wanted = engine.wasm().instances[instance as usize].tags[tag as usize];
    match super::runtime::exception_of(engine, thrown) {
        Some(index) => engine.wasm().exceptions[index as usize].tag == wanted,
        // A value JavaScript threw, the JS tag's to catch, and nobody else's.
        None => engine.wasm().js_tag == Some(wanted),
    }
}

/// Pushes a call's frame, or runs a host import and says so.
///
/// A suspendable run keeps calls interpreted ([`tier::run_on_stack_in_run`]), stopping at a
/// `WebAssembly.Suspending` import ([`jspi::suspends_here`]).
///
/// [`tier::run_on_stack_in_run`]: super::tier::run_on_stack_in_run
/// [`jspi::suspends_here`]: super::jspi::suspends_here
fn enter(
    engine: &mut Engine,
    frames: &mut Vec<Frame>,
    nums: &mut Vec<u64>,
    target: u32,
) -> Result<bool, Trap> {
    let entry = engine.wasm().funcs[target as usize].kind.clone();
    match entry {
        FuncKind::Wasm {
            module,
            body,
            instance,
        } => {
            // Machine code runs without an interpreter frame, this run's frames first made visible
            // to traces.
            if !engine.wasm().no_tier {
                publish(engine, frames);
                let compiled = super::tier::run_on_stack_in_run(engine, target, nums);
                withdraw(engine);
                if let Some(outcome) = compiled {
                    outcome?;
                    return Ok(false);
                }
            }
            let code = &module.codes[body as usize];
            if frames.len() >= MAX_DEPTH
                || nums.len() + code.num_locals as usize > MAX_WORDS
                || engine.wasm().refs.len() + code.ref_locals as usize > MAX_WORDS
            {
                // The callee, which there was no room to start, is the trace's innermost frame.
                if let Some(place) = super::runtime::WasmPlace::entry(engine, target) {
                    place.trapped_here(engine);
                }
                return Err(Trap::StackOverflow);
            }
            let num_base = nums.len() as u32 - code.num_params;
            nums.resize(num_base as usize + code.num_locals as usize, 0);
            let ref_base = {
                let stack = &mut engine.wasm_mut().refs;
                let base = stack.len() as u32 - code.ref_params;
                stack.resize(base as usize + code.ref_locals as usize, Value::NULL);
                base
            };
            frames.push(Frame {
                module,
                body,
                instance,
                pc: 0,
                num_base,
                ref_base,
            });
            Ok(true)
        }
        FuncKind::Host { .. } => {
            publish(engine, frames);
            let outcome =
                if let Some(stopped) = super::jspi::suspends_here(engine, target, nums, false) {
                    stopped
                } else {
                    let ref_base = engine.wasm().refs.len() as u32;
                    super::runtime::call_host(engine, target, nums, ref_base).map(|()| false)
                };
            withdraw(engine);
            outcome
        }
    }
}

/// A tail call, the callee takes the caller's place rather than standing on it.
fn tail(
    engine: &mut Engine,
    frames: &mut Vec<Frame>,
    nums: &mut Vec<u64>,
    target: u32,
    code: &Code,
    num_base: u32,
    ref_base: u32,
) -> Result<(), Trap> {
    let entry = engine.wasm().funcs[target as usize].kind.clone();
    match entry {
        FuncKind::Wasm {
            module,
            body,
            instance,
        } => {
            let callee = &module.codes[body as usize];
            let arity = callee.num_params as usize;
            let from = nums.len() - arity;
            nums.copy_within(from.., num_base as usize);
            nums.truncate(num_base as usize + arity);
            nums.resize(num_base as usize + callee.num_locals as usize, 0);
            {
                let stack = &mut engine.wasm_mut().refs;
                let arity = callee.ref_params as usize;
                let from = stack.len() - arity;
                stack.copy_within(from.., ref_base as usize);
                stack.truncate(ref_base as usize + arity);
                stack.resize(ref_base as usize + callee.ref_locals as usize, Value::NULL);
            }
            frames.pop();
            frames.push(Frame {
                module,
                body,
                instance,
                pc: 0,
                num_base,
                ref_base,
            });
        }
        FuncKind::Host { .. } => {
            // The frame stays while the run waits, its resume being this call's return
            // (`jspi::resume`).
            publish(engine, frames);
            let stopped = super::jspi::suspends_here(engine, target, nums, true);
            withdraw(engine);
            if let Some(stopped) = stopped {
                return match stopped {
                    // Thrown before anything was suspended, the frame is gone, as a tail call's is.
                    Err(Trap::Host(thrown)) => {
                        frames.pop();
                        Err(Trap::Host(thrown))
                    }
                    other => other.map(|_| ()),
                };
            }
            // The caller's frame is gone before a tail-called host runs, so its throw reaches the
            // frames below.
            frames.pop();
            publish(engine, frames);
            let host_refs = engine.wasm().refs.len() as u32;
            let called = super::runtime::call_host(engine, target, nums, host_refs);
            withdraw(engine);
            called?;
            // The host's results are the caller's, so this is a return.
            return_results(engine, nums, code, num_base, ref_base);
        }
    }
    Ok(())
}

/// Moves a body's results down to where its locals began, as `return` does.
pub(super) fn return_results(
    engine: &mut Engine,
    nums: &mut Vec<u64>,
    code: &Code,
    num_base: u32,
    ref_base: u32,
) {
    let results = code.num_results as usize;
    let from = nums.len() - results;
    nums.copy_within(from.., num_base as usize);
    nums.truncate(num_base as usize + results);
    let stack = &mut engine.wasm_mut().refs;
    let refs = code.ref_results as usize;
    let from = stack.len() - refs;
    stack.copy_within(from.., ref_base as usize);
    stack.truncate(ref_base as usize + refs);
}

/// An aggregate, cast or `i31` instruction on the two stacks.
///
/// For the loop and the compiled shim, [`tier`]'s `wasm_gc`. `br_on_cast` is the loop's own.
///
/// [`tier`]: super::tier
pub(super) fn gc_step(
    engine: &mut Engine,
    module: &Compiled,
    instance: u32,
    code: &Code,
    op: Op,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    let pop = |nums: &mut Vec<u64>| nums.pop().expect("validation counted the stack");
    let pop32 = |nums: &mut Vec<u64>| pop(nums) as u32;
    // A due collection is taken before an aggregate is made, the operands where the collector reads
    // them, and one that found the heap past its budget refuses it, as `tier::wasm_refill` does.
    if (engine.gc_pending || engine.heap_full)
        && matches!(
            op,
            Op::StructNew(_)
                | Op::StructNewDefault(_)
                | Op::ArrayNew(_)
                | Op::ArrayNewDefault(_)
                | Op::ArrayNewFixed(_)
                | Op::ArrayNewData(_)
                | Op::ArrayNewElem(_)
        )
    {
        if engine.gc_pending {
            engine.collect();
        }
        if engine.heap_full && engine.heap_still_full() {
            let error = engine.heap_limit_error();
            return Err(Trap::Host(error));
        }
    }
    match op {
        Op::StructNew(index) | Op::StructNewDefault(index) => {
            let Some(layout) = module.layouts[index as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            // Made first, with the operands still on the stacks where the collector sees them, and
            // filled from them after, the fields are there in declaration order within each.
            let made = super::runtime::new_struct(engine, &layout);
            if matches!(op, Op::StructNew(_)) {
                for (at, place) in layout.cell_places.iter().enumerate().rev() {
                    let (is_ref, field) = (place.is_ref(), layout.fields[at]);
                    let (value, held) = if is_ref {
                        (0, engine.wasm_mut().refs.pop().expect("validated"))
                    } else if super::gc::words(field) == 2 {
                        (super::simd::pop(nums), Value::NULL)
                    } else {
                        (u128::from(super::gc::pack(pop(nums), field)), Value::NULL)
                    };
                    super::gc::set_field(engine, made, &layout, at as u32, value, held)?;
                }
            }
            engine.wasm_mut().refs.push(made);
        }
        Op::StructGet(pair) | Op::StructGetS(pair) | Op::StructGetU(pair) => {
            let both = code.pairs[pair as usize];
            let Some(layout) = module.layouts[both.first as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            let signed = matches!(op, Op::StructGetS(_));
            let (is_ref, value, held) =
                super::gc::field(engine, reference, &layout, both.second, signed)?;
            if is_ref {
                engine.wasm_mut().refs.push(held);
            } else if super::gc::words(layout.fields[both.second as usize]) == 2 {
                super::simd::push(nums, value);
            } else {
                nums.push(value as u64);
            }
        }
        Op::StructSet(pair) => {
            let both = code.pairs[pair as usize];
            let Some(layout) = module.layouts[both.first as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let is_ref = layout.cell_places[both.second as usize].is_ref();
            let field = layout.fields[both.second as usize];
            let (value, held) = if is_ref {
                (0, engine.wasm_mut().refs.pop().expect("validated"))
            } else if super::gc::words(field) == 2 {
                (super::simd::pop(nums), Value::NULL)
            } else {
                (u128::from(super::gc::pack(pop(nums), field)), Value::NULL)
            };
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            super::gc::set_field(engine, reference, &layout, both.second, value, held)?;
        }

        Op::ArrayNew(index) | Op::ArrayNewDefault(index) => {
            let Some(layout) = module.layouts[index as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let length = pop32(nums);
            super::gc::checked_length(length, layout.fields[0])?;
            // Made with the filler still on its stack, and filled with it after.
            let made = super::runtime::new_array(engine, &layout, length);
            if matches!(op, Op::ArrayNew(_)) {
                let (value, held) = element_operand(engine, nums, &layout);
                super::gc::fill(engine, made, 0, length, &layout, value, held)?;
            }
            engine.wasm_mut().refs.push(made);
        }
        Op::ArrayNewFixed(pair) => {
            let both = code.pairs[pair as usize];
            let Some(layout) = module.layouts[both.first as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let count = both.second;
            let made = super::runtime::new_array(engine, &layout, count);
            for at in (0..count).rev() {
                let (value, held) = element_operand(engine, nums, &layout);
                super::gc::set_element(engine, made, at, &layout, value, held)?;
            }
            engine.wasm_mut().refs.push(made);
        }

        Op::ArrayNewData(pair) => {
            let both = code.pairs[pair as usize];
            let Some(layout) = module.layouts[both.first as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let length = pop32(nums);
            let offset = pop32(nums);
            let value =
                super::gc::array_from_data(engine, instance, &layout, both.second, offset, length)?;
            engine.wasm_mut().refs.push(value);
        }
        Op::ArrayNewElem(pair) => {
            let both = code.pairs[pair as usize];
            let Some(layout) = module.layouts[both.first as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let length = pop32(nums);
            let offset = pop32(nums);
            let value =
                super::gc::array_from_elem(engine, instance, &layout, both.second, offset, length)?;
            engine.wasm_mut().refs.push(value);
        }
        Op::ArrayGet(index) | Op::ArrayGetS(index) | Op::ArrayGetU(index) => {
            let Some(layout) = module.layouts[index as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let at = pop32(nums);
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            let signed = matches!(op, Op::ArrayGetS(_));
            let (is_ref, value, held) = super::gc::element(engine, reference, at, &layout, signed)?;
            if is_ref {
                engine.wasm_mut().refs.push(held);
            } else if super::gc::words(layout.fields[0]) == 2 {
                super::simd::push(nums, value);
            } else {
                nums.push(value as u64);
            }
        }
        Op::ArraySet(index) => {
            let Some(layout) = module.layouts[index as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let (value, held) = element_operand(engine, nums, &layout);
            let at = pop32(nums);
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            super::gc::set_element(engine, reference, at, &layout, value, held)?;
        }
        Op::ArrayLen => {
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            let length = super::gc::length(engine, reference)?;
            nums.push(u64::from(length));
        }
        Op::ArrayFill(index) => {
            let Some(layout) = module.layouts[index as usize].clone() else {
                return Err(Trap::Unreachable);
            };
            let count = pop32(nums);
            let (value, held) = element_operand(engine, nums, &layout);
            let at = pop32(nums);
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            super::gc::fill(engine, reference, at, count, &layout, value, held)?;
        }

        Op::ArrayCopy => {
            let count = pop32(nums);
            let from = pop32(nums);
            let source = engine.wasm_mut().refs.pop().expect("validated");
            let to = pop32(nums);
            let destination = engine.wasm_mut().refs.pop().expect("validated");
            super::gc::copy(engine, destination, to, source, from, count)?;
        }
        Op::ArrayInitData(pair) | Op::ArrayInitElem(pair) => {
            let both = code.pairs[pair as usize];
            let count = pop32(nums);
            let from = pop32(nums);
            let to = pop32(nums);
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            let data = matches!(op, Op::ArrayInitData(_));
            super::gc::init_from_segment(
                engine,
                instance,
                reference,
                to,
                both.second,
                from,
                count,
                data,
            )?;
        }

        Op::RefTest(index) => {
            let target = code.casts[index as usize];
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            nums.push(u64::from(super::gc::type_test(engine, reference, target)));
        }
        Op::RefCast(index) => {
            let target = code.casts[index as usize];
            let reference = *engine.wasm().refs.last().expect("validated");
            if !super::gc::type_test(engine, reference, target) {
                return Err(Trap::CastFailure);
            }
        }
        Op::AnyConvertExtern => {
            let value = engine.wasm_mut().refs.pop().expect("validated");
            let boxed = super::gc::internalize(engine, value);
            engine.wasm_mut().refs.push(boxed);
        }
        Op::ExternConvertAny => {
            let value = engine.wasm_mut().refs.pop().expect("validated");
            let bare = super::gc::externalise(engine, value);
            engine.wasm_mut().refs.push(bare);
        }
        Op::RefI31 => {
            let value = pop32(nums);
            engine.wasm_mut().refs.push(super::gc::i31(value));
        }
        Op::I31GetS | Op::I31GetU => {
            let reference = engine.wasm_mut().refs.pop().expect("validated");
            if reference == Value::NULL {
                return Err(Trap::NullReference);
            }
            // Held signed, which is what JavaScript is handed.
            let held = reference.as_number() as i32 as u32;
            let value = if matches!(op, Op::I31GetS) {
                held
            } else {
                held & 0x7fff_ffff
            };
            nums.push(u64::from(value));
        }

        _ => unreachable!("not a struct, array, cast or i31 instruction: {op:?}"),
    }
    Ok(())
}

/// The value an array instruction stores, off its element type's stack, narrowed to fit.
fn element_operand(
    engine: &mut Engine,
    nums: &mut Vec<u64>,
    layout: &super::runtime::Layout,
) -> (u128, Value) {
    let field = layout.fields[0];
    if layout.cell_places[0].is_ref() {
        (0, engine.wasm_mut().refs.pop().expect("validated"))
    } else if super::gc::words(field) == 2 {
        (super::simd::pop(nums), Value::NULL)
    } else {
        let raw = nums.pop().expect("validation counted the stack");
        (u128::from(super::gc::pack(raw, field)), Value::NULL)
    }
}

/// Resolves a table call, its entry present and of the call's type or a descendant.
fn indirect(
    engine: &Engine,
    instance: u32,
    table: u32,
    element: u64,
    module: &Rc<Compiled>,
    type_index: u32,
) -> Result<u32, Trap> {
    // The tier's rule, in the one place it is written.
    super::runtime::resolve_indirect(
        engine,
        instance,
        table,
        element,
        module.canonical[type_index as usize],
    )
}

/// Where a memory's bytes are, and how many there are.
///
/// # Safety
/// The pointer is into the `Vec<u8>` behind an `ArrayBuffer` the instance holds, or into a shared
/// memory's reservation. It stays valid until something resizes that vector, which only
/// `memory.grow` does, or until the buffer is freed, which cannot happen while the instance is
/// reachable, and it is, from the frame that is running. Every caller re-takes the span after a
/// `memory.grow` and after any call into the host. A shared memory never moves at all. Another
/// agent growing it only makes the length here short, which [`Window::place`] asks again about.
fn span(engine: &mut Engine, instance: u32, memory: u32) -> Window {
    super::runtime::memory_window(engine, instance, memory)
}

/// A load, with the specified bounds check and nothing else.
///
/// A shared memory is read by one atomic access of the load's width where aligned.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn load(window: Window, address: u64, offset: u64, kind: LoadKind) -> Result<u64, Trap> {
    let width = kind.width();
    let Some(at) = window.place(address, offset, width) else {
        return Err(Trap::OutOfBounds);
    };
    let raw = if window.is_shared() {
        // SAFETY: `place` checked the range. Shared bytes are read atomically.
        unsafe { crate::heap::shared::load_word(at, width as usize) }
    } else {
        // SAFETY: `place` checked `at + width` against the memory's length, and the window is this
        // memory's bytes, which nothing can have moved since it was taken, see `span`.
        unsafe {
            match width {
                1 => u64::from(at.read()),
                2 => u64::from(u16::from_le_bytes(at.cast::<[u8; 2]>().read())),
                4 => u64::from(u32::from_le_bytes(at.cast::<[u8; 4]>().read())),
                _ => u64::from_le_bytes(at.cast::<[u8; 8]>().read()),
            }
        }
    };
    Ok(match kind {
        LoadKind::I32S8 => u64::from(i32::from(raw as u8 as i8) as u32),
        LoadKind::I32S16 => u64::from(i32::from(raw as u16 as i16) as u32),
        LoadKind::I64S8 => i64::from(raw as u8 as i8) as u64,
        LoadKind::I64S16 => i64::from(raw as u16 as i16) as u64,
        LoadKind::I64S32 => i64::from(raw as u32 as i32) as u64,
        // Every other load is zero-extended, which `raw` already is.
        LoadKind::I32
        | LoadKind::F32
        | LoadKind::I64
        | LoadKind::F64
        | LoadKind::I32U8
        | LoadKind::I32U16
        | LoadKind::I64U8
        | LoadKind::I64U16
        | LoadKind::I64U32 => raw,
    })
}

/// A vector load or store, which is the same bounds check and then a shape.
///
/// The widening loads read half a vector and spread it over the lanes. The splats read one lane and
/// repeat it. The lane forms touch a single lane of a vector that is already on the stack.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn vector_memory(
    code: u16,
    window: Window,
    offset: u64,
    lane: u8,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    use super::simd;
    // Everything but a plain store leaves the address under whatever else it needs, so the operands
    // come off in the order the validator put them on.
    let storing = code == 11 || (88..=91).contains(&code);
    let held = (storing || (84..=87).contains(&code)).then(|| simd::pop(nums));
    let address = nums.pop().unwrap_or(0);
    let width: u64 = match code {
        0 | 11 => 16,
        1..=6 | 10 | 87 | 91 | 93 => 8,
        7 | 84 | 88 => 1,
        8 | 85 | 89 => 2,
        _ => 4,
    };
    let Some(at) = window.place(address, offset, width) else {
        return Err(Trap::OutOfBounds);
    };
    // The bytes are worked on in a copy of the program's own, read out of the memory first, and for
    // the two stores written back once the copy holds what they store.
    let mut held_bytes = [0u8; 16];
    let bytes = &mut held_bytes[..width as usize];
    // SAFETY: `place` checked the range against the memory. Shared bytes are read atomically.
    unsafe {
        if window.is_shared() {
            crate::heap::shared::relaxed_load(at, bytes);
        } else {
            std::ptr::copy_nonoverlapping(at, bytes.as_mut_ptr(), bytes.len());
        }
    }
    let mut eight = [0u8; 8];
    if width <= 8 {
        eight[..width as usize].copy_from_slice(bytes);
    }
    let word = u64::from_le_bytes(eight);
    let write_back = |bytes: &[u8]| {
        // SAFETY: the range `place` checked, which `bytes` is exactly as long as.
        unsafe {
            if window.is_shared() {
                crate::heap::shared::relaxed_store(at, bytes);
            } else {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            }
        }
    };

    match code {
        0 => {
            let mut sixteen = [0u8; 16];
            sixteen.copy_from_slice(bytes);
            simd::push(nums, u128::from_le_bytes(sixteen));
        }
        11 => {
            let value = held.expect("a store has its vector");
            write_back(&value.to_le_bytes());
        }
        1..=6 => simd::push(nums, simd::widen(word, code)),
        7..=10 => simd::push(nums, simd::splat_bits(word, width)),
        92 => simd::push(nums, u128::from(word as u32)),
        93 => simd::push(nums, u128::from(word)),
        84..=87 => {
            let value = held.expect("a lane load has its vector");
            simd::push(nums, simd::put_lane(value, lane, word, width));
        }
        88..=91 => {
            let value = held.expect("a lane store has its vector");
            let lane_bits = simd::take_lane(value, lane, width);
            write_back(&lane_bits.to_le_bytes()[..width as usize]);
        }
        _ => return Err(Trap::Unreachable),
    }
    Ok(())
}

/// An atomic load, store, read-modify-write, wait or notify.
///
/// Sequentially consistent on the memory's bytes, as another agent may race on the same word.
fn atomic(
    engine: &Engine,
    code: u16,
    window: Window,
    offset: u64,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    use crate::heap::shared::{
        Rmw, atomic_compare_exchange, atomic_load, atomic_rmw, atomic_store,
    };
    if code <= 0x02 {
        return wait_or_notify(engine, code, window, offset, nums);
    }
    let width = atomic_width(code);
    match code {
        // Loads, which are all zero-extending.
        0x10..=0x16 => {
            let address = nums.pop().unwrap_or(0);
            let at = place(window, address, offset, width)?;
            // SAFETY: `place` checked the range and the alignment.
            nums.push(unsafe { atomic_load(at, width as usize) });
        }
        // Stores.
        0x17..=0x1d => {
            let value = nums.pop().unwrap_or(0);
            let address = nums.pop().unwrap_or(0);
            let at = place(window, address, offset, width)?;
            // SAFETY: as the loads.
            unsafe { atomic_store(at, width as usize, value) };
        }
        // Compare and exchange, the old value is left behind whether or not it was replaced, and
        // the expected value is compared as the bytes it would have been stored as.
        0x48..=0x4e => {
            let replacement = nums.pop().unwrap_or(0);
            let expected = nums.pop().unwrap_or(0);
            let address = nums.pop().unwrap_or(0);
            let at = place(window, address, offset, width)?;
            // SAFETY: as the loads.
            nums.push(unsafe {
                atomic_compare_exchange(at, width as usize, expected, replacement)
            });
        }
        // And the six read-modify-writes, in blocks of seven widths.
        _ => {
            let operand = nums.pop().unwrap_or(0);
            let address = nums.pop().unwrap_or(0);
            let at = place(window, address, offset, width)?;
            let op = match (code - 0x1e) / 7 {
                0 => Rmw::Add,
                1 => Rmw::Sub,
                2 => Rmw::And,
                3 => Rmw::Or,
                4 => Rmw::Xor,
                _ => Rmw::Exchange,
            };
            // SAFETY: as the loads.
            nums.push(unsafe { atomic_rmw(at, width as usize, op, operand) });
        }
    }
    Ok(())
}

/// `memory.atomic.notify` and the waits, operands above the address, answering a number.
fn wait_or_notify(
    engine: &Engine,
    code: u16,
    window: Window,
    offset: u64,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    if code == 0x00 {
        let count = nums.pop().unwrap_or(0) as u32;
        let address = nums.pop().unwrap_or(0);
        nums.push(u64::from(super::runtime::atomic_notify(
            window, address, offset, count,
        )?));
        return Ok(());
    }
    let timeout = nums.pop().unwrap_or(0) as i64;
    let expected = nums.pop().unwrap_or(0);
    let address = nums.pop().unwrap_or(0);
    let width = if code == 0x02 { 8 } else { 4 };
    let answer =
        super::runtime::atomic_wait(engine, window, address, offset, expected, timeout, width)?;
    nums.push(u64::from(answer));
    Ok(())
}

/// How many bytes an atomic instruction touches.
pub(super) fn atomic_width(code: u16) -> u64 {
    match code {
        0x10 | 0x17 => 4,
        0x11 | 0x18 => 8,
        0x12 | 0x14 | 0x19 | 0x1b => 1,
        0x13 | 0x15 | 0x1a | 0x1c => 2,
        0x16 | 0x1d => 4,
        _ => {
            // The read-modify-writes run in blocks of seven, i32, i64, and then the narrow forms.
            match (code - 0x1e) % 7 {
                0 => 4,
                1 => 8,
                2 | 4 => 1,
                3 | 5 => 2,
                _ => 4,
            }
        }
    }
}

/// Where an atomic access lands, see [`Window::atomic_place`].
fn place(window: Window, address: u64, offset: u64, width: u64) -> Result<*mut u8, Trap> {
    window.atomic_place(address, offset, width)
}

/// A store with the same bounds check, atomic on shared memory where aligned.
fn store(
    window: Window,
    address: u64,
    offset: u64,
    kind: StoreKind,
    value: u64,
) -> Result<(), Trap> {
    let width = kind.width();
    let Some(at) = window.place(address, offset, width) else {
        return Err(Trap::OutOfBounds);
    };
    if window.is_shared() {
        // SAFETY: `place` checked the range. Shared bytes are written atomically.
        unsafe { crate::heap::shared::store_word(at, width as usize, value) };
        return Ok(());
    }
    let bytes = value.to_le_bytes();
    // SAFETY: as `load`.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, width as usize) };
    Ok(())
}

/// wasm's `min`, NaN-propagating and ordering `-0` below `+0`, unlike Rust's.
pub(crate) fn min32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a < b { a } else { b }
}

pub(crate) fn max32(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return f32::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_positive() { a } else { b };
    }
    if a > b { a } else { b }
}

pub(crate) fn min64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_negative() { a } else { b };
    }
    if a < b { a } else { b }
}

pub(crate) fn max64(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a == 0.0 && b == 0.0 {
        return if a.is_sign_positive() { a } else { b };
    }
    if a > b { a } else { b }
}

/// The trapping conversions, checked against the exact float bounds before the cast.
///
/// NaN and out of range are one trap.
fn trunc_i32_s(value: f64) -> Result<i32, Trap> {
    let value = value.trunc();
    if value.is_nan() || value < -2_147_483_648.0 || value > 2_147_483_647.0 {
        return Err(Trap::InvalidConversion);
    }
    Ok(value as i32)
}

fn trunc_i32_u(value: f64) -> Result<u32, Trap> {
    let value = value.trunc();
    if value.is_nan() || value <= -1.0 || value > 4_294_967_296.0 - 1.0 {
        return Err(Trap::InvalidConversion);
    }
    Ok(value as u32)
}

fn trunc_i64_s(value: f64) -> Result<i64, Trap> {
    let value = value.trunc();
    if value.is_nan()
        || value < -9_223_372_036_854_775_808.0
        || value >= 9_223_372_036_854_775_808.0
    {
        return Err(Trap::InvalidConversion);
    }
    Ok(value as i64)
}

fn trunc_i64_u(value: f64) -> Result<u64, Trap> {
    let value = value.trunc();
    if value.is_nan() || value <= -1.0 || value >= 18_446_744_073_709_551_616.0 {
        return Err(Trap::InvalidConversion);
    }
    Ok(value as u64)
}

/// The saturating ones, which trap at nothing, as Rust's `as` already behaves.
fn sat_i32_s(value: f64) -> i32 {
    value as i32
}

fn sat_i32_u(value: f64) -> u32 {
    value as u32
}

fn sat_i64_s(value: f64) -> i64 {
    value as i64
}

fn sat_i64_u(value: f64) -> u64 {
    value as u64
}
