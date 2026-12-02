// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The ways between Rust and compiled code, made once per process.
//!
//! `enter` is the one way in, for the interpreter, `Engine::call` and every native that calls back.
//! It sets the two thread-wide registers, lays out the receiver and the arguments, and calls the
//! entry. Every `fn(…)` signature here follows [`jit_abi`].
//!
//! [`jit_abi`]: crate::jit_abi

use super::convention::Convention;
use crate::abi::World;

#[cfg(target_arch = "aarch64")]
pub(crate) use super::thunks_arm64::deopt;
#[cfg(target_arch = "x86_64")]
pub(crate) use super::thunks_x64::deopt;

/// `fn(world, entry, callee, argc, args, new_target) -> u64`, the way into compiled code.
///
/// `args` is the receiver and then `argc` arguments.
pub type Enter = crate::jit_fn!(unsafe fn(*mut World, usize, u64, u64, *const u64, u64) -> u64);

/// Makes the [`Enter`] thunk, from Rust into compiled code by the convention.
///
/// Throws through `stack_overflow`, `fn(engine) -> u64`, where the arguments would not fit above
/// the stack limit.
pub(crate) fn enter<M: Convention>(stack_overflow: usize) -> Option<Vec<u8>> {
    use crate::native::machine::{Cond, STACK_PAGE, probes_stack};
    let mut asm = M::new();
    let [world, entry, callee, argc, args, new_target] = [
        M::ARG[0],
        M::ARG[1],
        M::ARG[2],
        M::ARG[3],
        M::ARG[4],
        M::ARG[5],
    ];
    let kept = (8 * M::ENTER_KEEPS.len() as u32).next_multiple_of(16);
    let (overflow, out) = (asm.label(), asm.label());
    asm.push_frame_record();
    asm.sub_sp(kept);
    for (at, &reg) in M::ENTER_KEEPS.iter().enumerate() {
        asm.str(reg, M::SP, 8 * at as i32);
    }
    asm.mov(M::JS_WORLD, world);
    asm.ldr(M::JS_OBJECTS, M::JS_WORLD, World::OBJECTS);

    // The outgoing area, receiver and arguments a word each, sixteen-aligned, with three
    // temporaries.
    let (words, target, value) = (M::T0, M::T1, M::T2);
    let cursor = words;
    asm.add_imm(words, argc, 2);
    asm.and_imm(words, words, !1)
        .expect("an even mask is a logical immediate");
    asm.lsl_imm(words, words, 3);
    asm.mov_from_sp(target);
    asm.sub(target, target, words);
    // The area must fit above the limit, as it is laid out before any prologue checks. The body
    // checks its own frame.
    asm.ldr(value, M::JS_WORLD, World::STACK_LIMIT);
    asm.cmp(target, value);
    asm.b_cond(Cond::Lo, overflow);
    if probes_stack() {
        // Every page from here down to the area's bottom touched in order, the guard page first.
        let (walk, walked) = (asm.label(), asm.label());
        asm.mov_from_sp(value);
        asm.bind(walk);
        asm.subs_imm(value, value, STACK_PAGE);
        asm.cmp(value, target);
        asm.b_cond(Cond::Lo, walked);
        asm.touch(value);
        asm.b(walk);
        asm.bind(walked);
    }
    asm.mov_to_sp(target);
    asm.zero(cursor);
    let copy = asm.label();
    asm.bind(copy);
    asm.ldr_indexed(value, args, cursor);
    asm.str_indexed(value, target, cursor);
    asm.add_imm(cursor, cursor, 1);
    asm.cmp(cursor, argc);
    asm.b_cond(Cond::Ls, copy);

    // The convention's registers, each moved before its register is written.
    asm.mov(M::T4, entry);
    asm.mov(M::CALLEE, callee);
    asm.mov(M::ARGC, argc);
    asm.mov(M::NEW_TARGET, new_target);
    asm.blr(M::T4);

    // Back to the saved registers, which are `kept` bytes below the frame record.
    asm.bind(out);
    asm.mov(M::T0, M::FP);
    asm.subs_imm(M::T0, M::T0, kept);
    asm.mov_to_sp(M::T0);
    for (at, &reg) in M::ENTER_KEEPS.iter().enumerate() {
        asm.ldr(reg, M::SP, 8 * at as i32);
    }
    asm.pop_frame_record();
    asm.ret();

    // The arguments do not fit, the engine's `RangeError`, its answer `THREW`.
    asm.bind(overflow);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, stack_overflow as u64);
    asm.blr(M::T0);
    asm.b(out);
    asm.finish()
}

/// `fn(engine, callee, argc, args, new_target) -> u64`, what an `adapter` calls.
pub type Called =
    crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64, u64, *const u64, u64) -> u64);

/// Makes a thunk from the convention into a Rust function of the [`Called`] shape.
///
/// For calls of functions without compiled code, the receiver and arguments left where the caller
/// put them.
pub(crate) fn adapter<M: Convention>(target: usize) -> Option<Vec<u8>> {
    let mut asm = M::new();
    asm.push_frame_record();
    // The arguments' address first, then each register moved before it is overwritten.
    asm.mov(M::ARG[3], M::FP);
    asm.add_imm(M::ARG[3], M::ARG[3], abi_receiver());
    asm.mov(M::ARG[4], M::NEW_TARGET);
    asm.mov(M::ARG[2], M::ARGC);
    asm.mov(M::ARG[1], M::CALLEE);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, target as u64);
    asm.blr(M::T0);
    asm.pop_frame_record();
    asm.ret();
    asm.finish()
}

fn abi_receiver() -> u32 {
    crate::abi::frame::RECEIVER as u32
}

/// The most bound arguments, and the most of the caller's behind them, the bound call thunk lays
/// out itself. More are the engine's, so the area stays well inside one stack page.
const BOUND_ARGUMENTS_MOST: u32 = 8;
const BOUND_CALLER_MOST: u32 = 16;

/// Makes the way into calling anything that is not compiled code.
///
/// Bound functions without bound arguments and `f.call(t, …)` are unwrapped and tail-called. A
/// bound function with a few bound arguments is called on an area of the thunk's own, its `this`,
/// its arguments and then the caller's, by this same way in. The rest is the engine's.
pub(crate) fn bound_call<M: Convention>(
    functions: usize,
    function_call: usize,
    fallback: usize,
) -> Option<Vec<u8>> {
    use crate::layout::{
        DATA_FUNCTION, FUNCTION_BOUND, FUNCTION_BOUND_ARGS, FUNCTION_BOUND_TARGET,
        FUNCTION_BOUND_THIS, FUNCTION_BOUND_VALUES, FUNCTION_KIND, FUNCTION_NATIVE,
        FUNCTION_NATIVE_CALL, FUNCTION_SIZE, HANDLE_SHIFT, OBJECT_DATA, OBJECT_FUNCTION_CODE,
        OBJECT_FUNCTION_STATE, TAG_OBJECT, UNDEFINED,
    };
    use crate::native::machine::Cond;
    let mut asm = M::new();
    let (again, other, enter, native, shift, shifted) = (
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
    );
    let (start, with_arguments, bound_copy, caller_copy, laid_out) = (
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
    );
    asm.bind(start);
    asm.push_frame_record();
    // A construct has a `new.target` and is the engine's.
    asm.load64(M::T0, UNDEFINED);
    asm.cmp(M::NEW_TARGET, M::T0);
    asm.b_cond(Cond::Ne, other);
    asm.load32(M::T5, 8);
    asm.bind(again);
    // An object, and a function.
    asm.asr_imm(M::T1, M::CALLEE, 48);
    asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, other);
    asm.add_uxtw(M::T4, M::JS_OBJECTS, M::CALLEE, HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T4, OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T1, DATA_FUNCTION);
    asm.b_cond(Cond::Ne, other);
    // A function of bytecode, a code that is not `NO_CODE`, which one added to is zero.
    asm.ldr_w(M::T2, M::T4, OBJECT_FUNCTION_CODE as i32);
    asm.add_imm_w(M::T1, M::T2, 1);
    asm.cbnz_w(M::T1, enter);
    // A bound function, its state's kind, and no arguments to put before the caller's.
    asm.ldr_w(M::T2, M::T4, OBJECT_FUNCTION_STATE as i32);
    asm.load64(M::T3, functions as u64);
    asm.load32(M::T1, FUNCTION_SIZE as u32);
    asm.umaddl(M::T3, M::T2, M::T1, M::T3);
    asm.ldr_w(M::T1, M::T3, FUNCTION_KIND as i32);
    asm.cmp_imm_w(M::T1, FUNCTION_BOUND);
    asm.b_cond(Cond::Ne, native);
    asm.ldr(M::T1, M::T3, FUNCTION_BOUND_ARGS as i32);
    asm.cbnz(M::T1, with_arguments);
    // Its target called on its `this`.
    asm.ldr(M::T1, M::T3, FUNCTION_BOUND_THIS as i32);
    asm.str(M::T1, M::FP, abi_receiver() as i32);
    asm.ldr_w(M::T1, M::T3, FUNCTION_BOUND_TARGET as i32);
    asm.movz(M::T2, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::CALLEE, M::T2, M::T1);
    asm.subs_imm(M::T5, M::T5, 1);
    asm.b_cond(Cond::Ne, again);
    // The engine's.
    asm.bind(other);
    asm.pop_frame_record();
    asm.load64(M::T0, fallback as u64);
    asm.br(M::T0);
    // A function of bytecode's entry, as a call that knew it would have called it.
    asm.bind(enter);
    asm.ldr(M::T3, M::JS_WORLD, World::ENTRIES);
    asm.add_shifted(M::T3, M::T3, M::T2, 4);
    asm.ldr(M::T3, M::T3, 0);
    asm.pop_frame_record();
    asm.br(M::T3);
    // `Function.prototype.call` itself, the receiver the callee and the arguments shifted down one.
    asm.bind(native);
    asm.cmp_imm_w(M::T1, FUNCTION_NATIVE);
    asm.b_cond(Cond::Ne, other);
    asm.ldr(M::T1, M::T3, FUNCTION_NATIVE_CALL as i32);
    asm.load64(M::T2, function_call as u64);
    asm.cmp(M::T1, M::T2);
    asm.b_cond(Cond::Ne, other);
    let receiver = abi_receiver();
    asm.ldr(M::CALLEE, M::FP, receiver as i32);
    asm.load64(M::T1, UNDEFINED);
    asm.cmp_imm(M::ARGC, 0);
    asm.b_cond(Cond::Eq, shifted);
    asm.ldr(M::T1, M::FP, receiver as i32 + 8);
    asm.subs_imm(M::ARGC, M::ARGC, 1);
    asm.add_imm(M::T3, M::FP, receiver + 8);
    asm.mov(M::T2, M::ARGC);
    asm.bind(shift);
    asm.cmp_imm(M::T2, 0);
    asm.b_cond(Cond::Eq, shifted);
    asm.ldr(M::T4, M::T3, 8);
    asm.str(M::T4, M::T3, 0);
    asm.add_imm(M::T3, M::T3, 8);
    asm.subs_imm(M::T2, M::T2, 1);
    asm.b(shift);
    asm.bind(shifted);
    asm.str(M::T1, M::FP, receiver as i32);
    asm.subs_imm(M::T5, M::T5, 1);
    asm.b_cond(Cond::Ne, again);
    asm.b(other);
    // A bound function with `T1` arguments of its own in the record at `T3`. A few are laid out
    // below this frame's record, the bound `this` and arguments, then the caller's, and the target
    // is called by this same way in. Anything larger, or too near the stack's end, is the engine's.
    asm.bind(with_arguments);
    asm.cmp_imm(M::T1, BOUND_ARGUMENTS_MOST);
    asm.b_cond(Cond::Hi, other);
    asm.cmp_imm(M::ARGC, BOUND_CALLER_MOST);
    asm.b_cond(Cond::Hi, other);
    // The receiver and every argument a word each, sixteen-aligned.
    asm.add(M::T0, M::T1, M::ARGC);
    asm.add_imm(M::T0, M::T0, 2);
    asm.and_imm(M::T0, M::T0, !1)
        .expect("an even mask is a logical immediate");
    asm.lsl_imm(M::T0, M::T0, 3);
    asm.mov_from_sp(M::T2);
    asm.sub(M::T2, M::T2, M::T0);
    asm.ldr(M::T4, M::JS_WORLD, World::STACK_LIMIT);
    asm.cmp(M::T2, M::T4);
    asm.b_cond(Cond::Lo, other);
    asm.mov_to_sp(M::T2);
    asm.ldr(M::T4, M::T3, FUNCTION_BOUND_THIS as i32);
    asm.str(M::T4, M::T2, 0);
    // The bound arguments, at least one, from where the record says they are.
    asm.add_imm(M::T2, M::T2, 8);
    asm.ldr(M::T4, M::T3, FUNCTION_BOUND_VALUES as i32);
    asm.zero(M::T0);
    asm.bind(bound_copy);
    asm.ldr_indexed(M::T5, M::T4, M::T0);
    asm.str_indexed(M::T5, M::T2, M::T0);
    asm.add_imm(M::T0, M::T0, 1);
    asm.cmp(M::T0, M::T1);
    asm.b_cond(Cond::Lo, bound_copy);
    // The caller's, from above this frame's record, behind them.
    asm.lsl_imm(M::T4, M::T1, 3);
    asm.add(M::T2, M::T2, M::T4);
    asm.add_imm(M::T4, M::FP, receiver + 8);
    asm.zero(M::T0);
    asm.bind(caller_copy);
    asm.cmp(M::T0, M::ARGC);
    asm.b_cond(Cond::Hs, laid_out);
    asm.ldr_indexed(M::T5, M::T4, M::T0);
    asm.str_indexed(M::T5, M::T2, M::T0);
    asm.add_imm(M::T0, M::T0, 1);
    asm.b(caller_copy);
    asm.bind(laid_out);
    asm.add(M::ARGC, M::ARGC, M::T1);
    asm.ldr_w(M::T1, M::T3, FUNCTION_BOUND_TARGET as i32);
    asm.movz(M::T2, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::CALLEE, M::T2, M::T1);
    asm.bl(start);
    // Its answer handed on, the area and the record given back.
    asm.mov(M::T0, M::FP);
    asm.mov_to_sp(M::T0);
    asm.pop_frame_record();
    asm.ret();
    asm.finish()
}

/// A record at `base` passing an outcome on to `target`, as `perform_then_to` writes.
///
/// Its context is the running one ([`crate::abi::PROMISE_RECORD`]). `scratch` is lost.
fn passing_record<M: Convention>(
    asm: &mut M,
    base: crate::native::machine::Reg,
    scratch: crate::native::machine::Reg,
    target: crate::native::machine::Reg,
) {
    use crate::layout::{TAG_INT, UNDEFINED};
    asm.load64(scratch, UNDEFINED);
    asm.str(scratch, base, 0);
    asm.str(scratch, base, 8);
    asm.str(scratch, base, 24);
    asm.str(scratch, base, 32);
    asm.load64(scratch, TAG_INT);
    asm.str(scratch, base, 16);
    asm.str(target, base, 40);
    asm.ldr(scratch, M::JS_WORLD, World::CONTEXT);
    asm.str(scratch, base, 48);
}

/// `fn(world) -> u64`, `jobs`, which Rust enters once for every reaction it can run in a row.
pub type Jobs = crate::jit_fn!(unsafe fn(*mut World) -> u64);
/// `fn(engine, refused) -> u64`, which `jobs` asks for the entry of the next reaction's handler.
///
/// `refused` is one where `jobs` left the head to the engine.
///
/// Its callee and argument are left in [`World::job_callee`](crate::abi::World::job_callee) and
/// [`World::job_argument`](crate::abi::World::job_argument), zero stopping the loop.
pub type JobsNext = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64) -> u64);
/// `fn(engine, generator: u64, answer: u64) -> u64`, the report of a resume `jobs` took.
///
/// The body did not queue its own next one, it finished, threw ([`abi::THREW`]) or stopped
/// with a value for the engine, which the engine finishes as its own resume would have.
///
/// [`abi::THREW`]: crate::abi::THREW
pub type JobsResumed = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64, u64) -> u64);
/// `fn(engine, answer) -> u64`, `jobs`'s report of the handler's answer, or [`abi::THREW`].
///
/// [`abi::THREW`]: crate::abi::THREW
pub type JobsDone = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64) -> u64);

/// Makes the loop running promise reactions inside compiled code.
///
/// Asks the engine for each handler, calls it with the reaction's value, and reports the answer,
/// until the engine says there is no more.
pub(crate) fn jobs<M: Convention>(
    next: usize,
    done: usize,
    resumed: usize,
    functions: usize,
    ahead: u32,
) -> Option<Vec<u8>> {
    use crate::abi::{
        GENERATOR_RESUME_HEAD, HANDLER_HEAD, JOB_ADOPT, JOB_CONTEXT, JOB_HANDLER, JOB_REACTION,
        JOB_REJECT, JOB_RESOLVE, JOB_SHIFT, JOB_VALUE, PROMISE_RECORD, RESUME_HEAD, TASK_DEPTH,
        TASK_GENERATOR_RESUME, TASK_NONE, TASK_PLAIN, TASK_REJECT, TASK_RESOLVE, TASK_RESUME,
        TASK_TARGET, YIELD_HEAD,
    };
    use crate::layout::{
        self as contract, ANSWER_COMING, EMPTY_BITS, FALSE, TAG_INT, TAG_OBJECT, UNDEFINED,
    };
    use crate::native::machine::Cond;
    let mut asm = M::new();
    let kept = (8 * M::JOBS_KEEPS.len() as u32).next_multiple_of(16);
    // Below the kept registers, the generator of the resume under way, or the handler, the value,
    // the resolvers and the promise of the reaction, which the stack scan roots across the call.
    let frame = kept + 48;
    let generator_at = kept as i32;
    let reaction_at = kept as i32;
    let (top, out, ask, refused, asked) = (
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
    );
    let (old, written, copy, finished, reaction) = (
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
        asm.label(),
    );
    let (adopting, passing, dropped, yielding) =
        (asm.label(), asm.label(), asm.label(), asm.label());
    let [s0, s1, ..] = M::THUNK_SCRATCH;
    asm.push_frame_record();
    asm.sub_sp(frame);
    for (at, &reg) in M::JOBS_KEEPS.iter().enumerate() {
        asm.str(reg, M::SP, 8 * at as i32);
    }
    asm.mov(M::JS_WORLD, M::ARG[0]);
    asm.ldr(M::JS_OBJECTS, M::JS_WORLD, World::OBJECTS);

    asm.bind(top);
    // What the last job rooted here is dead, so its slots are cleared.
    asm.zero(s0);
    for at in 0..5 {
        asm.str(s0, M::SP, reaction_at + 8 * at);
    }
    // An async function or generator's resume is taken here, where the engine would check and do
    // the same.
    asm.ldr_w(M::T0, M::JS_WORLD, World::DOORBELL);
    asm.cbnz_w(M::T0, ask);
    asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_OWED);
    asm.cbnz_w(M::T0, ask);
    asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_HEAD);
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_TAIL);
    asm.cmp_w(M::T0, M::T1);
    asm.b_cond(Cond::Eq, ask);
    // The job behind this one is prefetched, its loads not waiting on the handler.
    if ahead > 0 {
        let (near, handler, value) = (asm.label(), asm.label(), asm.label());
        asm.sub_w(M::T3, M::T1, M::T0);
        asm.cmp_imm_w(M::T3, ahead);
        asm.b_cond(Cond::Ls, near);
        asm.add_imm_w(M::T3, M::T0, ahead);
        asm.ldr_w(M::T4, M::JS_WORLD, World::JOBS_MASK);
        asm.and_w(M::T3, M::T3, M::T4);
        asm.ldr(M::T4, M::JS_WORLD, World::JOBS);
        asm.add_shifted(M::T4, M::T4, M::T3, JOB_SHIFT);
        // The head's high word, where it names a promise.
        asm.ldr_w(M::T5, M::T4, 4);
        asm.add_imm_w(M::T3, M::T5, 1);
        asm.cbz_w(M::T3, handler);
        asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T5, contract::HANDLE_SHIFT);
        asm.prefetch(M::T5, 0);
        // The handler and the value, where each is an object.
        for (word, next) in [(JOB_HANDLER, handler), (JOB_VALUE, value)] {
            asm.bind(next);
            asm.ldr(M::T5, M::T4, word);
            asm.asr_imm(M::T3, M::T5, 48);
            asm.cmn_imm(M::T3, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
            asm.b_cond(Cond::Ne, if word == JOB_HANDLER { value } else { near });
            asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T5, contract::HANDLE_SHIFT);
            asm.prefetch(M::T5, 0);
        }
        asm.bind(near);
    }
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_MASK);
    asm.and_w(M::T1, M::T0, M::T1);
    asm.ldr(M::T2, M::JS_WORLD, World::JOBS);
    asm.add_shifted(M::T2, M::T2, M::T1, JOB_SHIFT);
    // The job's context is the running one from here, whoever takes it, the engine setting it
    // again for one handed back.
    asm.ldr(M::T0, M::T2, JOB_CONTEXT);
    asm.str(M::T0, M::JS_WORLD, World::CONTEXT);
    let (generator_s, resuming) = (asm.label(), asm.label());
    asm.ldr(M::T1, M::T2, 0);
    asm.load64(M::T0, RESUME_HEAD);
    asm.cmp(M::T1, M::T0);
    asm.b_cond(Cond::Ne, generator_s);
    asm.load32(
        s1,
        contract::GENERATOR_SUSPENDED
            | contract::GENERATOR_STOP_AWAIT << contract::GENERATOR_STOP_SHIFT
            | contract::GENERATOR_ASYNC,
    );
    asm.b(resuming);
    asm.bind(generator_s);
    asm.load64(M::T0, GENERATOR_RESUME_HEAD);
    asm.cmp(M::T1, M::T0);
    asm.b_cond(Cond::Ne, yielding);
    asm.load32(
        s1,
        contract::GENERATOR_SUSPENDED
            | contract::GENERATOR_STOP_AWAIT << contract::GENERATOR_STOP_SHIFT
            | contract::GENERATOR_ASYNC
            | contract::GENERATOR_AWAITING,
    );
    asm.bind(resuming);
    asm.ldr(M::T4, M::T2, JOB_HANDLER);
    asm.asr_imm(M::T1, M::T4, 48);
    asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, refused);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T1, contract::DATA_GENERATOR);
    asm.b_cond(Cond::Ne, refused);
    // Suspended at an `await`, of an async function, with none of the async generator's bits nor a
    // console's script's, or of an async generator awaiting, as the head says (`s1`).
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T1, M::T1, 0xff)?;
    asm.cmp_w(M::T1, s1);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T3, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_REALM);
    asm.ldr_w(M::T0, M::JS_WORLD, World::REALM);
    asm.cmp_w(M::T1, M::T0);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T1, M::T3, contract::GENERATOR_ARGUMENTS);
    asm.load64(M::T0, EMPTY_BITS);
    asm.cmp(M::T1, M::T0);
    asm.b_cond(Cond::Ne, refused);
    // The dispatcher, which resumes at the stop the generator recorded. The low bit is nothing
    // here, where the arguments are always passed.
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_CODE);
    asm.ldr(M::T0, M::JS_WORLD, World::RESUMES);
    asm.add_shifted(M::T0, M::T0, M::T1, 3);
    asm.ldr(M::T0, M::T0, 0);
    asm.and_imm(M::T0, M::T0, !1)?;
    asm.cmp_imm(M::T0, 0);
    asm.b_cond(Cond::Eq, refused);
    // The arguments and a margin above the limit. The body checks its own frame.
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_ARGC);
    asm.add_imm(s1, M::T1, 1);
    asm.lsl_imm(s1, s1, 3);
    asm.add_imm(s1, s1, RESUME_MARGIN);
    asm.mov_from_sp(s0);
    asm.sub(s0, s0, s1);
    asm.ldr(s1, M::JS_WORLD, World::STACK_LIMIT);
    asm.cmp(s0, s1);
    asm.b_cond(Cond::Lo, refused);

    // Taken, what the `await` delivers on top of the window, the body running.
    asm.ldr(s0, M::T2, JOB_VALUE);
    asm.ldr_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.add_imm_w(s1, s1, 1);
    asm.str_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.str(M::T4, M::SP, generator_at);
    asm.ldr_w(s1, M::T3, contract::GENERATOR_TOP);
    asm.add_shifted(M::T2, M::T3, s1, 3);
    asm.str(s0, M::T2, contract::GENERATOR_WINDOW);
    asm.add_imm_w(s1, s1, 1);
    asm.str_w(s1, M::T3, contract::GENERATOR_TOP);
    asm.load32(s1, 0);
    asm.str_w(s1, M::JS_WORLD, World::RESUME_MODE);
    // The engine's own kind the head named, for an async generator the one awaiting.
    let kind = asm.label();
    asm.ldr(M::T2, M::JS_WORLD, World::TASK);
    asm.ldr_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.load32(s0, TASK_RESUME);
    asm.tbz(s1, contract::GENERATOR_AWAITING.trailing_zeros(), kind);
    asm.load32(s0, TASK_GENERATOR_RESUME);
    asm.bind(kind);
    asm.strb(s0, M::T2, 0);
    asm.str(M::T4, M::T2, 8);
    // Two masks, the bits apart are no logical immediate.
    asm.and_imm_w(s1, s1, !contract::GENERATOR_RUNNING)?;
    asm.and_imm_w(s1, s1, !contract::GENERATOR_AWAITING)?;
    asm.orr_imm_w(s1, s1, contract::GENERATOR_EXECUTING)?;
    asm.str_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.str(M::T4, M::JS_WORLD, World::OSR_GENERATOR);
    // The sent value is the generator's now, an old one is remembered as written. The barrier's own
    // registers are `T2` and `T3`, where the frame is, kept aside.
    asm.mov(s0, M::T3);
    asm.add_imm(s1, M::JS_OBJECTS, contract::CAGE_MARKS as u32);
    asm.branch_if_bit(s1, M::T4, old);
    asm.b(written);
    asm.bind(old);
    // Past an `add`'s immediate, the offset loaded.
    asm.load64(s1, contract::CAGE_WRITTEN as u64);
    asm.add(s1, s1, M::JS_OBJECTS);
    asm.mark_written(s1, M::T4);
    asm.bind(written);
    asm.mov(M::T3, s0);
    // `this` and the arguments, from the window into the outgoing area, as the entry thunk lays
    // them out for `jit_resume`.
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_ARGC);
    asm.add_imm(s1, M::T1, 2);
    asm.lsr_imm(s1, s1, 1);
    asm.lsl_imm(s1, s1, 4);
    asm.mov_from_sp(s0);
    asm.sub(s0, s0, s1);
    asm.mov_to_sp(s0);
    asm.add_imm(M::T2, M::T3, (contract::GENERATOR_WINDOW + 8) as u32);
    asm.add_imm(s1, M::T1, 1);
    asm.mov_from_sp(M::T4);
    asm.bind(copy);
    asm.ldr(M::T5, M::T2, 0);
    asm.str(M::T5, M::T4, 0);
    asm.add_imm(M::T2, M::T2, 8);
    asm.add_imm(M::T4, M::T4, 8);
    asm.subs_imm(s1, s1, 1);
    asm.cbnz(s1, copy);
    asm.ldr(M::CALLEE, M::T3, contract::GENERATOR_FUNCTION);
    asm.mov(M::ARGC, M::T1);
    asm.load64(M::NEW_TARGET, UNDEFINED);
    asm.blr(M::T0);
    asm.subs_imm(M::T1, M::FP, frame);
    asm.mov_to_sp(M::T1);
    // A body that stopped at an `await` that queued its own resume has nothing for anyone. One that
    // finished, threw, or stopped with a value for the engine is the engine's to finish.
    asm.load64(M::T1, ANSWER_COMING);
    asm.cmp(M::RET, M::T1);
    asm.b_cond(Cond::Ne, finished);
    asm.ldr(M::T1, M::JS_WORLD, World::TASK);
    asm.load32(M::T2, TASK_NONE);
    asm.strb(M::T2, M::T1, 0);
    asm.b(top);
    // A body returning a plain value is finished here, as the engine's `drive_resumed` ends it.
    let (engine_s, fulfilled) = (asm.label(), asm.label());
    asm.bind(finished);
    asm.load64(M::T0, TAG_OBJECT);
    asm.cmp(M::RET, M::T0);
    asm.b_cond(Cond::Hs, engine_s);
    asm.ldr(M::T4, M::SP, generator_at);
    asm.add_uxtw(M::T3, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T3, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T1, M::T1, contract::GENERATOR_RUNNING)?;
    asm.cmp_imm_w(M::T1, contract::GENERATOR_EXECUTING);
    asm.b_cond(Cond::Ne, engine_s);
    asm.ldr(M::T2, M::T3, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.ldr(M::T0, M::T2, contract::GENERATOR_PROMISE);
    asm.asr_imm(M::T1, M::T0, 48);
    asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, engine_s);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T0, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T1, contract::DATA_PROMISE);
    asm.b_cond(Cond::Ne, engine_s);
    asm.ldr_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T1, s1, contract::PROMISE_STATUS)?;
    asm.cbnz_w(M::T1, engine_s);
    asm.mov(s0, M::RET);
    fulfil_waiting::<M>(&mut asm, engine_s, fulfilled)?;
    asm.bind(fulfilled);
    asm.ldr(M::T4, M::SP, generator_at);
    asm.add_uxtw(M::T3, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr(M::T2, M::T3, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.zero(M::T1);
    asm.str_w(M::T1, M::T2, contract::GENERATOR_TOP);
    asm.ldr_w(M::T1, M::T3, contract::OBJECT_DATA_WORD as i32);
    asm.orr_imm_w(M::T1, M::T1, contract::GENERATOR_RUNNING)?;
    asm.str_w(M::T1, M::T3, contract::OBJECT_DATA_WORD as i32);
    asm.ldr(M::T1, M::JS_WORLD, World::TASK);
    asm.load32(M::T2, TASK_NONE);
    asm.strb(M::T2, M::T1, 0);
    asm.b(top);
    asm.bind(engine_s);
    asm.mov(M::ARG[2], M::RET);
    asm.ldr(M::ARG[1], M::SP, generator_at);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, resumed as u64);
    asm.blr(M::T0);
    asm.ldr(M::T1, M::JS_WORLD, World::TASK);
    asm.load32(M::T2, TASK_NONE);
    asm.strb(M::T2, M::T1, 0);
    asm.b(top);

    // An async generator's step answered at its `yield` is taken here ([`YIELD_HEAD`]).
    asm.bind(yielding);
    asm.load64(M::T0, YIELD_HEAD);
    asm.cmp(M::T1, M::T0);
    asm.b_cond(Cond::Ne, reaction);
    asm.ldr(M::T4, M::T2, JOB_HANDLER);
    asm.asr_imm(M::T1, M::T4, 48);
    asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, refused);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T1, contract::DATA_GENERATOR);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T1, M::T1, 0xff)?;
    asm.cmp_imm_w(
        M::T1,
        contract::GENERATOR_SUSPENDED
            | contract::GENERATOR_STOP_AWAIT << contract::GENERATOR_STOP_SHIFT
            | contract::GENERATOR_ASYNC
            | contract::GENERATOR_AWAITING,
    );
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T3, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_REALM);
    asm.ldr_w(M::T0, M::JS_WORLD, World::REALM);
    asm.cmp_w(M::T1, M::T0);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T0, M::JS_WORLD, World::YIELD_REALM);
    asm.cmp_w(M::T1, M::T0);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T0, M::JS_WORLD, World::WATCH_SETTLED);
    asm.ldr_w(M::T0, M::T0, 0);
    asm.ldr_w(M::T1, M::JS_WORLD, World::PROMISE_PLAIN_AT);
    asm.cmp_w(M::T0, M::T1);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T0, M::JS_WORLD, World::OBJECT_PROTOTYPE);
    asm.add_uxtw(M::T1, M::JS_OBJECTS, M::T0, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T1, contract::OBJECT_SHAPE as i32);
    asm.ldr_w(M::T0, M::JS_WORLD, World::THENLESS_SHAPE);
    asm.cmp_w(M::T1, M::T0);
    asm.b_cond(Cond::Ne, refused);
    // The one request, a `next` asked by a suspended body.
    let by_body = asm.label();
    asm.ldr(s0, M::T3, contract::GENERATOR_QUEUE);
    asm.cmp_imm(s0, 0);
    asm.b_cond(Cond::Eq, refused);
    asm.ldr_w(M::T0, s0, -8);
    asm.cmp_imm_w(M::T0, 3);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T0, s0, 0);
    asm.load64(M::T1, TAG_INT | 4);
    asm.cmp(M::T0, M::T1);
    asm.b_cond(Cond::Eq, by_body);
    asm.load64(M::T1, TAG_INT | 12);
    asm.cmp(M::T0, M::T1);
    asm.b_cond(Cond::Ne, refused);
    asm.bind(by_body);
    asm.ldr(s1, s0, 16);
    asm.asr_imm(M::T1, s1, 48);
    asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, refused);
    asm.add_uxtw(M::T0, M::JS_OBJECTS, s1, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T0, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T1, contract::DATA_GENERATOR);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T1, M::T0, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T1, M::T1, contract::GENERATOR_RUNNING)?;
    asm.cmp_imm_w(M::T1, contract::GENERATOR_SUSPENDED);
    asm.b_cond(Cond::Ne, refused);
    // Room for `{value, done}` in its window, a refill may collect, which is the engine's.
    let granules = contract::OBJECT_HEAD_GRANULES + 2;
    let window = contract::window_of(granules);
    asm.ldr_w(M::T0, M::JS_OBJECTS, contract::window_cursor(window));
    asm.ldr_w(M::T1, M::JS_OBJECTS, contract::window_limit(window));
    asm.sub_w(M::T1, M::T1, M::T0);
    asm.cmp_imm_w(M::T1, granules);
    asm.b_cond(Cond::Lo, refused);
    // Taken, off the queue, its value kept, the record's place may be the one written below.
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_HEAD);
    asm.add_imm_w(M::T1, M::T1, 1);
    asm.str_w(M::T1, M::JS_WORLD, World::JOBS_HEAD);
    asm.ldr(M::T2, M::T2, JOB_VALUE);
    // The queue emptied, its room kept. The generator past its `ResumeCheck` and `Yield`, stopped
    // at the `yield` and no longer awaiting.
    asm.ldr(M::T1, s0, -8);
    asm.lsr_imm(M::T1, M::T1, 32);
    asm.lsl_imm(M::T1, M::T1, 32);
    asm.str(M::T1, s0, -8);
    asm.ldr_w(M::T1, M::T3, contract::GENERATOR_PC);
    asm.add_imm_w(M::T1, M::T1, 2);
    asm.str_w(M::T1, M::T3, contract::GENERATOR_PC);
    asm.ldr_w(M::T1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(
        M::T1,
        M::T1,
        !(contract::GENERATOR_AWAITING | 0b11 << contract::GENERATOR_STOP_SHIFT),
    )?;
    asm.str_w(M::T1, M::T5, contract::OBJECT_DATA_WORD as i32);
    // `{value, done: false}`, of the layout the engine left in the world.
    asm.add_imm_w(M::T1, M::T0, granules);
    asm.str_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
    asm.add_uxtw(M::T4, M::JS_OBJECTS, M::T0, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::JS_WORLD, World::ITER_RESULT_SHAPE);
    asm.load64(
        M::T5,
        1 << (8 * contract::OBJECT_FORM as u32 + contract::OBJECT_EXTENSIBLE_BIT)
            | 2 << (8 * contract::OBJECT_CAPACITY),
    );
    asm.orr(M::T1, M::T1, M::T5);
    asm.str(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
    asm.ldr(M::T1, M::JS_WORLD, World::EMPTY_ELEMENTS);
    asm.str(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
    asm.zero(M::T1);
    asm.str(M::T1, M::T4, contract::OBJECT_DATA as i32);
    asm.str(M::T1, M::T4, contract::OBJECT_DATA as i32 + 8);
    asm.ldr(M::T1, M::JS_WORLD, World::EMPTY_VALUES);
    asm.str(M::T1, M::T4, contract::OBJECT_SPILLED as i32);
    asm.str(M::T2, M::T4, contract::OBJECT_INLINE as i32);
    asm.load64(M::T1, FALSE);
    asm.str(M::T1, M::T4, contract::OBJECT_INLINE as i32 + 8);
    asm.movz(M::T1, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::T0, M::T1, M::T0);
    // The asker's resume with it, at the ring's tail, one record taken, one put, room enough.
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_TAIL);
    asm.ldr_w(M::T5, M::JS_WORLD, World::JOBS_MASK);
    asm.and_w(M::T5, M::T1, M::T5);
    asm.ldr(M::T4, M::JS_WORLD, World::JOBS);
    asm.add_shifted(M::T4, M::T4, M::T5, JOB_SHIFT);
    // Under the head an async function's resume the thunk takes, or an async generator's the
    // engine's, as the request says, its words still where they were.
    asm.load64(M::T5, RESUME_HEAD);
    asm.load64(M::T3, GENERATOR_RESUME_HEAD);
    asm.ldr_w(M::T2, s0, 0);
    asm.cmp_imm_w(M::T2, 4);
    asm.csel(M::T5, M::T5, M::T3, Cond::Eq);
    asm.str(M::T5, M::T4, 0);
    asm.str(s1, M::T4, JOB_HANDLER);
    asm.str(M::T0, M::T4, JOB_VALUE);
    asm.load64(M::T5, UNDEFINED);
    asm.str(M::T5, M::T4, JOB_VALUE + 8);
    asm.str(M::T5, M::T4, JOB_VALUE + 16);
    asm.ldr(M::T5, M::JS_WORLD, World::CONTEXT);
    asm.str(M::T5, M::T4, JOB_CONTEXT);
    asm.add_imm_w(M::T1, M::T1, 1);
    asm.str_w(M::T1, M::JS_WORLD, World::JOBS_TAIL);
    asm.b(top);

    // A reaction of a compiled function of this realm is called here with its value.
    asm.bind(reaction);
    asm.load32(M::T0, 0xffff);
    asm.and_w(M::T0, M::T1, M::T0);
    asm.cmp_imm_w(M::T0, HANDLER_HEAD);
    asm.b_cond(Cond::Ne, adopting);
    asm.ldr(M::T4, M::T2, JOB_HANDLER);
    asm.asr_imm(M::T0, M::T4, 48);
    asm.cmn_imm(M::T0, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, passing);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T0, contract::DATA_FUNCTION);
    asm.b_cond(Cond::Ne, refused);
    // A body (a function of bytecode), in this realm.
    asm.ldr_w(M::T3, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.cmn_imm_w(M::T3, 1);
    asm.b_cond(Cond::Eq, refused);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_FUNCTION_STATE as i32);
    asm.load32(s1, contract::FUNCTION_SIZE as u32);
    asm.mul(M::T0, M::T0, s1);
    asm.load64(s1, functions as u64);
    asm.add(M::T0, M::T0, s1);
    asm.ldr_w(M::T0, M::T0, contract::FUNCTION_REALM as i32);
    asm.ldr_w(s1, M::JS_WORLD, World::REALM);
    asm.cmp_w(M::T0, s1);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T0, M::JS_WORLD, World::ENTRIES);
    asm.add_shifted(M::T0, M::T0, M::T3, 4);
    asm.ldr(M::T0, M::T0, 0);
    // Taken, off the queue, its values rooted here, the task written.
    asm.ldr_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.add_imm_w(s1, s1, 1);
    asm.str_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.str(M::T4, M::SP, reaction_at);
    asm.ldr(M::T3, M::T2, JOB_VALUE);
    asm.str(M::T3, M::SP, reaction_at + 8);
    asm.ldr(s0, M::T2, JOB_RESOLVE);
    asm.str(s0, M::SP, reaction_at + 16);
    asm.ldr(s1, M::T2, JOB_REJECT);
    asm.str(s1, M::SP, reaction_at + 24);
    asm.ldr(M::T5, M::JS_WORLD, World::TASK);
    asm.str(s0, M::T5, TASK_RESOLVE);
    asm.str(s1, M::T5, TASK_REJECT);
    // The promise it settles, an id in the head's high half, rooted as the object it is.
    asm.lsr_imm(M::T1, M::T1, 32);
    asm.str_w(M::T1, M::T5, TASK_TARGET);
    asm.load64(s0, TAG_OBJECT);
    asm.orr(s0, s0, M::T1);
    asm.str(s0, M::SP, reaction_at + 32);
    asm.load64(s0, u64::MAX);
    asm.str(s0, M::T5, TASK_DEPTH);
    asm.load32(s0, TASK_PLAIN);
    asm.strb(s0, M::T5, 0);
    asm.str(M::T4, M::T5, 8);
    // The call, as the engine's answer would have it made below.
    asm.mov(s0, M::T0);
    asm.sub_sp(16);
    asm.str(M::T3, M::SP, 8);
    asm.load64(M::T0, UNDEFINED);
    asm.str(M::T0, M::SP, 0);
    asm.mov(M::CALLEE, M::T4);
    asm.load32(M::ARGC, 1);
    asm.mov(M::NEW_TARGET, M::T0);
    asm.blr(s0);
    asm.add_sp(16);
    // What the handler answered settles the reaction's promise here where simple, else via `done`.
    let (report, answered, object) = (asm.label(), asm.label(), asm.label());
    asm.load64(M::T0, crate::abi::THREW);
    asm.cmp(M::RET, M::T0);
    asm.b_cond(Cond::Eq, report);
    asm.ldr(M::T3, M::SP, reaction_at + 32);
    asm.mov_w(M::T3, M::T3);
    asm.cmn_imm_w(M::T3, 1);
    asm.b_cond(Cond::Eq, report);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T3, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T0, contract::DATA_PROMISE);
    asm.b_cond(Cond::Ne, report);
    asm.load64(M::T0, TAG_OBJECT);
    asm.cmp(M::RET, M::T0);
    asm.b_cond(Cond::Hs, object);
    asm.mov(s0, M::RET);
    asm.ldr_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T0, s1, contract::PROMISE_STATUS)?;
    asm.cbnz_w(M::T0, answered);
    fulfil_waiting::<M>(&mut asm, report, answered)?;
    asm.bind(object);
    asm.asr_imm(M::T0, M::RET, 48);
    asm.cmn_imm(M::T0, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, report);
    asm.ldr(M::T0, M::SP, reaction_at + 32);
    asm.cmp(M::RET, M::T0);
    asm.b_cond(Cond::Eq, report);
    asm.ldr(M::T0, M::JS_WORLD, World::WATCH_SETTLED);
    asm.ldr_w(M::T0, M::T0, 0);
    asm.ldr_w(M::T1, M::JS_WORLD, World::PROMISE_PLAIN_AT);
    asm.cmp_w(M::T0, M::T1);
    asm.b_cond(Cond::Ne, report);
    asm.ldr(M::T2, M::JS_WORLD, World::PROMISE_THEN);
    asm.cmp_imm(M::T2, 0);
    asm.b_cond(Cond::Eq, report);
    asm.add_uxtw(M::T4, M::JS_OBJECTS, M::RET, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T4, contract::OBJECT_SHAPE as i32);
    asm.ldr_w(M::T1, M::JS_WORLD, World::PROMISE_SHAPE);
    asm.cmp_w(M::T0, M::T1);
    asm.b_cond(Cond::Ne, report);
    asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_HEAD);
    asm.sub_w(M::T1, M::T0, M::T1);
    asm.ldr_w(s1, M::JS_WORLD, World::JOBS_MASK);
    asm.cmp_w(M::T1, s1);
    asm.b_cond(Cond::Hs, report);
    asm.and_w(M::T1, M::T0, s1);
    asm.ldr(s1, M::JS_WORLD, World::JOBS);
    asm.add_shifted(s1, s1, M::T1, JOB_SHIFT);
    asm.lsl_imm(M::T1, M::T3, 32);
    asm.orr_imm(M::T1, M::T1, JOB_ADOPT)?;
    asm.str(M::T1, s1, 0);
    asm.str(M::T2, s1, JOB_HANDLER);
    asm.str(M::RET, s1, JOB_VALUE);
    asm.ldr(M::T1, M::JS_WORLD, World::CONTEXT);
    asm.str(M::T1, s1, JOB_CONTEXT);
    asm.add_imm_w(M::T0, M::T0, 1);
    asm.str_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    // Settled, the task the reaction wrote is over, as `done` ends it.
    asm.bind(answered);
    asm.ldr(M::T1, M::JS_WORLD, World::TASK);
    asm.load32(M::T2, TASK_NONE);
    asm.strb(M::T2, M::T1, 0);
    asm.b(top);
    asm.bind(report);
    asm.mov(M::ARG[1], M::RET);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, done as u64);
    asm.blr(M::T0);
    asm.b(top);

    // A reaction only passing its value on settles its promise here.
    asm.bind(passing);
    asm.load64(M::T0, UNDEFINED);
    asm.cmp(M::T4, M::T0);
    asm.b_cond(Cond::Ne, refused);
    asm.lsr_imm(M::T0, M::T1, 16);
    asm.and_imm_w(M::T0, M::T0, 0xff)?;
    asm.cbnz_w(M::T0, refused);
    asm.lsr_imm(M::T3, M::T1, 32);
    asm.cmn_imm_w(M::T3, 1);
    asm.b_cond(Cond::Eq, refused);
    asm.ldr(s0, M::T2, JOB_VALUE);
    asm.load64(M::T0, TAG_OBJECT);
    asm.cmp(s0, M::T0);
    asm.b_cond(Cond::Hs, refused);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T3, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T0, contract::DATA_PROMISE);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T0, s1, contract::PROMISE_STATUS)?;
    asm.cbnz_w(M::T0, dropped);
    fulfil_waiting::<M>(&mut asm, refused, dropped)?;
    asm.bind(dropped);
    asm.ldr_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.add_imm_w(s1, s1, 1);
    asm.str_w(s1, M::JS_WORLD, World::JOBS_HEAD);
    asm.b(top);

    // A promise adopting a fulfilled one is taken here.
    let adopt_pending = asm.label();
    asm.bind(adopting);
    asm.cmp_imm_w(M::T0, JOB_ADOPT as u32);
    asm.b_cond(Cond::Ne, ask);
    asm.ldr(M::T0, M::JS_WORLD, World::WATCH_SETTLED);
    asm.ldr_w(M::T0, M::T0, 0);
    asm.ldr_w(M::T3, M::JS_WORLD, World::PROMISE_PLAIN_AT);
    asm.cmp_w(M::T0, M::T3);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T0, M::T2, JOB_HANDLER);
    asm.ldr(M::T3, M::JS_WORLD, World::PROMISE_THEN);
    asm.cmp(M::T0, M::T3);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr(M::T4, M::T2, JOB_VALUE);
    asm.asr_imm(M::T0, M::T4, 48);
    asm.cmn_imm(M::T0, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Ne, refused);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_DATA as i32);
    asm.cmp_imm_w(M::T0, contract::DATA_PROMISE);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_SHAPE as i32);
    asm.ldr_w(M::T3, M::JS_WORLD, World::PROMISE_SHAPE);
    asm.cmp_w(M::T0, M::T3);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(s0, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.and_imm_w(M::T0, s0, contract::PROMISE_STATUS)?;
    asm.cbz_w(M::T0, adopt_pending);
    asm.cmp_imm_w(M::T0, contract::PROMISE_FULFILLED);
    asm.b_cond(Cond::Ne, refused);
    asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    asm.ldr_w(M::T3, M::JS_WORLD, World::JOBS_HEAD);
    asm.sub_w(M::T3, M::T0, M::T3);
    asm.ldr_w(s1, M::JS_WORLD, World::JOBS_MASK);
    asm.cmp_w(M::T3, s1);
    asm.b_cond(Cond::Hs, refused);
    // Taken, the thenable handled, its value passed on to the promise the record names.
    asm.orr_imm_w(s0, s0, contract::PROMISE_HANDLED)?;
    asm.str_w(s0, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.ldr(s0, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.and_w(M::T3, M::T0, s1);
    asm.ldr(s1, M::JS_WORLD, World::JOBS);
    asm.add_shifted(s1, s1, M::T3, JOB_SHIFT);
    asm.lsr_imm(M::T3, M::T1, 32);
    asm.lsl_imm(M::T3, M::T3, 32);
    asm.orr_imm(M::T3, M::T3, JOB_REACTION)?;
    asm.str(M::T3, s1, 0);
    asm.load64(M::T3, UNDEFINED);
    asm.str(M::T3, s1, JOB_HANDLER);
    asm.str(s0, s1, JOB_VALUE);
    asm.str(M::T3, s1, JOB_RESOLVE);
    asm.str(M::T3, s1, JOB_REJECT);
    asm.ldr(M::T3, M::JS_WORLD, World::CONTEXT);
    asm.str(M::T3, s1, JOB_CONTEXT);
    asm.add_imm_w(M::T0, M::T0, 1);
    asm.str_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    asm.b(dropped);

    // A promise adopting a pending one gets a passing record on the thenable, as
    // `perform_then_own`.
    {
        /// A record's values, handlers, kinds, resolvers, its promise and its context.
        const RECORD: u32 = PROMISE_RECORD as u32;
        let (append, adopted, old_thenable) = (asm.label(), asm.label(), asm.label());
        asm.bind(adopt_pending);
        // The adopting promise, an id in the head's high half, as the object it is.
        asm.lsr_imm(M::T1, M::T1, 32);
        asm.movz(M::T0, (TAG_OBJECT >> 48) as u16, 48);
        asm.orr(M::T1, M::T1, M::T0);
        asm.ldr(M::T0, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
        asm.cbnz(M::T0, append);
        let window = contract::window_of(1 + RECORD);
        asm.ldr(M::T0, M::JS_WORLD, World::RUNS);
        asm.ldr_w(M::T2, M::T0, contract::window_cursor(window));
        asm.ldr_w(M::T3, M::T0, contract::window_limit(window));
        asm.sub_w(M::T3, M::T3, M::T2);
        asm.cmp_imm_w(M::T3, 1 + RECORD);
        asm.b_cond(Cond::Lo, refused);
        asm.add_imm_w(M::T3, M::T2, 1 + RECORD);
        asm.str_w(M::T3, M::T0, contract::window_cursor(window));
        asm.add_uxtw(M::T0, M::T0, M::T2, contract::HANDLE_SHIFT);
        asm.add_imm(M::T0, M::T0, 8);
        passing_record::<M>(&mut asm, M::T0, M::T3, M::T1);
        asm.load64(M::T3, u64::from(RECORD) | u64::from(RECORD) << 32);
        asm.str(M::T3, M::T0, -8);
        asm.str(M::T0, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
        asm.b(adopted);
        // A run, the record at its end, its values written before the length that takes them in.
        asm.bind(append);
        asm.ldr(M::T3, M::T0, -8);
        asm.lsr_imm(M::T2, M::T3, 32);
        asm.mov_w(s1, M::T3);
        asm.add_imm_w(s1, s1, RECORD);
        asm.cmp_w(s1, M::T2);
        asm.b_cond(Cond::Hi, refused);
        asm.add_uxtw(M::T2, M::T0, M::T3, 3);
        passing_record::<M>(&mut asm, M::T2, s1, M::T1);
        asm.add_imm(M::T3, M::T3, RECORD);
        asm.str(M::T3, M::T0, -8);
        asm.bind(adopted);
        asm.orr_imm_w(s0, s0, contract::PROMISE_HANDLED)?;
        asm.str_w(s0, M::T5, contract::OBJECT_DATA_WORD as i32);
        asm.add_imm(s1, M::JS_OBJECTS, contract::CAGE_MARKS as u32);
        asm.branch_if_bit(s1, M::T4, old_thenable);
        asm.b(dropped);
        asm.bind(old_thenable);
        asm.load64(s1, contract::CAGE_WRITTEN as u64);
        asm.add(s1, s1, M::JS_OBJECTS);
        asm.mark_written(s1, M::T4);
        asm.b(dropped);
    }

    // The engine's, a head it is to run itself even where it is a resume, or anything else.
    asm.bind(refused);
    asm.load32(M::ARG[1], 1);
    asm.b(asked);
    asm.bind(ask);
    asm.load32(M::ARG[1], 0);
    asm.bind(asked);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, next as u64);
    asm.blr(M::T0);
    asm.cmp_imm(M::RET, 0);
    asm.b_cond(Cond::Eq, out);
    // A resume at the head again, for the code above.
    asm.cmp_imm(M::RET, 1);
    asm.b_cond(Cond::Eq, top);
    // The outgoing area, the receiver and the argument, sixteen bytes.
    asm.mov(M::T4, M::RET);
    asm.sub_sp(16);
    asm.ldr(M::T0, M::JS_WORLD, World::JOB_ARGUMENT);
    asm.str(M::T0, M::SP, 8);
    asm.load64(M::T0, UNDEFINED);
    asm.str(M::T0, M::SP, 0);
    asm.ldr(M::CALLEE, M::JS_WORLD, World::JOB_CALLEE);
    asm.load32(M::ARGC, 1);
    asm.mov(M::NEW_TARGET, M::T0);
    asm.blr(M::T4);
    asm.add_sp(16);
    // The answer out of the return register before the engine goes into the first argument's.
    asm.mov(M::ARG[1], M::RET);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, done as u64);
    asm.blr(M::T0);
    asm.b(top);

    asm.bind(out);
    for (at, &reg) in M::JOBS_KEEPS.iter().enumerate() {
        asm.ldr(reg, M::SP, 8 * at as i32);
    }
    asm.add_sp(frame);
    asm.pop_frame_record();
    asm.zero(M::RET);
    asm.ret();
    asm.finish()
}

/// Fulfils a pending promise with a plain value, as the engine's `settle` does.
///
/// Its waiting records are queued in order once room for all is had, else `no`. Inputs in
/// `THUNK_SCRATCH` and `T5`, using `T0` to `T4`.
fn fulfil_waiting<M: Convention>(
    asm: &mut M,
    no: crate::native::machine::Label,
    done: crate::native::machine::Label,
) -> Option<()> {
    use crate::abi::{
        JOB_CONTEXT, JOB_HANDLER, JOB_REACTION, JOB_REJECT, JOB_RESOLVE, JOB_SHIFT, JOB_VALUE,
        PROMISE_RECORD,
    };
    const _: () = assert!(
        PROMISE_RECORD == 7,
        "the loop below steps seven values a record"
    );
    use crate::layout::{self as contract, TAG_OBJECT};
    use crate::native::machine::Cond;
    let [s0, s1, s2, s3, s4] = M::THUNK_SCRATCH;
    let (each, named, fulfil) = (asm.label(), asm.label(), asm.label());
    asm.ldr(M::T4, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.cmp_imm(M::T4, 0);
    asm.b_cond(Cond::Eq, fulfil);
    // The run's values, seven a record, against seven times the ring's room, one short.
    asm.ldr_w(s2, M::T4, -8);
    asm.cbz_w(s2, fulfil);
    asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_HEAD);
    asm.sub_w(M::T1, M::T0, M::T1);
    asm.ldr_w(M::T2, M::JS_WORLD, World::JOBS_MASK);
    // A ring as full as the mask, or fuller, has no room the subtraction below could say.
    asm.cmp_w(M::T1, M::T2);
    asm.b_cond(Cond::Hs, no);
    asm.sub_w(M::T1, M::T2, M::T1);
    asm.lsl_imm_w(s3, M::T1, 3);
    asm.sub_w(s3, s3, M::T1);
    asm.cmp_w(s2, s3);
    asm.b_cond(Cond::Hi, no);
    // Each record, `[on_ok, on_err, kinds, resolve, reject, promise, context]`, as `queue_record`
    // queues it.
    asm.bind(each);
    asm.and_w(M::T1, M::T0, M::T2);
    asm.ldr(s3, M::JS_WORLD, World::JOBS);
    asm.add_shifted(s3, s3, M::T1, JOB_SHIFT);
    asm.ldr(M::T1, M::T4, 16);
    asm.and_imm_w(M::T1, M::T1, 0xff)?;
    asm.lsl_imm_w(M::T1, M::T1, 8);
    asm.orr_imm_w(M::T1, M::T1, JOB_REACTION as u32)?;
    asm.ldr(s4, M::T4, 40);
    asm.asr_imm(M::T3, s4, 48);
    asm.cmn_imm(M::T3, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
    asm.b_cond(Cond::Eq, named);
    asm.load64(s4, u64::from(u32::MAX));
    asm.bind(named);
    asm.lsl_imm(s4, s4, 32);
    asm.orr(M::T1, M::T1, s4);
    asm.str(M::T1, s3, 0);
    asm.ldr(s4, M::T4, 0);
    asm.str(s4, s3, JOB_HANDLER);
    asm.str(s0, s3, JOB_VALUE);
    asm.ldr(s4, M::T4, 24);
    asm.str(s4, s3, JOB_RESOLVE);
    asm.ldr(s4, M::T4, 32);
    asm.str(s4, s3, JOB_REJECT);
    asm.ldr(s4, M::T4, 48);
    asm.str(s4, s3, JOB_CONTEXT);
    asm.add_imm_w(M::T0, M::T0, 1);
    asm.add_imm(M::T4, M::T4, 56);
    asm.subs_imm_w(s2, s2, 7);
    asm.b_cond(Cond::Ne, each);
    asm.str_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
    asm.bind(fulfil);
    asm.orr_imm_w(s1, s1, contract::PROMISE_FULFILLED)?;
    asm.str_w(s1, M::T5, contract::OBJECT_DATA_WORD as i32);
    asm.str(s0, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.b(done);
    Some(())
}

/// The room a resume from the jobs thunk wants above the stack limit.
const RESUME_MARGIN: u32 = 4096;

/// `fn(engine, function, words, argc) -> u64`, `async_call`'s generator, or [`abi::THREW`].
///
/// [`abi::THREW`]: crate::abi::THREW
pub type AsyncCallBegin =
    crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64, *const u64, u64) -> u64);
/// `fn(engine, generator, answer) -> u64`, the report of a first stretch `async_call` ran.
///
/// The stretch finished, threw or stopped, so it is finished as a resume would be and the promise
/// answered. `THREW` for a termination.
pub type AsyncCallEnd = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64, u64) -> u64);

/// Where an [`async_call`] way keeps the generator and receiver across the body's call.
const SAVED_GENERATOR: i32 = -16;
const SAVED_THIS: i32 = -8;

/// What the way into an awaiting async function knows of its body, as `make_async_for_entry`.
#[derive(Clone, Copy, Debug)]
pub struct AsyncBody {
    /// The body's code.
    pub code: u32,
    /// The pc its frame starts at.
    pub entry: u32,
    /// Its declared parameters, which with its locals and its operand stack's depth are what its
    /// run keeps.
    pub params: u32,
    /// Its locals, the parameters first.
    pub locals: u32,
    /// Its operand stack's depth at its deepest stop.
    pub stack: u32,
    /// A sloppy function's receiver coercion, nullish becoming the realm's global `this`.
    ///
    /// As the body's own `Op::CoerceThis`. Anything else is wrapped by the engine. Strict bodies
    /// and arrows take it as it comes.
    pub sloppy: bool,
    /// The global `this` of the body's realm, by handle, where it has a realm.
    pub global: Option<u32>,
}

/// Makes the generator, frame and promise in place for [`async_call`].
///
/// Jumps to `asked` where the engine must make them instead. Every temporary is lost.
fn async_made_in_place<M: Convention>(
    asm: &mut M,
    body: AsyncBody,
    asked: crate::native::machine::Label,
    made: crate::native::machine::Label,
) {
    use crate::layout::{self as contract, EMPTY_BITS, TAG_OBJECT, UNDEFINED};
    use crate::native::machine::Cond;
    // The run of the frame, its length word, the frame's header, the callee's and `this`'s words,
    // the arguments, the locals and the operand stack, a window of its own size, or none.
    let fixed = 1 + contract::GENERATOR_WINDOW as u32 / 8 + 2 + body.locals + body.stack;
    if fixed >= contract::WINDOW_CLASSES {
        return;
    }
    let head = contract::OBJECT_HEAD_GRANULES;
    promise_plain::<M>(asm, asked);
    let receiver = abi_receiver() as i32;
    asm.ldr(M::T2, M::FP, receiver);
    if body.sloppy {
        let object = asm.label();
        asm.asr_imm(M::T1, M::T2, 48);
        asm.cmn_imm(M::T1, 0x1_0000 - (TAG_OBJECT >> 48) as u32);
        asm.b_cond(Cond::Eq, object);
        match body.global {
            Some(global) => {
                // `undefined` and `null` are neighbors.
                asm.load64(M::T1, UNDEFINED);
                asm.sub(M::T1, M::T2, M::T1);
                asm.cmp_imm(M::T1, 1);
                asm.b_cond(Cond::Hi, asked);
                asm.load64(M::T2, TAG_OBJECT | u64::from(global));
            }
            None => asm.b(asked),
        }
        asm.bind(object);
    }
    asm.str(M::T2, M::FP, SAVED_THIS);
    // Room in the runs' window of the frame's size (`T3` granules, at `T4` the window's words)…
    asm.add_imm(M::T3, M::ARGC, fixed);
    asm.cmp_imm(M::T3, contract::WINDOW_CLASSES);
    asm.b_cond(Cond::Hi, asked);
    asm.ldr(M::T4, M::JS_WORLD, World::RUNS);
    asm.add_shifted(M::T4, M::T4, M::T3, 3);
    asm.ldr_w(M::T0, M::T4, contract::OBJECT_CURSOR);
    asm.ldr_w(M::T1, M::T4, contract::OBJECT_LIMIT);
    asm.sub_w(M::T1, M::T1, M::T0);
    asm.cmp_w(M::T1, M::T3);
    asm.b_cond(Cond::Lo, asked);
    // …and for two records in the objects' window of a record's size, the promise, then the
    // generator.
    let window = contract::window_of(head);
    asm.ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
    asm.ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(window));
    asm.sub_w(M::T2, M::T2, M::T1);
    asm.cmp_imm_w(M::T2, 2 * head);
    asm.b_cond(Cond::Lo, asked);
    // Taken, all three, the promise's handle in `T1`, the frame's address in `T4`.
    asm.add_imm_w(M::T2, M::T1, 2 * head);
    asm.str_w(M::T2, M::JS_OBJECTS, contract::window_cursor(window));
    asm.add_w(M::T2, M::T0, M::T3);
    asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
    asm.ldr(M::T4, M::JS_WORLD, World::RUNS);
    asm.add_uxtw(M::T4, M::T4, M::T0, contract::HANDLE_SHIFT);
    asm.subs_imm(M::T3, M::T3, 1);
    asm.str(M::T3, M::T4, 0);
    asm.add_imm(M::T4, M::T4, 8);

    // The promise, pending, as the plain way makes one. Then the generator, executing, its frame
    // its payload, both of the layouts the world holds for the realm, no slot of their own.
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T1, contract::HANDLE_SHIFT);
    asm.ldr(M::T0, M::JS_WORLD, World::EMPTY_ELEMENTS);
    asm.ldr(M::T3, M::JS_WORLD, World::EMPTY_VALUES);
    for (shape, data, payload) in [
        (
            World::PROMISE_SHAPE,
            u64::from(contract::DATA_PROMISE),
            None,
        ),
        (
            World::ASYNC_SHAPE,
            u64::from(contract::DATA_GENERATOR)
                | u64::from(contract::GENERATOR_ASYNC | contract::GENERATOR_EXECUTING) << 32,
            Some(M::T4),
        ),
    ] {
        asm.ldr_w(M::T2, M::JS_WORLD, shape);
        asm.load64(
            M::ARG[3],
            1 << (8 * contract::OBJECT_FORM as u32 + contract::OBJECT_EXTENSIBLE_BIT),
        );
        asm.orr(M::T2, M::T2, M::ARG[3]);
        asm.str(M::T2, M::T5, contract::OBJECT_SHAPE as i32);
        asm.str(M::T0, M::T5, contract::OBJECT_ELEMENTS as i32);
        asm.load64(M::T2, data);
        asm.str(M::T2, M::T5, contract::OBJECT_DATA as i32);
        if let Some(frame) = payload {
            asm.str(frame, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
        } else {
            asm.zero(M::T2);
            asm.str(M::T2, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
        }
        asm.str(M::T3, M::T5, contract::OBJECT_SPILLED as i32);
        asm.add_imm(M::T5, M::T5, 8 * head);
    }

    // The frame's header, code, scope, realm, count, top, callee, `this` and promise.
    asm.load64(M::T2, u64::from(body.code) | u64::from(body.entry) << 32);
    asm.str(M::T2, M::T4, contract::GENERATOR_CODE);
    asm.add_uxtw(M::T0, M::JS_OBJECTS, M::CALLEE, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T2, M::T0, contract::OBJECT_FUNCTION_SCOPE as i32);
    asm.str(M::T2, M::T4, contract::GENERATOR_SCOPE);
    asm.str(M::T2, M::T4, contract::GENERATOR_BASE);
    asm.ldr_w(M::T2, M::JS_WORLD, World::REALM);
    asm.lsl_imm(M::T3, M::ARGC, 32);
    asm.orr(M::T3, M::T3, M::T2);
    asm.str(M::T3, M::T4, contract::GENERATOR_REALM);
    asm.add_imm(M::T2, M::ARGC, 2 + body.locals);
    asm.str(M::T2, M::T4, contract::GENERATOR_TOP);
    asm.str(M::CALLEE, M::T4, contract::GENERATOR_FUNCTION);
    asm.ldr(M::T2, M::FP, SAVED_THIS);
    asm.str(M::T2, M::T4, contract::GENERATOR_THIS);
    asm.load64(M::T2, EMPTY_BITS);
    asm.str(M::T2, M::T4, contract::GENERATOR_ARGUMENTS);
    asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::T2, M::T3, M::T1);
    asm.str(M::T2, M::T4, contract::GENERATOR_PROMISE);
    asm.zero(M::T2);
    asm.str(M::T2, M::T4, contract::GENERATOR_QUEUE);

    // The window, the callee, the receiver and arguments, then the locals as `undefined`.
    let value = M::NEW_TARGET;
    asm.str(M::CALLEE, M::T4, contract::GENERATOR_WINDOW);
    asm.mov(M::T0, M::FP);
    asm.add_imm(M::T0, M::T0, abi_receiver());
    asm.add_imm(M::T2, M::T4, contract::GENERATOR_WINDOW as u32 + 8);
    asm.zero(M::T3);
    let (copy, filled) = (asm.label(), asm.label());
    asm.bind(copy);
    asm.ldr_indexed(value, M::T0, M::T3);
    asm.str_indexed(value, M::T2, M::T3);
    asm.add_imm(M::T3, M::T3, 1);
    asm.cmp(M::T3, M::ARGC);
    asm.b_cond(Cond::Ls, copy);
    asm.ldr(value, M::FP, SAVED_THIS);
    asm.str(value, M::T2, 0);
    asm.add_shifted(M::T2, M::T2, M::T3, 3);
    asm.load64(value, UNDEFINED);
    for at in 0..body.locals {
        asm.str(value, M::T2, 8 * at as i32);
    }
    let given = body.params.min(body.locals);
    if given > 0 {
        let parameter = asm.label();
        asm.add_imm(M::T0, M::T0, 8);
        asm.zero(M::T3);
        asm.bind(parameter);
        asm.cmp(M::T3, M::ARGC);
        asm.b_cond(Cond::Hs, filled);
        asm.cmp_imm(M::T3, given);
        asm.b_cond(Cond::Hs, filled);
        asm.ldr_indexed(value, M::T0, M::T3);
        asm.str_indexed(value, M::T2, M::T3);
        asm.add_imm(M::T3, M::T3, 1);
        asm.b(parameter);
    }
    asm.bind(filled);
    asm.add_imm_w(M::T1, M::T1, head);
    asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::RET, M::T3, M::T1);
    asm.b(made);
}

/// Makes the way into an awaiting async function, its generator and promise from `begin`.
///
/// The body runs through `dispatcher` from its start. An `await` that queued its resume answers the
/// promise, anything else is finished at `end`.
pub(crate) fn async_call<M: Convention>(
    dispatcher: usize,
    begin: usize,
    end: usize,
    stack_overflow: usize,
    functions: usize,
    interpreter: usize,
    body: Option<AsyncBody>,
) -> Option<Vec<u8>> {
    use crate::layout::{self as contract, ANSWER_COMING, UNDEFINED};
    use crate::native::machine::{Cond, STACK_PAGE, probes_stack};
    let mut asm = M::new();
    let (foreign, overflow, out, finish) = (asm.label(), asm.label(), asm.label(), asm.label());
    // A call made while another realm runs is the engine's, as a body's own prologue hands it over,
    // the generator and the promise are the callee's realm's to make.
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::CALLEE, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T0, M::T5, contract::OBJECT_FUNCTION_STATE as i32);
    asm.load32(M::T1, contract::FUNCTION_SIZE as u32);
    asm.mul(M::T0, M::T0, M::T1);
    asm.load64(M::T1, functions as u64);
    asm.add(M::T0, M::T0, M::T1);
    asm.ldr_w(M::T0, M::T0, contract::FUNCTION_REALM as i32);
    asm.ldr_w(M::T1, M::JS_WORLD, World::REALM);
    asm.cmp_w(M::T0, M::T1);
    asm.b_cond(Cond::Ne, foreign);
    asm.push_frame_record();
    asm.sub_sp(32);
    asm.str(M::CALLEE, M::FP, SAVED_CALLEE);
    asm.str(M::ARGC, M::FP, SAVED_ARGC);

    // Room for the outgoing area and the resume's margin before anything is made, a call that does
    // not fit throws where it is made, as any call does.
    let (words, cursor, value, target, from) = (M::T0, M::T1, M::T2, M::T3, M::T4);
    asm.add_imm(words, M::ARGC, 2);
    asm.and_imm(words, words, !1)
        .expect("an even mask is a logical immediate");
    asm.lsl_imm(words, words, 3);
    asm.mov_from_sp(target);
    asm.sub(target, target, words);
    asm.subs_imm(value, target, RESUME_MARGIN);
    asm.ldr(cursor, M::JS_WORLD, World::STACK_LIMIT);
    asm.cmp(value, cursor);
    asm.b_cond(Cond::Lo, overflow);

    let (asked, made) = (asm.label(), asm.label());
    if let Some(body) = body {
        async_made_in_place::<M>(&mut asm, body, asked, made);
    }
    // From the saved slots, the callee and the count share registers with the arguments.
    asm.bind(asked);
    asm.ldr(M::ARG[3], M::FP, SAVED_ARGC);
    asm.mov(M::ARG[2], M::FP);
    asm.add_imm(M::ARG[2], M::ARG[2], abi_receiver());
    asm.ldr(M::ARG[1], M::FP, SAVED_CALLEE);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, begin as u64);
    asm.blr(M::T0);
    asm.cmn_imm(M::RET, 1);
    asm.b_cond(Cond::Eq, out);
    asm.bind(made);
    asm.str(M::RET, M::FP, SAVED_GENERATOR);
    asm.str(M::RET, M::JS_WORLD, World::OSR_GENERATOR);
    asm.zero(value);
    asm.str_w(value, M::JS_WORLD, World::RESUME_MODE);

    // The outgoing area, as `async_plain` lays it out.
    asm.ldr(M::ARGC, M::FP, SAVED_ARGC);
    asm.add_imm(words, M::ARGC, 2);
    asm.and_imm(words, words, !1)
        .expect("an even mask is a logical immediate");
    asm.lsl_imm(words, words, 3);
    asm.mov_from_sp(target);
    asm.sub(target, target, words);
    if probes_stack() {
        let (walk, walked) = (asm.label(), asm.label());
        asm.mov_from_sp(value);
        asm.bind(walk);
        asm.subs_imm(value, value, STACK_PAGE);
        asm.cmp(value, target);
        asm.b_cond(Cond::Lo, walked);
        asm.touch(value);
        asm.b(walk);
        asm.bind(walked);
    }
    asm.mov_to_sp(target);
    asm.mov(from, M::FP);
    asm.add_imm(from, from, abi_receiver());
    asm.zero(cursor);
    let copy = asm.label();
    asm.bind(copy);
    asm.ldr_indexed(value, from, cursor);
    asm.str_indexed(value, target, cursor);
    asm.add_imm(cursor, cursor, 1);
    asm.cmp(cursor, M::ARGC);
    asm.b_cond(Cond::Ls, copy);
    asm.ldr(M::CALLEE, M::FP, SAVED_CALLEE);
    asm.load64(M::NEW_TARGET, UNDEFINED);
    asm.load64(M::T0, (dispatcher & !1) as u64);
    asm.blr(M::T0);
    asm.subs_imm(M::T1, M::FP, 32);
    asm.mov_to_sp(M::T1);

    // Stopped at an `await` that queued its own resume, the call answers the promise.
    asm.load64(M::T1, ANSWER_COMING);
    asm.cmp(M::RET, M::T1);
    asm.b_cond(Cond::Ne, finish);
    asm.ldr(M::T4, M::FP, SAVED_GENERATOR);
    asm.add_uxtw(M::T5, M::JS_OBJECTS, M::T4, contract::HANDLE_SHIFT);
    asm.ldr(M::T3, M::T5, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.ldr(M::RET, M::T3, contract::GENERATOR_PROMISE);
    asm.b(out);

    asm.bind(finish);
    asm.mov(M::ARG[2], M::RET);
    asm.ldr(M::ARG[1], M::FP, SAVED_GENERATOR);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, end as u64);
    asm.blr(M::T0);
    asm.b(out);

    asm.bind(overflow);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, stack_overflow as u64);
    asm.blr(M::T0);
    asm.bind(out);
    asm.pop_frame_record();
    asm.ret();

    asm.bind(foreign);
    asm.load64(M::T0, interpreter as u64);
    asm.br(M::T0);
    asm.finish()
}

/// `fn(engine) -> u64`, the promise an `async_plain` wrapper's call answers, made.
pub type AsyncBegin = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void) -> u64);
/// `fn(engine, promise: u64, answer: u64) -> u64`, the promise settled with the body's answer.
///
/// It is rejected where the answer is [`abi::THREW`] and handed back, or `THREW` for a throw
/// that is not the promise's to take.
///
/// [`abi::THREW`]: crate::abi::THREW
pub type AsyncEnd = crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, u64, u64) -> u64);

/// Compares the promise protector's two words, branching to `no` on failure. Uses `T1`, `T2`.
fn promise_plain<M: Convention>(asm: &mut M, no: crate::native::machine::Label) {
    asm.ldr(M::T1, M::JS_WORLD, World::WATCH_SETTLED);
    asm.ldr_w(M::T1, M::T1, 0);
    asm.ldr_w(M::T2, M::JS_WORLD, World::PROMISE_PLAIN_AT);
    asm.cmp_w(M::T1, M::T2);
    asm.b_cond(crate::native::machine::Cond::Ne, no);
}

/// Where an [`async_plain`] wrapper keeps its inputs and the promise below its frame record.
const SAVED_CALLEE: i32 = -32;
const SAVED_ARGC: i32 = -24;
const SAVED_NEW_TARGET: i32 = -16;
const SAVED_PROMISE: i32 = -8;

/// Makes the way into an async function that never awaits (`CodeFlags::NEVER_AWAITS`).
///
/// Makes the promise, calls the body at `body` with the caller's arguments, and settles the promise
/// with its answer or throw.
pub(crate) fn async_plain<M: Convention>(
    body: usize,
    begin: usize,
    end: usize,
    stack_overflow: usize,
) -> Option<Vec<u8>> {
    use crate::layout::{self as contract, TAG_OBJECT};
    use crate::native::machine::{Cond, STACK_PAGE, probes_stack};
    let mut asm = M::new();
    let (overflow, asked, begun) = (asm.label(), asm.label(), asm.label());
    asm.push_frame_record();
    asm.sub_sp(32);
    asm.str(M::CALLEE, M::FP, SAVED_CALLEE);
    asm.str(M::ARGC, M::FP, SAVED_ARGC);
    asm.str(M::NEW_TARGET, M::FP, SAVED_NEW_TARGET);
    // The promise is made here where the realm's promises are plain and the window has room.
    promise_plain::<M>(&mut asm, asked);
    let window = contract::window_of(contract::OBJECT_HEAD_GRANULES);
    asm.ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
    asm.ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(window));
    asm.sub_w(M::T2, M::T2, M::T1);
    asm.cmp_imm_w(M::T2, contract::OBJECT_HEAD_GRANULES);
    asm.b_cond(Cond::Lo, asked);
    asm.add_imm_w(M::T2, M::T1, contract::OBJECT_HEAD_GRANULES);
    asm.str_w(M::T2, M::JS_OBJECTS, contract::window_cursor(window));
    asm.add_uxtw(M::T4, M::JS_OBJECTS, M::T1, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T2, M::JS_WORLD, World::PROMISE_SHAPE);
    asm.load64(
        M::T3,
        1 << (8 * contract::OBJECT_FORM as u32 + contract::OBJECT_EXTENSIBLE_BIT),
    );
    asm.orr(M::T2, M::T2, M::T3);
    asm.str(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
    asm.ldr(M::T2, M::JS_WORLD, World::EMPTY_ELEMENTS);
    asm.str(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
    asm.load64(M::T2, u64::from(contract::DATA_PROMISE));
    asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
    asm.zero(M::T2);
    asm.str(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.ldr(M::T2, M::JS_WORLD, World::EMPTY_VALUES);
    asm.str(M::T2, M::T4, contract::OBJECT_SPILLED as i32);
    asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
    asm.orr(M::RET, M::T3, M::T1);
    asm.b(begun);
    asm.bind(asked);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, begin as u64);
    asm.blr(M::T0);
    asm.bind(begun);
    asm.str(M::RET, M::FP, SAVED_PROMISE);

    // The outgoing area, the receiver and the arguments, a word each, sixteen-aligned, copied from
    // where the caller put them, above the frame record.
    let (words, cursor, value, target, from) = (M::T0, M::T1, M::T2, M::T3, M::T4);
    asm.ldr(M::ARGC, M::FP, SAVED_ARGC);
    asm.add_imm(words, M::ARGC, 2);
    asm.and_imm(words, words, !1)
        .expect("an even mask is a logical immediate");
    asm.lsl_imm(words, words, 3);
    asm.mov_from_sp(target);
    asm.sub(target, target, words);
    // Above the limit, and on a stack that grows a page at a time every page touched on the way
    // down, as the enter thunk lays its area out.
    asm.ldr(value, M::JS_WORLD, World::STACK_LIMIT);
    asm.cmp(target, value);
    asm.b_cond(Cond::Lo, overflow);
    if probes_stack() {
        let (walk, walked) = (asm.label(), asm.label());
        asm.mov_from_sp(value);
        asm.bind(walk);
        asm.subs_imm(value, value, STACK_PAGE);
        asm.cmp(value, target);
        asm.b_cond(Cond::Lo, walked);
        asm.touch(value);
        asm.b(walk);
        asm.bind(walked);
    }
    asm.mov_to_sp(target);
    asm.mov(from, M::FP);
    asm.add_imm(from, from, abi_receiver());
    asm.zero(cursor);
    let copy = asm.label();
    asm.bind(copy);
    asm.ldr_indexed(value, from, cursor);
    asm.str_indexed(value, target, cursor);
    asm.add_imm(cursor, cursor, 1);
    asm.cmp(cursor, M::ARGC);
    asm.b_cond(Cond::Ls, copy);

    asm.ldr(M::CALLEE, M::FP, SAVED_CALLEE);
    asm.ldr(M::NEW_TARGET, M::FP, SAVED_NEW_TARGET);
    asm.load64(M::T0, body as u64);
    asm.blr(M::T0);

    // A plain answer fulfills the unseen promise here, anything else being the engine's.
    let ended = asm.label();
    asm.load64(M::T1, TAG_OBJECT);
    asm.cmp(M::RET, M::T1);
    asm.b_cond(Cond::Hs, ended);
    promise_plain::<M>(&mut asm, ended);
    asm.ldr(M::T0, M::FP, SAVED_PROMISE);
    asm.add_uxtw(M::T4, M::JS_OBJECTS, M::T0, contract::HANDLE_SHIFT);
    asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
    asm.cbnz_w(M::T1, ended);
    asm.ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.cbnz(M::T1, ended);
    asm.load32(M::T1, contract::PROMISE_FULFILLED);
    asm.str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
    asm.str(M::RET, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
    asm.mov(M::RET, M::T0);
    asm.pop_frame_record();
    asm.ret();
    asm.bind(ended);

    // The answer out of the return register before the engine goes into the first argument's.
    asm.mov(M::ARG[2], M::RET);
    asm.ldr(M::ARG[1], M::FP, SAVED_PROMISE);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, end as u64);
    asm.blr(M::T0);
    asm.pop_frame_record();
    asm.ret();

    // The arguments do not fit, the call throws the engine's `RangeError`, as a call to any body
    // whose frame does not fit does. The promise made is nobody's and is collected.
    asm.bind(overflow);
    asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
    asm.load64(M::T0, stack_overflow as u64);
    asm.blr(M::T0);
    asm.pop_frame_record();
    asm.ret();
    asm.finish()
}

/// `fn(engine, registers, fp, return_address, exit) -> u64`, what the `deopt` thunk calls.
///
/// `registers` holds every general then float register. It writes back the callee-saved ones the
/// caller is owed and answers what the body would have.
pub type Deoptimize =
    crate::jit_fn!(unsafe fn(*mut core::ffi::c_void, *mut u64, usize, usize, u64) -> u64);

/// How many words the `deopt` thunk's register buffer has, float ones from word 32.
pub const REGISTER_WORDS: usize = 64;

/// Makes the deopt thunk, `None` where there is no machine to make it for.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn deopt(_target: usize) -> Option<Vec<u8>> {
    None
}

#[cfg(all(test, any(target_arch = "aarch64", target_arch = "x86_64")))]
mod tests {
    use super::*;
    use crate::abi::frame;
    use crate::layout::{TAG_INT, UNDEFINED};
    use crate::native::Executable;
    use crate::native::machine::Machine;

    /// The machine the tests run on.
    #[cfg(target_arch = "aarch64")]
    type Host = crate::native::machine_arm64::Arm64;
    #[cfg(target_arch = "x86_64")]
    type Host = crate::native::machine_x64::X64;

    /// A hand-written compiled body, `(a, b) => (a | 0) + (b | 0)` on two tagged integers.
    fn add_body() -> Vec<u8> {
        let mut asm = Host::new();
        asm.push_frame_record();
        // The argument count arrives in its register. The receiver and arguments above the record.
        let (a, b, receiver) = (Host::T0, Host::T1, Host::T2);
        asm.ldr(a, Host::FP, frame::argument(0));
        asm.ldr(b, Host::FP, frame::argument(1));
        asm.ldr(receiver, Host::FP, frame::RECEIVER);
        asm.add_w(a, a, b);
        // Plus the argument count, the receiver's low word and `new.target`'s, so a mistake in any
        // of them shows.
        asm.add_w(a, a, Host::ARGC);
        asm.add_w(a, a, receiver);
        asm.add_w(a, a, Host::NEW_TARGET);
        asm.load64(b, TAG_INT);
        asm.orr(Host::RET, a, b);
        asm.pop_frame_record();
        asm.ret();
        asm.finish()
            .expect("the thunk binds no label and encodes every instruction")
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri maps no executable memory")]
    fn enter_calls_a_body_with_the_convention() {
        let thunk = Executable::new(&enter::<Host>(0).unwrap()).unwrap();
        let body = Executable::new(&add_body()).unwrap();
        let mut world = World {
            engine: std::ptr::null_mut(),
            objects: 0,
            scopes: 0,
            strings: 0,
            ropes: 0,
            entries: std::ptr::null(),
            runs: 0,
            stack_limit: 0,
            string_lengths: std::ptr::null(),
            single_strings: std::ptr::null(),
            protos: 0,
            fast_refused: 0,
            osr: std::ptr::null(),
            osr_scope: 0,
            osr_generator: 0,
            osr_arguments: 0,
            empty_values: 0,
            empty_elements: 0,
            no_elements: 0,
            debugging: 0,
            name_epoch: 0,
            name_receiver: 0,
            string_units: std::ptr::null(),
            windows: std::ptr::null(),
            string_hashes: std::ptr::null(),
            resumes: std::ptr::null(),
            for_in: [u32::MAX; 3],
            joined: std::ptr::null(),
            host_displays: std::ptr::null(),
            job_callee: 0,
            job_argument: 0,
            realm: 0,
            tier_heat: core::ptr::null_mut(),
            regexp_cells: core::ptr::null(),
            regexp_search: core::ptr::null_mut(),
            regexp_values: [0; 4],
            resume_mode: 0,
            jobs: std::ptr::null_mut(),
            jobs_mask: 0,
            jobs_head: 0,
            jobs_tail: 0,
            jobs_owed: 1,
            context: UNDEFINED,
            promise_shape: u32::MAX,
            promise_plain_at: u32::MAX,
            async_shape: u32::MAX,
            promise_then: 0,
            watch_settled: core::ptr::null(),
            ascii_collation: core::ptr::null(),
            task: core::ptr::null_mut(),
            yield_realm: u32::MAX,
            iter_result_shape: u32::MAX,
            object_prototype: u32::MAX,
            thenless_shape: u32::MAX,
            date_time: crate::abi::DATE_NONE,
            date_fields: [0; 8],
            number_strings: core::ptr::null(),
            printed: core::ptr::null(),
            bigints: 0,
            shape_bases: std::ptr::null(),
            regexp_last: core::ptr::null_mut(),
            empty_string: 0,
        };
        // SAFETY: both are code this test just made, with the signatures it calls them by.
        let enter: Enter = unsafe { std::mem::transmute(thunk.entry()) };
        for argc in [2u64, 3, 4] {
            let mut args = vec![TAG_INT | 5, TAG_INT | 30, TAG_INT | 7];
            args.extend(std::iter::repeat_n(UNDEFINED, argc as usize - 2));
            // SAFETY: `args` holds the receiver and `argc` arguments.
            let answer = unsafe {
                enter(
                    &raw mut world,
                    body.entry() as usize,
                    0,
                    argc,
                    args.as_ptr(),
                    TAG_INT | 11,
                )
            };
            assert_eq!(answer, TAG_INT | (30 + 7 + argc + 5 + 11), "argc {argc}");
        }
    }
}

#[cfg(test)]
mod jobs_thunk_made {
    #[test]
    fn the_jobs_thunk_is_made() {
        assert!(super::super::jobs_thunk(1, 2, 3, 4, 0).is_some());
        assert!(super::super::jobs_thunk(1, 2, 3, 4, super::super::JOBS_AHEAD).is_some());
    }

    #[test]
    fn the_async_call_thunk_is_made() {
        assert!(super::super::async_call_thunk(0x1000, 2, 3, 4, 5, 6, None).is_some());
        for (sloppy, global) in [(false, None), (true, None), (true, Some(9))] {
            let body = super::AsyncBody {
                code: 7,
                entry: 0,
                params: 2,
                locals: 14,
                stack: 13,
                sloppy,
                global,
            };
            assert!(super::super::async_call_thunk(0x1000, 2, 3, 4, 5, 6, Some(body)).is_some());
        }
        let body = super::AsyncBody {
            code: 7,
            entry: 0,
            params: 2,
            locals: 14,
            stack: 13,
            sloppy: false,
            global: None,
        };
        assert!(super::super::async_call_thunk(0x1000, 2, 3, 4, 5, 6, Some(body)).is_some());
    }
}
